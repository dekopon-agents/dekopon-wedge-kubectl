use dekopon_provider_sdk::Stdout;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, io::Write, ops::ControlFlow};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{
    Error, Result,
    api::{ANY, Client, View, array, parameter, segment, selector, text},
    notice,
    watch::{self, Change, Cursor, Step, quote},
};

#[derive(clap::Args, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LogOptions {
    #[arg(value_name = "POD or TYPE/NAME", conflicts_with = "selector")]
    target: Option<String>,
    #[arg(short = 'l', long)]
    selector: Option<String>,
    #[arg(short = 'c', long, conflicts_with = "all_containers")]
    container: Option<String>,
    #[arg(long)]
    all_containers: bool,
    #[arg(short = 'p', long)]
    previous: bool,
    /// Lines per container (default 1,000). Use --tail=-1 for the whole log
    #[arg(long, allow_negative_numbers = true)]
    tail: Option<i64>,
    #[arg(long, conflicts_with = "since_time")]
    since: Option<String>,
    #[arg(long)]
    since_time: Option<String>,
    #[arg(long)]
    timestamps: bool,
    /// Follow with snapshots (get pods/log, read and watch pods, up to 10 GETs in 55s)
    #[arg(short = 'f', long)]
    pub follow: bool,
    /// Shorten the follow window, e.g. --timeout=15s
    #[arg(long)]
    pub timeout: Option<String>,
}

enum Snapshot<'a> {
    Initial,
    Next(Option<&'a Boundary>),
    Previous(Option<&'a Boundary>),
}

impl LogOptions {
    pub fn continuation(&self) -> String {
        let mut line = "kubectl logs".to_owned();
        if let Some(target) = &self.target {
            line.push_str(&format!(" {}", quote(target)));
        }
        if self.follow {
            line.push_str(" --follow");
        }
        if let Some(labels) = &self.selector {
            line.push_str(&format!(" -l {}", quote(labels)));
        }
        if let Some(container) = &self.container {
            line.push_str(&format!(" -c {}", quote(container)));
        }
        if self.all_containers {
            line.push_str(" --all-containers");
        }
        if self.timestamps {
            line.push_str(" --timestamps");
        }
        if let Some(tail) = self.tail {
            line.push_str(&format!(" --tail={tail}"));
        }
        if let Some(since) = &self.since {
            line.push_str(&format!(" --since={}", quote(since)));
        } else if let Some(since) = &self.since_time {
            line.push_str(&format!(" --since-time={}", quote(since)));
        }
        line
    }

    fn snapshot(
        &self,
        pod: &str,
        container: &str,
        since: Option<u64>,
        read: Snapshot<'_>,
    ) -> String {
        let mut url = format!("{pod}/log");
        parameter(&mut url, "container", container);
        if self.previous || matches!(read, Snapshot::Previous(_)) {
            parameter(&mut url, "previous", "true");
        }
        let start = match read {
            Snapshot::Initial => {
                // With --tail=0, remember one line for overlap without printing it.
                let tail = self.tail.unwrap_or(1000);
                if tail != -1 {
                    let lines = tail.max(i64::from(self.follow));
                    parameter(&mut url, "tailLines", &lines.to_string());
                }
                self.since_time.as_deref()
            }
            Snapshot::Next(last) | Snapshot::Previous(last) => last
                .map(|b| b.stamp.as_str())
                .or(self.since_time.as_deref()),
        };
        if let Some(time) = start {
            parameter(&mut url, "sinceTime", time);
        } else if let Some(seconds) = since {
            parameter(&mut url, "sinceSeconds", &seconds.to_string());
        }
        if self.timestamps || self.follow {
            parameter(&mut url, "timestamps", "true");
        }
        url
    }
}

fn containers<'a>(pod: &'a Value, options: &LogOptions) -> Result<Vec<&'a str>> {
    let spec = &pod["spec"];
    let first = text(
        array(spec, "containers")?
            .first()
            .ok_or(Error::Response("empty containers"))?,
        "name",
    )?;
    let mut all = Vec::new();
    let mut choices = Vec::new();
    for (field, suffix) in [
        ("initContainers", " (init)"),
        ("containers", ""),
        ("ephemeralContainers", " (ephem)"),
    ] {
        if let Some(items) = spec[field].as_array() {
            for c in items {
                let name = text(c, "name")?;
                all.push(name);
                choices.push(format!("{name}{suffix}"));
            }
        }
    }
    if options.all_containers {
        return Ok(all);
    }
    let default = pod["metadata"]["annotations"]["kubectl.kubernetes.io/default-container"]
        .as_str()
        .filter(|name| all.contains(name))
        .unwrap_or(first);
    if all.len() > 1 {
        choices.rotate_left(spec["initContainers"].as_array().map_or(0, Vec::len));
        notice(&format!(
            "Defaulted container \"{default}\" out of: {}\n",
            choices.join(", ")
        ));
    }
    Ok(vec![default])
}

impl Client<'_> {
    pub fn logs(&self, mut options: LogOptions, out: &mut Stdout) -> Result<()> {
        if options.tail.is_some_and(|tail| tail < -1) {
            return Err(Error::Input(
                "--tail must be greater than or equal to -1".into(),
            ));
        }
        if self.ns.is_none() {
            return Err(Error::Input("select -n NAMESPACE for logs".into()));
        }
        if options.follow && options.previous {
            return Err(Error::Input(
                "omit --previous to follow a running container".into(),
            ));
        }
        if !options.follow && options.timeout.is_some() {
            return Err(Error::Input("use --timeout with --follow".into()));
        }
        let since = options
            .since
            .as_deref()
            .map(|value| watch::duration(value, "--since"))
            .transpose()?;
        if options.follow
            && let Some(seconds) = since
        {
            let cutoff = i128::from(self.clock.now_unix_millis()) * 1_000_000
                - i128::from(seconds) * 1_000_000_000;
            let start = OffsetDateTime::from_unix_timestamp_nanos(cutoff)
                .map_err(|e| Error::Input(format!("invalid --since cutoff: {e}")))?;
            options.since_time = Some(
                start
                    .format(&Rfc3339)
                    .map_err(|e| Error::Input(format!("invalid --since cutoff: {e}")))?,
            );
        }
        let (ty, name) = match options.target.as_deref() {
            Some(t) => {
                let (ty, name) = t.split_once('/').unwrap_or(("pods", t));
                (ty, Some(segment(name)?))
            }
            None if options.selector.is_some() => ("pods", None),
            None => return Err(Error::Input("use logs POD, TYPE/NAME or -l LABELS".into())),
        };
        let catalog = self.discover()?;
        let pods = catalog.find("pods")?;
        let kind = catalog.find(ty)?;
        if options.tail.is_none() {
            notice("Showing the last 1,000 lines per container. Set --tail to change this.\n");
        }
        let objects;
        let selected = if let Some(name) = name
            && std::ptr::eq(kind, pods)
        {
            let path = pods.path(self.ns, Some(name))?;
            if !options.follow
                && let Some(container) = &options.container
            {
                out.write_all(&self.get(
                    &options.snapshot(&path, container, since, Snapshot::Initial),
                    ANY,
                )?)?;
                return Ok(());
            }
            objects = self.json(&path)?;
            std::slice::from_ref(&objects)
        } else {
            let workload_selector;
            let labels = if let Some(name) = name {
                workload_selector = selector(&self.json(&kind.path(self.ns, Some(name))?)?)?
                    .ok_or_else(|| {
                        Error::Input("no pod selector, use logs POD or -l LABELS".into())
                    })?;
                &workload_selector
            } else {
                options
                    .selector
                    .as_deref()
                    .ok_or_else(|| Error::Input("use -l LABELS".into()))?
            };
            let mut path = pods.path(self.ns, None)?;
            parameter(&mut path, "labelSelector", labels);
            objects = self.fetch(path, View::Json, true)?;
            let list = array(&objects, "items")?;
            let first = list
                .first()
                .ok_or_else(|| Error::Input("no matching pods, check kubectl get pods".into()))?;
            if name.is_some() {
                let pod = list
                    .iter()
                    .find(|p| p["status"]["phase"] == "Running")
                    .unwrap_or(first);
                if list.len() > 1 {
                    notice(&format!(
                        "Found {} pods, using pod/{}\n",
                        list.len(),
                        text(&pod["metadata"], "name")?
                    ));
                }
                std::slice::from_ref(pod)
            } else {
                list
            }
        };
        let mut following = Vec::new();
        let mut stopped = None;
        let mut unread = Vec::new();
        let mut more = 0;
        for pod in selected {
            let name = text(&pod["metadata"], "name")?;
            let path = pods.path(self.ns, Some(name))?;
            let names = match &options.container {
                Some(container) => vec![container.as_str()],
                None => containers(pod, &options)?,
            };
            for container in names {
                let body = if stopped.is_none() {
                    let url = options.snapshot(&path, container, since, Snapshot::Initial);
                    match self.get(&url, ANY) {
                        Err(limit @ (Error::RequestLimit(_) | Error::TimeLimit(_))) => {
                            stopped = Some(limit);
                            None
                        }
                        result => Some(result?),
                    }
                } else {
                    None
                };
                let Some(body) = body else {
                    if unread.len() < 10 {
                        unread.push(format!("{name}/{container}"));
                    } else {
                        more += 1;
                    }
                    continue;
                };
                if !options.follow {
                    out.write_all(&body)?;
                    continue;
                }
                let mut stream = Follow {
                    name,
                    container,
                    instance: Instance::new(pod, container),
                    cursor: Cursor::Current,
                    boundary: None,
                };
                stream.write(
                    &body,
                    options.timestamps,
                    (options.tail != Some(0)).then_some(&mut *out),
                )?;
                if stream.instance.state(pod, container) == State::Running {
                    stream.cursor = Cursor::After(watch::version(pod)?.to_owned());
                    following.push(stream);
                }
            }
        }
        if let Some(limit) = stopped {
            let mut names = unread.join(", ");
            if more > 0 {
                names.push_str(&format!(" and {more} more"));
            }
            options.follow = false;
            let command = self.scoped(options.continuation());
            notice(&format!(
                "{limit}. Never read: {names}. Read them with {command}, or follow one pod at a time\n"
            ));
            return Ok(());
        }
        while !following.is_empty() {
            let mut active = Vec::new();
            for mut stream in following {
                let collection = watch::named(pods.path(self.ns, None)?, stream.name);
                let path = pods.path(self.ns, Some(stream.name))?;
                let mut state = State::Running;
                let step = self.watch(&collection, &mut stream.cursor, |change, value| {
                    // A buffered watch can contain both termination and the subsequent restart.
                    let observed = stream.instance.state(value, stream.container);
                    if observed != State::Running {
                        state = observed;
                    } else if change == Change::Deleted && state == State::Running {
                        state = State::Final;
                    }
                    Ok(if state == State::Lost {
                        ControlFlow::Break(())
                    } else {
                        ControlFlow::Continue(())
                    })
                })?;
                if let Step::Refresh = step {
                    let current = match self.json(&path) {
                        Err(e) if e.not_found() => {
                            stream.missing(e);
                            continue;
                        }
                        result => result?,
                    };
                    stream.cursor = Cursor::Current;
                    state = stream.instance.state(&current, stream.container);
                }
                let read = match state {
                    State::Running | State::Final => Snapshot::Next(stream.boundary.as_ref()),
                    State::Previous => Snapshot::Previous(stream.boundary.as_ref()),
                    State::Lost => {
                        notice(&format!(
                            "The selected container {}/{} is no longer retained. Final log lines may be missing.\n",
                            stream.name, stream.container
                        ));
                        continue;
                    }
                };
                let url = options.snapshot(&path, stream.container, since, read);
                let body = match self.get(&url, ANY) {
                    Err(e) if e.not_found() && state != State::Running => {
                        stream.missing(e);
                        continue;
                    }
                    result => result?,
                };
                stream.write(&body, options.timestamps, Some(out))?;
                if state == State::Running {
                    active.push(stream);
                }
            }
            following = active;
        }
        Ok(())
    }
}

struct Follow<'a> {
    name: &'a str,
    container: &'a str,
    instance: Instance<'a>,
    cursor: Cursor,
    boundary: Option<Boundary>,
}

struct Boundary {
    stamp: String,
    time: OffsetDateTime,
    occurrences: BTreeMap<Vec<u8>, usize>,
}

#[derive(PartialEq, Eq)]
enum State {
    Running,
    Final,
    Previous,
    Lost,
}

struct Instance<'a> {
    uid: Option<&'a str>,
    id: Option<&'a str>,
    restarts: u64,
}

fn container_status<'a>(pod: &'a Value, container: &str) -> &'a Value {
    [
        "containerStatuses",
        "initContainerStatuses",
        "ephemeralContainerStatuses",
    ]
    .iter()
    .filter_map(|field| pod["status"][field].as_array())
    .flatten()
    .find(|c| c["name"] == container)
    .unwrap_or(&Value::Null)
}

impl<'a> Instance<'a> {
    fn new(pod: &'a Value, container: &str) -> Self {
        let status = container_status(pod, container);
        Self {
            uid: pod["metadata"]["uid"].as_str(),
            id: status["containerID"].as_str(),
            restarts: status["restartCount"].as_u64().unwrap_or(0),
        }
    }

    fn state(&self, pod: &Value, container: &str) -> State {
        let current = container_status(pod, container);
        let last = &current["lastState"]["terminated"];
        let restarts = current["restartCount"].as_u64().unwrap_or(self.restarts);
        let changed = |original: Option<&str>, observed: &Value| {
            original.zip(observed.as_str()).is_some_and(|(a, b)| a != b)
        };
        if changed(self.uid, &pod["metadata"]["uid"]) || restarts > self.restarts.saturating_add(1)
        {
            return State::Lost;
        }
        if restarts > self.restarts
            || changed(self.id, &current["containerID"])
            || (current["state"]["waiting"].is_object() && last.is_object())
        {
            if changed(self.id, &last["containerID"]) {
                return State::Lost;
            }
            return State::Previous;
        }
        if matches!(
            pod["status"]["phase"].as_str(),
            Some("Succeeded" | "Failed")
        ) || current["state"]["terminated"].is_object()
        {
            return State::Final;
        }
        State::Running
    }
}

impl Follow<'_> {
    fn missing(&self, cause: Error) {
        notice(&format!(
            "{cause}. Final log lines for {}/{} may be missing.\n",
            self.name, self.container
        ));
    }

    fn write(&mut self, body: &[u8], timestamps: bool, mut out: Option<&mut Stdout>) -> Result<()> {
        let mut previous = self.boundary.take();
        for line in body.split_inclusive(|&c| c == b'\n') {
            let split = line
                .iter()
                .position(|&b| b == b' ')
                .ok_or(Error::Response("missing log timestamp"))?;
            let stamp = std::str::from_utf8(&line[..split])?;
            let time = OffsetDateTime::parse(stamp, &Rfc3339)?;
            let message = &line[split + 1..];
            if previous.as_ref().is_some_and(|last| time < last.time) {
                continue;
            }
            let repeated = previous.as_mut().is_some_and(|last| {
                time == last.time
                    && last.occurrences.get_mut(message).is_some_and(|count| {
                        if *count == 0 {
                            return false;
                        }
                        *count -= 1;
                        true
                    })
            });
            if self.boundary.as_ref().is_none_or(|last| time != last.time) {
                self.boundary = Some(Boundary {
                    stamp: stamp.into(),
                    time,
                    occurrences: BTreeMap::new(),
                });
            }
            if let Some(last) = &mut self.boundary {
                *last.occurrences.entry(message.into()).or_default() += 1;
            }
            if !repeated && let Some(writer) = &mut out {
                writer.write_all(if timestamps { line } else { message })?;
            }
        }
        if previous
            .as_ref()
            .is_some_and(|last| last.occurrences.values().any(|&count| count > 0))
        {
            notice("Lost log overlap. Rotation may have left a gap.\n");
            if self.boundary.is_none() {
                self.boundary = previous;
            }
        }
        Ok(())
    }
}
