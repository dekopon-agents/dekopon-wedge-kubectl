mod api;
mod change;
mod explain;
mod logs;
mod output;
mod rollout;
mod top;
mod watch;

use std::collections::BTreeMap;
use std::io::Write;

use clap::Parser;
use dekopon_provider_sdk::provider::endpoint::{Base, InvalidBase};
use dekopon_provider_sdk::provider::{
    Clock, Http, HttpBuildError, HttpError, HttpErrorCode, Monotonic, Settings, Storage, Workspace,
};
use dekopon_provider_sdk::{
    Capability, Code, EffectKind, Failure, Proposal, Provider, RiskLevel, Stdout, Usage,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use api::Client;
use logs::LogOptions;
use output::Table;
use watch::{Budget, Mode};

#[derive(Parser, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[command(
    name = "kubectl",
    disable_help_subcommand = true,
    before_help = "kubectl config get-contexts
kubectl get pods -n default
kubectl describe pod api -n default
kubectl logs api --previous -n default
kubectl logs api --tail=-1
kubectl get pod api -o yaml --show-managed-fields
kubectl describe node/worker
kubectl auth can-i get pods --subresource=log
kubectl explain pod.spec.containers
kubectl top pod --sort-by=memory
kubectl top pod api --containers
kubectl top node worker
kubectl logs api -f -c app
kubectl get pods -w -l app=api
kubectl get pods --watch-only
kubectl rollout status deployment api --timeout=30s
kubectl rollout status deployment/api --watch=false
kubectl rollout history deployment/api --revision=2

Preview with kubectl.change (after discovery, 2 calls per diff or 1 per apply document)
kubectl diff -f workload.yaml
kubectl apply -f workload.yaml --dry-run=server
Changes persist by default (1 write per object, plus a GET for scale or rollout)
Undo also lists revisions (up to 10 pages).
kubectl apply -f workload.yaml
kubectl patch deployment api --type=merge -p '{\"spec\":{\"replicas\":2}}'
kubectl scale deployment api --replicas=3 --current-replicas=2
kubectl rollout restart deployment/api
kubectl rollout pause deployment/api
kubectl rollout resume deployment/api
kubectl rollout undo deployment/api
Deletion requires kubectl.delete (1 DELETE per object after discovery)
kubectl delete deployment api --dry-run=server

Describe, patch, scale and rollout take TYPE/NAME or TYPE NAME.
Named top costs 3 GETs. Describe costs up to 13 GETs including events.
Use --context NAME with multiple clusters. Discovery costs two GETs.
Lists stop at ten pages of 500. Logs default to the last 1,000 lines.
Follow and watch include discovery in 10 GETs or 55s. Shorten with --timeout=15s.
Follow needs get on pods/log and get and watch on pods. Watch a type with list and watch.
Rollout status needs get and watch on the workload. Use --watch=false for one GET after discovery.
Exit 75: the server rate limited a request, and earlier ones may have succeeded; stderr gives the wait if the server named one. Exit 124: a request timed out."
)]
pub struct Args {
    #[arg(long, global = true)]
    context: Option<String>,
    #[arg(short = 'n', long, global = true)]
    namespace: Option<String>,
    #[arg(short = 'A', long, global = true)]
    all_namespaces: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(clap::Args, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Target {
    /// Use TYPE NAME or TYPE/NAME for one object
    #[arg(value_name = "TYPE or TYPE/NAME")]
    resource: String,
    #[serde(deserialize_with = "Target::required_name")]
    #[schemars(with = "String")]
    name: Option<String>,
}

impl Target {
    fn required_name<'de, D: serde::Deserializer<'de>>(
        input: D,
    ) -> Result<Option<String>, D::Error> {
        String::deserialize(input).map(Some)
    }

    fn parts(&self) -> Result<(&str, &str)> {
        let invalid =
            || Error::Input("use TYPE/NAME or TYPE NAME, for example deployment/api".into());
        let (resource, name) = match &self.name {
            Some(name) => (self.resource.as_str(), name.as_str()),
            None => self.resource.split_once('/').ok_or_else(invalid)?,
        };
        if resource.is_empty() || resource.contains('/') || name.is_empty() || name.contains('/') {
            return Err(invalid());
        }
        Ok((resource, name))
    }

    fn split(&mut self) -> Result<(), Usage> {
        let (resource, name) = self.parts().map_err(|e| Usage::new(e.to_string()))?;
        if self.name.is_none() {
            let end = resource.len();
            self.name = Some(name.to_owned());
            self.resource.truncate(end);
        }
        Ok(())
    }
}

mod joined {
    use super::Target;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(target: &Target, serializer: S) -> Result<S::Ok, S::Error> {
        match &target.name {
            Some(name) => serializer.collect_str(&format_args!("{}/{name}", target.resource)),
            None => serializer.serialize_str(&target.resource),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Target, D::Error> {
        Ok(Target {
            resource: String::deserialize(deserializer)?,
            name: None,
        })
    }
}

#[derive(clap::Subcommand, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
enum Command {
    /// List or fetch resources, including custom resources
    Get(GetOptions),
    /// Show the object and its events
    Describe(Target),
    /// Read or follow pod or workload logs
    Logs(LogOptions),
    /// List events, optionally filtered by TYPE/NAME and event types
    Events {
        #[arg(long = "for", value_name = "TYPE/NAME")]
        target: Option<String>,
        #[arg(long, value_delimiter = ',')]
        types: Vec<String>,
    },
    /// Describe a field from OpenAPI v3 (4 GETs)
    Explain {
        #[arg(value_name = "TYPE[.FIELD...]")]
        target: String,
        #[arg(long)]
        recursive: bool,
        #[arg(long)]
        api_version: Option<String>,
    },
    /// Show pod or node CPU and memory usage (up to 12 GETs)
    Top(top::Options),
    /// Change resources with server-side apply (one PATCH per document)
    Apply {
        #[arg(short = 'f', long, value_name = "FILE|-")]
        filename: String,
        #[arg(long)]
        dry_run: Option<change::DryRun>,
        #[arg(long)]
        force_conflicts: bool,
    },
    /// Preview server-side apply (0 unchanged, 1 different, 2 error)
    Diff {
        #[arg(short = 'f', long, value_name = "FILE|-")]
        filename: String,
    },
    /// Change a named resource with one PATCH
    Patch(change::Patch),
    /// Change replicas with a scale GET and conditional PATCH
    Scale(change::Scale),
    /// Delete by name or file, or list matches first with -l (up to 10 pages)
    Delete(change::Delete),
    /// Wait for rollout status or read history (up to 13 GETs), or change a rollout with kubectl.change
    #[command(subcommand)]
    Rollout(rollout::Action),
    /// Show installed resources and preferred versions
    ApiResources,
    /// Show the server version
    Version,
    /// Check access with auth can-i VERB TYPE [--subresource=NAME] (2 GETs and 1 review POST)
    Auth {
        #[arg(value_parser=["can-i"])]
        action: String,
        verb: String,
        resource: String,
        #[arg(long)]
        subresource: Option<String>,
    },
    /// List configured clusters with config get-contexts
    Config {
        #[arg(value_parser=["get-contexts"])]
        action: String,
    },
    #[command(external_subcommand)]
    Unsupported(Vec<String>),
}

#[derive(clap::Args, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GetOptions {
    #[arg(
        required_unless_present_any = ["raw", "watch", "watch_only"],
        value_name = "TYPE[,TYPE] [NAME...] or TYPE/NAME"
    )]
    targets: Vec<String>,
    #[arg(long, conflicts_with_all=["targets","output","selector","field_selector","sort_by","no_headers"])]
    raw: Option<String>,
    #[arg(short = 'l', long)]
    selector: Option<String>,
    #[arg(long)]
    field_selector: Option<String>,
    #[arg(long)]
    sort_by: Option<String>,
    #[arg(long)]
    no_headers: bool,
    #[arg(
        short = 'o',
        long,
        value_name = "wide|json|yaml|name|jsonpath=...|custom-columns=..."
    )]
    output: Option<String>,
    /// Include metadata.managedFields in JSON or YAML, also when watching
    #[arg(long)]
    show_managed_fields: bool,
    /// List one type and watch changes (list and watch, up to 10 GETs in 55s)
    #[arg(short = 'w', long)]
    watch: bool,
    /// Watch changes without printing the initial list
    #[arg(long)]
    watch_only: bool,
    /// Shorten the watch window, e.g. --timeout=15s
    #[arg(long)]
    timeout: Option<String>,
}

#[derive(PartialEq, Eq)]
enum Grant {
    Get,
    Logs,
    CanI,
    Change,
    Delete,
}

impl Command {
    fn grant(&self) -> Result<Grant> {
        match self {
            Self::Get(g) if g.watch || g.watch_only => {
                if g.raw.is_some()
                    || g.targets.len() != 1
                    || g.targets
                        .iter()
                        .any(|t| t.is_empty() || t.contains([',', '/']))
                    || g.sort_by.is_some()
                    || (g.watch && g.watch_only)
                {
                    return Err(Error::Input(
                        "use get TYPE --watch or get TYPE --watch-only without --raw or --sort-by"
                            .into(),
                    ));
                }
                Ok(Grant::Get)
            }
            Self::Get(g) if g.timeout.is_some() => Err(Error::Input(
                "use --timeout with --watch or --watch-only".into(),
            )),
            Self::Get(g) => g.raw.as_deref().map_or(Ok(Grant::Get), api::raw_grant),
            Self::Logs(_) => Ok(Grant::Logs),
            Self::Auth { .. } => Ok(Grant::CanI),
            Self::Apply { .. }
            | Self::Diff { .. }
            | Self::Patch(_)
            | Self::Scale(_)
            | Self::Rollout(
                rollout::Action::Restart { .. }
                | rollout::Action::Undo { .. }
                | rollout::Action::Pause { .. }
                | rollout::Action::Resume { .. },
            ) => Ok(Grant::Change),
            Self::Delete(_) => Ok(Grant::Delete),
            Self::Rollout(rollout::Action::Unsupported(words)) => Err(Error::Unsupported(format!(
                "rollout {}",
                words.first().map_or("", String::as_str)
            ))),
            Self::Rollout(rollout::Action::Status { .. } | rollout::Action::History { .. })
            | Self::Explain { .. }
            | Self::Top(_)
            | Self::Config { .. }
            | Self::Describe(_)
            | Self::Events { .. }
            | Self::ApiResources
            | Self::Version => Ok(Grant::Get),
            Self::Unsupported(words) => Err(Error::Unsupported(
                words.first().cloned().unwrap_or_else(|| "command".into()),
            )),
        }
    }
}

pub struct Kubectl;

impl Provider for Kubectl {
    const ID: &'static str = "kubectl";
    const COMMAND_WORDS: &'static [&'static str] = &["kubectl"];
    const DESCRIPTION: &'static str =
        "Inspect Kubernetes, preview and change workloads, or delete resources";
    type Args = Args;
    type Capabilities = (Get, Logs, CanI, Change, Delete);

    fn propose(mut args: Args, _stdin_piped: bool) -> Result<Proposal<Self>, Usage> {
        if let Command::Describe(target) | Command::Patch(change::Patch { target, .. }) =
            &mut args.command
        {
            target.split()?;
        }
        Ok(match args.command.grant() {
            // The SDK renders usage errors as exit 2. Run refusals locally for exit 1 before any HTTP.
            Ok(Grant::Get) | Err(_) => Proposal::to::<Get>(args),
            Ok(Grant::Logs) => Proposal::to::<Logs>(args),
            Ok(Grant::CanI) => Proposal::to::<CanI>(args),
            Ok(Grant::Change) => Proposal::to::<Change>(args),
            Ok(Grant::Delete) => Proposal::to::<Delete>(args),
        })
    }
}

macro_rules! capability {
    ($id:ident, $name:literal, $description:literal) => {
        capability!($id, $name, $description, ReadOnly, Low, (), |_| None);
    };
    ($id:ident, $name:literal, $description:literal, $effect:ident, $risk:ident, $storage:ty, $files:expr) => {
        pub struct $id;
        impl Capability for $id {
            type Provider = Kubectl;
            const NAME: &'static str = $name;
            const DESCRIPTION: &'static str = $description;
            const EFFECT: EffectKind = EffectKind::$effect;
            const RISK: RiskLevel = RiskLevel::$risk;
            type Input = Args;
            type Needs = (Http, Settings<Value>, Clock, Monotonic, $storage);
            type Error = Error;
            fn run(
                input: Args,
                (http, settings, clock, monotonic, files): Self::Needs,
                out: &mut Stdout,
            ) -> Result<()> {
                if input.command.grant()? != Grant::$id {
                    return Err(Error::Input("command does not match capability".into()));
                }
                let diff = matches!(input.command, Command::Diff { .. });
                let result = input.run(
                    http,
                    settings.into_inner(),
                    clock,
                    monotonic,
                    ($files)(files),
                    out,
                );
                match result {
                    Err(Error::Different) => Err(Error::Different),
                    Err(e) if diff => Err(Error::Diff(Box::new(e))),
                    other => other,
                }
            }
        }
    };
}
capability!(Get, "get", "Inspect Kubernetes resources and events");
capability!(Logs, "logs", "Read or follow Kubernetes pod logs");
capability!(
    CanI,
    "can-i",
    "Review the current identity's Kubernetes access"
);

capability!(
    Change,
    "change",
    "Preview, apply, patch, scale and change rollouts",
    ExternalWrite,
    High,
    Storage<Workspace>,
    Some
);
capability!(
    Delete,
    "delete",
    "Delete Kubernetes resources",
    ExternalWrite,
    Critical,
    Storage<Workspace>,
    Some
);

struct Context {
    server: Base,
    about: String,
}

fn contexts(settings: &Value) -> Result<BTreeMap<&str, Context>> {
    let mut errors = Vec::new();
    let mut result = BTreeMap::new();
    if let Some(fields) = settings.as_object() {
        for key in fields.keys().filter(|k| k.as_str() != "contexts") {
            errors.push(format!("unknown setting {key}"));
        }
    }
    if let Some(entries) = settings["contexts"].as_object() {
        for (name, value) in entries {
            if name.trim().is_empty() {
                errors.push("context name is empty".into());
            }
            if let Some(fields) = value.as_object() {
                for key in fields
                    .keys()
                    .filter(|k| !matches!(k.as_str(), "server" | "about"))
                {
                    errors.push(format!("unknown setting contexts.{name}.{key}"));
                }
            }
            let about = value["about"].as_str();
            if about.is_none() {
                errors.push(format!("contexts.{name}.about must be a string"));
            }
            match Base::parse(value["server"].as_str().unwrap_or("")) {
                Ok(server)
                    if server
                        .as_str()
                        .strip_prefix("https://")
                        .is_some_and(|host| !host.contains(['/', '\\', '%'])) =>
                {
                    if let Some(about) = about {
                        result.insert(
                            name.as_str(),
                            Context {
                                server,
                                about: about.to_owned(),
                            },
                        );
                    }
                }
                Ok(_) => errors.push(format!("contexts.{name}.server must be an HTTPS origin")),
                Err(reason) => errors.push(format!("contexts.{name}.server: {reason}")),
            }
        }
        if entries.is_empty() {
            errors.push("configure at least one context".into());
        }
    } else {
        errors.push("contexts must be a map".into());
    }
    if !errors.is_empty() {
        return Err(Error::Settings(errors.join(", ")));
    }
    Ok(result)
}

impl Args {
    fn run(
        self,
        http: Http,
        settings: Value,
        clock: Clock,
        monotonic: Monotonic,
        files: Option<Storage<Workspace>>,
        out: &mut Stdout,
    ) -> Result<()> {
        let budget = match &self.command {
            Command::Get(g) if g.watch || g.watch_only => Some(Budget::new(
                monotonic,
                g.timeout.as_deref(),
                Mode::Watch(g.continuation()),
            )?),
            Command::Logs(l) if l.follow => Some(Budget::new(
                monotonic,
                l.timeout.as_deref(),
                Mode::Follow(l.continuation()),
            )?),
            Command::Rollout(rollout::Action::Status {
                target,
                watch: true,
                timeout,
            }) => Some(Budget::new(
                monotonic,
                timeout.as_deref(),
                Mode::Wait(format!(
                    "kubectl rollout status {}",
                    watch::quote(&target.resource)
                )),
            )?),
            _ => None,
        };
        let clusters = contexts(&settings)?;
        if let Command::Config { .. } = self.command {
            let mut table = Table::new(&["NAME", "SERVER", "ABOUT"]);
            for (name, cluster) in clusters {
                table
                    .rows
                    .push(vec![name.into(), cluster.server.to_string(), cluster.about]);
            }
            return table.print(out, false);
        }
        let cluster = match self.context.as_deref() {
            Some(name) => clusters.get(name),
            None if clusters.len() == 1 => clusters.values().next(),
            None => None,
        }
        .ok_or_else(|| {
            Error::Input("select --context NAME from kubectl config get-contexts".into())
        })?;
        let ns = if self.all_namespaces {
            None
        } else {
            Some(api::namespace(
                self.namespace.as_deref().unwrap_or("default"),
            )?)
        };
        let client = Client {
            base: &cluster.server,
            context: self.context.as_deref(),
            http,
            clock,
            ns,
            budget,
        };
        let documents = change::Documents {
            files,
            explicit: self.namespace.as_deref(),
        };
        let result = self.command.execute(&client, documents, out);
        match (result, &client.budget) {
            (Err(limit @ (Error::RequestLimit(_) | Error::TimeLimit(_))), Some(budget)) => {
                budget.stop(limit, &client)
            }
            (result, _) => result,
        }
    }
}

impl Command {
    fn execute(
        self,
        client: &Client<'_>,
        documents: change::Documents<'_>,
        out: &mut Stdout,
    ) -> Result<()> {
        match self {
            Command::Apply {
                filename,
                dry_run,
                force_conflicts,
            } => client.apply(
                documents,
                &filename,
                change::Apply::Write {
                    dry_run,
                    force_conflicts,
                },
                out,
            )?,
            Command::Diff { filename } => {
                client.apply(documents, &filename, change::Apply::Diff, out)?
            }
            Command::Patch(options) => client.patch(options, out)?,
            Command::Scale(options) => client.scale(options, out)?,
            Command::Delete(options) => client.delete(documents, options, out)?,
            Command::Get(g) => match &g.raw {
                Some(path) => out.write_all(&client.get(path, api::ANY)?)?,
                None => client.resources(&g, out)?,
            },
            Command::Version => writeln!(
                out,
                "Server Version: {}",
                api::text(&client.json("/version")?, "gitVersion")?
            )?,
            Command::Explain {
                target,
                recursive,
                api_version,
            } => client.explain(&target, api_version.as_deref(), recursive, out)?,
            Command::Top(options) => client.top(options, out)?,
            Command::Rollout(action) => client.rollout(&action, out)?,
            Command::ApiResources => client.discover()?.print(out)?,
            Command::Describe(target) => {
                let (resource, name) = target.parts()?;
                client.describe(resource, name, out)?;
            }
            Command::Events { target, types } => client.events(target.as_deref(), &types, out)?,
            Command::Logs(l) => client.logs(l, out)?,
            Command::Auth {
                verb,
                resource,
                subresource,
                ..
            } => client.access(&verb, &resource, subresource.as_deref(), out)?,
            Command::Config { .. } | Command::Unsupported(_) => {
                return Err(Error::Input("see kubectl --help".into()));
            }
        }
        Ok(())
    }
}

fn notice(message: &str) {
    #[cfg(target_arch = "wasm32")]
    dekopon_provider_sdk::export_bindings::dekopon::stdio::streams::write_stderr(message);
    #[cfg(not(target_arch = "wasm32"))]
    eprint!("{message}");
}

type Result<T, E = Error> = std::result::Result<T, E>;

fn transport_message(error: &HttpError) -> &str {
    match error.code {
        HttpErrorCode::Dns => "Unable to connect to the server: no such host",
        HttpErrorCode::Connect => {
            "Unable to connect to the server: the connection was refused or the host is unreachable"
        }
        HttpErrorCode::Tls => {
            "Unable to connect to the server: the TLS handshake failed or its certificate isn't trusted"
        }
        HttpErrorCode::Timeout => "The server didn't answer in time",
        HttpErrorCode::Protocol => {
            "The connection to the server failed before a whole answer came (protocol)"
        }
        HttpErrorCode::Internal => {
            "The connection to the server failed before a whole answer came (internal)"
        }
        _ => &error.message,
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("differences found")]
    Different,
    #[error("{0}")]
    Diff(#[source] Box<Error>),
    #[error("{0} refused: {1}")]
    Refused(String, #[source] Box<Error>),
    #[error("{0} preview unavailable: {1}")]
    Preview(String, #[source] Box<Error>),
    #[error(
        "{cause}. Write outcome unknown, inspect with kubectl get --raw {path} before retrying"
    )]
    Unknown {
        path: String,
        #[source]
        cause: Box<Error>,
    },
    #[error("cannot read {path}: {cause:?}")]
    Workspace {
        path: String,
        cause: dekopon_provider_sdk::provider::workspace::Failure,
    },
    #[error("cannot read stdin: {0}")]
    Stdin(#[source] std::io::Error),
    #[error("invalid document: {0}")]
    Document(#[from] Box<serde_saphyr::DeserializeError>),
    #[error("invalid timestamp: {0}")]
    RestartTimestamp(#[from] time::Error),
    #[error("kubectl {0} is not supported yet\nSee kubectl --help for available commands.")]
    Unsupported(String),
    #[error("{0}")]
    Settings(String),
    #[error("{0}")]
    Input(String),
    #[error("invalid request: {0}")]
    Request(#[from] HttpBuildError),
    #[error("invalid path: {0}")]
    Path(#[from] InvalidBase),
    #[error("{}", transport_message(.0))]
    Transport(#[from] HttpError),
    #[error("Error from server{}: {message}", .reason.as_ref().map_or_else(String::new, |r| format!(" ({r})")))]
    Server {
        status: u16,
        reason: Option<String>,
        message: String,
    },
    #[error("Reached the {0}-request limit")]
    RequestLimit(u8),
    #[error("Reached the {0}s timeout")]
    TimeLimit(u64),
    #[error(
        "Error from server: the server responded with the status code {0} but did not return more information"
    )]
    Status(u16),
    #[error("invalid Kubernetes response: {0}")]
    Response(&'static str),
    #[error("invalid log timestamp: {0}")]
    Timestamp(#[from] time::error::Parse),
    #[error("invalid log timestamp: {0}")]
    Encoding(#[from] std::str::Utf8Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("YAML error: {0}")]
    Yaml(#[from] serde_saphyr::SerializeError),
    #[error("output failed: {0}")]
    Output(#[from] std::io::Error),
    #[error("invalid deployment revision: {0}")]
    Revision(#[from] std::num::ParseIntError),
    #[error("invalid metrics quantity: {0}")]
    Quantity(#[from] std::num::ParseFloatError),
    #[error("Metrics API not available")]
    MetricsUnavailable,
    #[error("{0}")]
    RolloutPending(String),
    #[error("{0}")]
    RolloutFailed(String),
    #[error("access denied{0}")]
    Denied(String),
}

impl Error {
    fn not_found(&self) -> bool {
        matches!(self, Self::Status(404) | Self::Server { status: 404, .. })
    }
}

impl Failure for Error {
    fn code(&self) -> Code {
        match self {
            Self::Different => Code::new("different"),
            Self::Diff(cause) => cause.code().exiting(2),
            Self::Refused(_, cause) | Self::Preview(_, cause) => cause.code(),
            Self::Unknown { .. } => Code::new("outcome-unknown"),
            Self::Workspace { .. } | Self::Stdin(_) | Self::Document(_) => Code::INVALID_INPUT,
            Self::RestartTimestamp(_) => Code::new("invalid-time"),
            Self::Settings(_) => Code::INVALID_SETTINGS,
            Self::Input(_) | Self::Request(_) | Self::Path(_) => Code::new("invalid-request"),
            Self::Unsupported(_) => Code::new("unsupported"),
            Self::Transport(error) if error.code == HttpErrorCode::Timeout => {
                Code::new(error.code.as_str()).exiting(124)
            }
            Self::Transport(error) => Code::new(error.code.as_str()),
            Self::Response(_)
            | Self::Encoding(_)
            | Self::Timestamp(_)
            | Self::Json(_)
            | Self::Revision(_)
            | Self::Quantity(_) => Code::new("invalid-response"),
            Self::TimeLimit(_) | Self::RequestLimit(_) => Code::new("command-limit"),
            Self::Status(429) | Self::Server { status: 429, .. } => {
                Code::new("server-error").exiting(75)
            }
            Self::Status(_) | Self::Server { .. } => Code::new("server-error"),
            Self::Output(_) | Self::Yaml(_) => Code::new("output-failed"),
            Self::MetricsUnavailable => Code::new("metrics-unavailable"),
            Self::RolloutPending(_) => Code::new("rollout-pending"),
            Self::RolloutFailed(_) => Code::new("rollout-failed"),
            Self::Denied(_) => Code::new("denied"),
        }
    }
}

dekopon_provider_sdk::export!(Kubectl);
