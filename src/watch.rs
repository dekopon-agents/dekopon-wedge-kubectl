use std::{cell::Cell, ops::ControlFlow, time::Duration};

use dekopon_provider_sdk::provider::Monotonic;
use serde::Deserialize;
use serde_json::Value;

use crate::{
    Error, Result,
    api::{Client, JSON, parameter, status_error, text},
    notice,
};

const REQUESTS: u8 = 10;
const WINDOW: u64 = 55;

pub fn duration(mut input: &str, flag: &str) -> Result<u64> {
    let error = || Error::Input(format!("use a positive duration such as {flag}=30s"));
    let mut total = 0u64;
    while !input.is_empty() {
        let end = input
            .find(|c: char| !c.is_ascii_digit())
            .ok_or_else(error)?;
        let amount = input[..end]
            .parse::<u64>()
            .map_err(|e| Error::Input(format!("invalid {flag}: {e}")))?;
        let multiplier = match input.as_bytes()[end] {
            b's' => 1,
            b'm' => 60,
            b'h' => 3600,
            _ => return Err(error()),
        };
        total = total
            .checked_add(amount.checked_mul(multiplier).ok_or_else(error)?)
            .ok_or_else(error)?;
        input = &input[end + 1..];
    }
    if total == 0 {
        return Err(error());
    }
    Ok(total)
}

pub enum Mode {
    Follow(String),
    Watch(String),
    Wait(String),
}

pub struct Budget {
    mode: Mode,
    clock: Monotonic,
    start: u64,
    seconds: u64,
    remaining: Cell<u8>,
}

impl Budget {
    pub fn new(clock: Monotonic, timeout: Option<&str>, mode: Mode) -> Result<Self> {
        let start = clock.now_nanos();
        let seconds = match timeout {
            Some(t) => duration(t, "--timeout")?.min(WINDOW),
            None => WINDOW,
        };
        Ok(Self {
            mode,
            clock,
            start,
            seconds,
            remaining: Cell::new(REQUESTS),
        })
    }

    fn available(&self) -> Result<Duration> {
        if self.remaining.get() == 0 {
            return Err(Error::RequestLimit(REQUESTS));
        }
        let elapsed = Duration::from_nanos(self.clock.now_nanos().saturating_sub(self.start));
        Duration::from_secs(self.seconds)
            .checked_sub(elapsed)
            .filter(|left| !left.is_zero())
            .ok_or(Error::TimeLimit(self.seconds))
    }

    pub fn charge(&self) -> Result<()> {
        self.available()?;
        self.remaining.set(self.remaining.get() - 1);
        Ok(())
    }

    fn watch_seconds(&self) -> Result<u64> {
        if let Mode::Follow(_) = self.mode
            && self.remaining.get() < 2
        {
            return Err(Error::RequestLimit(REQUESTS));
        }
        // Leave a second for a final snapshot and returning the command's output.
        let seconds = self.available()?.as_secs().saturating_sub(1);
        if seconds == 0 {
            return Err(Error::TimeLimit(self.seconds));
        }
        Ok(seconds.min(10))
    }

    pub fn stop(&self, limit: Error, client: &Client<'_>) -> Result<()> {
        let resume = |command: &str| {
            let mut command = command.to_owned();
            if self.seconds < WINDOW {
                command.push_str(&format!(" --timeout={}s", self.seconds));
            }
            let command = client.scoped(command);
            format!("{limit}. Continue (best effort) with {command}")
        };
        match &self.mode {
            Mode::Wait(command) => Err(Error::RolloutPending(resume(command))),
            Mode::Follow(command) | Mode::Watch(command) => {
                notice(&format!("{}\n", resume(command)));
                Ok(())
            }
        }
    }
}

pub fn quote(word: &str) -> String {
    if !word.is_empty()
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.=/:,".contains(&b))
    {
        word.into()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

pub fn version(object: &Value) -> Result<&str> {
    let version = text(&object["metadata"], "resourceVersion")?;
    if version.is_empty() {
        return Err(Error::Response("empty metadata.resourceVersion"));
    }
    Ok(version)
}

pub fn named(mut collection: String, name: &str) -> String {
    parameter(
        &mut collection,
        "fieldSelector",
        &format!("metadata.name={name}"),
    );
    collection
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "UPPERCASE")]
pub enum Change {
    Added,
    Modified,
    Deleted,
    Bookmark,
    Error,
}

#[derive(Deserialize)]
struct Event {
    #[serde(rename = "type")]
    change: Change,
    object: Value,
}

pub enum Step {
    Next,
    Refresh,
    Done,
}

pub enum Cursor {
    After(String),
    Current,
}

impl Client<'_> {
    pub fn scoped(&self, mut command: String) -> String {
        if let Some(context) = self.context {
            command.push_str(&format!(" --context {}", quote(context)));
        }
        if let Some(ns) = self.ns {
            command.push_str(&format!(" -n {ns}"));
        } else {
            command.push_str(" -A");
        }
        command
    }

    pub fn watch(
        &self,
        collection: &str,
        cursor: &mut Cursor,
        mut on_change: impl FnMut(Change, &mut Value) -> Result<ControlFlow<()>>,
    ) -> Result<Step> {
        let budget = self
            .budget
            .as_ref()
            .ok_or_else(|| Error::Input("watch requires a command budget".into()))?;
        let mut path = collection.to_owned();
        parameter(&mut path, "watch", "true");
        if let Cursor::After(version) = cursor {
            parameter(&mut path, "resourceVersion", version);
        }
        parameter(
            &mut path,
            "timeoutSeconds",
            &budget.watch_seconds()?.to_string(),
        );
        let expired = || {
            notice(
                "Watch expired (410 Gone). History may be missing. Refreshing from the API server.\n",
            );
            Ok(Step::Refresh)
        };
        let body = match self.get(&path, JSON) {
            Err(Error::Status(410) | Error::Server { status: 410, .. }) => return expired(),
            result => result?,
        };
        for event in serde_json::Deserializer::from_slice(&body).into_iter::<Event>() {
            let Event { change, mut object } = event?;
            match change {
                Change::Error if object["code"] == 410 => return expired(),
                Change::Error => {
                    let status = match object["code"].as_u64() {
                        Some(code) => u16::try_from(code)
                            .map_err(|_| Error::Response("status code out of range"))?,
                        None => 200,
                    };
                    return Err(status_error(&object, status, None)?);
                }
                Change::Bookmark => {}
                Change::Added | Change::Modified | Change::Deleted => {
                    if on_change(change, &mut object)?.is_break() {
                        return Ok(Step::Done);
                    }
                }
            }
            // A current watch's synthetic ADDED can carry the same expired last-modification version.
            if change != Change::Added || matches!(cursor, Cursor::After(_)) {
                *cursor = Cursor::After(version(&object)?.to_owned());
            }
        }
        Ok(Step::Next)
    }
}
