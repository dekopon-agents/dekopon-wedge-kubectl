use std::{collections::BTreeMap, io::Write, ops::ControlFlow};

use dekopon_provider_sdk::Stdout;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{
    Error, Result, Target,
    api::{Catalog, Client, View, array_mut, count, parameter, selector, text},
    change::{Mutation, resource_version},
    output::Table,
    watch::{self, Change, Cursor, Step},
};

#[derive(clap::Subcommand, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub enum Action {
    /// Wait for completion (get and watch the workload, up to 10 GETs in 55s)
    Status {
        #[command(flatten)]
        #[serde(with = "crate::joined")]
        #[schemars(with = "String")]
        target: Target,
        /// Use --watch=false to read once (3 GETs, exit 1 if unfinished)
        #[arg(
            long,
            action = clap::ArgAction::Set,
            default_value_t = true,
            num_args = 0..=1,
            default_missing_value = "true",
            require_equals = true
        )]
        watch: bool,
        /// Shorten the wait, e.g. --timeout=30s
        #[arg(long)]
        timeout: Option<String>,
    },
    /// List revisions or show one revision's pod template
    History {
        #[command(flatten)]
        #[serde(with = "crate::joined")]
        #[schemars(with = "String")]
        target: Target,
        #[arg(long)]
        revision: Option<u64>,
    },
    /// Change the pod template to trigger a restart (4 calls)
    Restart {
        #[command(flatten)]
        #[serde(with = "crate::joined")]
        #[schemars(with = "String")]
        target: Target,
    },
    /// Change to the previous or specified pod template (up to 14 calls)
    Undo {
        #[command(flatten)]
        #[serde(with = "crate::joined")]
        #[schemars(with = "String")]
        target: Target,
        #[arg(long)]
        to_revision: Option<u64>,
    },
    /// Pause a Deployment (4 calls)
    Pause {
        #[command(flatten)]
        #[serde(with = "crate::joined")]
        #[schemars(with = "String")]
        target: Target,
    },
    /// Resume a Deployment (4 calls)
    Resume {
        #[command(flatten)]
        #[serde(with = "crate::joined")]
        #[schemars(with = "String")]
        target: Target,
    },
    #[command(external_subcommand)]
    Unsupported(Vec<String>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Workload {
    Deployment,
    StatefulSet,
    DaemonSet,
}

impl Client<'_> {
    pub fn rollout(&self, action: &Action, out: &mut Stdout) -> Result<()> {
        let target = match action {
            Action::Status {
                watch: false,
                timeout: Some(_),
                ..
            } => return Err(Error::Input("omit --timeout with --watch=false".into())),
            Action::Status { target, .. }
            | Action::History { target, .. }
            | Action::Restart { target }
            | Action::Undo { target, .. }
            | Action::Pause { target }
            | Action::Resume { target } => target,
            Action::Unsupported(_) => {
                return Err(Error::Input("see kubectl rollout --help".into()));
            }
        };
        let (resource, name) = target.parts()?;
        let target = &target.resource;
        let catalog = self.discover()?;
        let kind = catalog.find(resource)?;
        let workload = match (kind.group.as_str(), kind.kind.as_str(), kind.namespaced()) {
            ("apps", "Deployment", true) => Workload::Deployment,
            ("apps", "StatefulSet", true) => Workload::StatefulSet,
            ("apps", "DaemonSet", true) => Workload::DaemonSet,
            _ => {
                return Err(Error::Input(
                    "rollout requires a deployment, statefulset or daemonset".into(),
                ));
            }
        };
        let path = kind.path(self.ns, Some(name))?;
        let object = self.json(&path)?;
        let (operation, body, result) = match action {
            Action::Status { .. } => {
                let mut last_pending = String::new();
                let mut observe = |object: &Value| {
                    if workload == Workload::Deployment && object["spec"]["paused"] == true {
                        return Err(Error::RolloutPending(format!(
                            "deployment \"{name}\" is paused"
                        )));
                    }
                    match workload.status(name, object) {
                        Ok(message) => {
                            writeln!(out, "{message}")?;
                            Ok(ControlFlow::Break(()))
                        }
                        Err(Error::RolloutPending(message)) if self.budget.is_some() => {
                            let version = watch::version(object)?;
                            if last_pending != version {
                                writeln!(out, "{message}")?;
                                version.clone_into(&mut last_pending);
                            }
                            Ok(ControlFlow::Continue(()))
                        }
                        Err(error) => Err(error),
                    }
                };
                if observe(&object)?.is_break() {
                    return Ok(());
                }
                let collection = watch::named(kind.path(self.ns, None)?, name);
                let mut cursor = Cursor::After(watch::version(&object)?.to_owned());
                loop {
                    match self.watch(&collection, &mut cursor, |change, value| {
                        if change == Change::Deleted {
                            return Err(Error::RolloutFailed(format!("{target} was deleted")));
                        }
                        observe(value)
                    })? {
                        Step::Done => return Ok(()),
                        Step::Next => {}
                        Step::Refresh => {
                            let current = self.json(&path)?;
                            if observe(&current)?.is_break() {
                                return Ok(());
                            }
                            cursor = Cursor::Current;
                        }
                    }
                }
            }
            Action::History { revision, .. } => {
                let revisions = self.revisions(&catalog, workload, &object, View::Json)?;
                return workload.history(revisions, revision.unwrap_or(0), out);
            }
            Action::Pause { .. } | Action::Resume { .. } => {
                if workload != Workload::Deployment {
                    return Err(Error::Input("pause and resume require a deployment".into()));
                }
                let pause = matches!(action, Action::Pause { .. });
                (
                    Mutation::Merge,
                    json!({"metadata":{"resourceVersion":resource_version(&object)?},"spec":{"paused":pause}}),
                    if pause { "paused" } else { "resumed" },
                )
            }
            Action::Restart { .. } => {
                check_paused(&object)?;
                let now = OffsetDateTime::from_unix_timestamp_nanos(
                    i128::from(self.clock.now_unix_millis()) * 1_000_000,
                )
                .map_err(time::Error::from)?
                .format(&Rfc3339)
                .map_err(time::Error::from)?;
                (
                    Mutation::Merge,
                    json!({"metadata":{"resourceVersion":resource_version(&object)?},"spec":{"template":{"metadata":{"annotations":{"kubectl.kubernetes.io/restartedAt":now}}}}}),
                    "restarted",
                )
            }
            Action::Undo { to_revision, .. } => {
                check_paused(&object)?;
                let version = resource_version(&object)?;
                let mut revisions = self.revisions(&catalog, workload, &object, View::Complete)?;
                let mut record = match *to_revision {
                    Some(number) if number != 0 => revisions.remove(&number),
                    _ => revisions.into_values().rev().nth(1),
                }
                .ok_or_else(|| {
                    Error::Input("no matching prior revision, check kubectl rollout history".into())
                })?;
                let template = workload.template(&mut record)?;
                if workload == Workload::Deployment
                    && let Some(labels) = template
                        .get_mut("metadata")
                        .and_then(|m| m.get_mut("labels"))
                        .and_then(Value::as_object_mut)
                {
                    labels.remove("pod-template-hash");
                }
                (
                    Mutation::Json,
                    json!([
                        {"op":"test","path":"/metadata/resourceVersion","value":version},
                        {"op":"replace","path":"/spec/template","value":template}
                    ]),
                    "rolled back",
                )
            }
            Action::Unsupported(_) => {
                return Err(Error::Input("see kubectl rollout --help".into()));
            }
        };
        self.mutate(&path, operation, &body)?;
        writeln!(out, "{target} {result}")?;
        Ok(())
    }

    fn revisions(
        &self,
        catalog: &Catalog,
        workload: Workload,
        object: &Value,
        view: View<'_>,
    ) -> Result<BTreeMap<u64, Value>> {
        let uid = text(&object["metadata"], "uid")?;
        let child = match workload {
            Workload::Deployment => "replicasets.apps",
            Workload::StatefulSet | Workload::DaemonSet => "controllerrevisions.apps",
        };
        let kind = catalog.find(child)?;
        if !kind.namespaced() {
            return Err(Error::Response("unexpected revision scope"));
        }
        let mut path = kind.path(self.ns, None)?;
        parameter(
            &mut path,
            "labelSelector",
            &selector(object)?.ok_or(Error::Response("missing workload selector"))?,
        );
        let mut list = self.fetch(path, view, true)?;
        let mut revisions = BTreeMap::new();
        for item in array_mut(&mut list, "items")?.drain(..) {
            let metadata = &item["metadata"];
            if !metadata["ownerReferences"]
                .as_array()
                .is_some_and(|owners| {
                    owners
                        .iter()
                        .any(|owner| owner["controller"] == true && owner["uid"] == uid)
                })
            {
                continue;
            }
            let annotations = &metadata["annotations"];
            let number = match workload {
                Workload::Deployment => {
                    text(annotations, "deployment.kubernetes.io/revision")?.parse::<u64>()?
                }
                Workload::StatefulSet | Workload::DaemonSet => item["revision"]
                    .as_u64()
                    .ok_or(Error::Response("revision"))?,
            };
            revisions.insert(number, item);
        }
        Ok(revisions)
    }
}

fn check_paused(object: &Value) -> Result<()> {
    if object["spec"]["paused"] == true {
        return Err(Error::Input(
            "resume the deployment before restart or undo".into(),
        ));
    }
    Ok(())
}

impl Workload {
    fn template(self, item: &mut Value) -> Result<&mut serde_json::Map<String, Value>> {
        let path = match self {
            Self::Deployment => "/spec/template",
            Self::StatefulSet | Self::DaemonSet => "/data/spec/template",
        };
        let template = item
            .pointer_mut(path)
            .and_then(Value::as_object_mut)
            .ok_or(Error::Response("missing revision pod template"))?;
        template.remove("$patch");
        Ok(template)
    }

    fn history(
        self,
        mut revisions: BTreeMap<u64, Value>,
        revision: u64,
        out: &mut Stdout,
    ) -> Result<()> {
        if revision != 0 {
            let item = revisions.get_mut(&revision).ok_or_else(||Error::Input(format!(
                "unable to find the specified revision {revision} in the history, omit --revision to list available revisions"
            )))?;
            writeln!(out, "Revision: {revision}\nPod Template:")?;
            write!(out, "{}", serde_saphyr::to_string(self.template(item)?)?)?;
            return Ok(());
        }
        let mut table = Table::new(&["REVISION", "CHANGE-CAUSE"]);
        for (number, item) in revisions {
            let cause = item["metadata"]["annotations"]["kubernetes.io/change-cause"]
                .as_str()
                .unwrap_or("<none>");
            table.rows.push(vec![number.to_string(), cause.into()]);
        }
        table.print(out, false)
    }
}

impl Workload {
    fn status(self, name: &str, object: &Value) -> Result<String> {
        use Error::{RolloutFailed as Failed, RolloutPending as Pending};
        let spec = &object["spec"];
        let status = &object["status"];
        let label = match self {
            Self::Deployment => "deployment",
            Self::StatefulSet => "statefulset",
            Self::DaemonSet => "daemon set",
        };
        if self != Self::Deployment && spec["updateStrategy"]["type"] == "OnDelete" {
            return Err(Failed(
                "rollout status is only available for RollingUpdate strategy type".into(),
            ));
        }
        let generation = object["metadata"]["generation"]
            .as_u64()
            .ok_or(Error::Response("metadata.generation"))?;
        if count(status, "observedGeneration")? < generation {
            return Err(Pending(format!(
                "Waiting for {label} spec update to be observed..."
            )));
        }
        let waiting = |message: String| {
            Pending(format!(
                "Waiting for {label} \"{name}\" rollout to finish: {message}..."
            ))
        };
        match self {
            Self::Deployment => {
                if status["conditions"].as_array().is_some_and(|conditions| {
                    conditions.iter().any(|c| {
                        c["type"] == "Progressing" && c["reason"] == "ProgressDeadlineExceeded"
                    })
                }) {
                    return Err(Failed(format!(
                        "deployment \"{name}\" exceeded its progress deadline"
                    )));
                }
                let desired = spec["replicas"]
                    .as_u64()
                    .ok_or(Error::Response("spec.replicas"))?;
                let updated = count(status, "updatedReplicas")?;
                let replicas = count(status, "replicas")?;
                let available = count(status, "availableReplicas")?;
                if updated < desired {
                    return Err(waiting(format!(
                        "{updated} out of {desired} new replicas have been updated"
                    )));
                }
                if replicas > updated {
                    return Err(waiting(format!(
                        "{} old replicas are pending termination",
                        replicas - updated
                    )));
                }
                if available < updated {
                    return Err(waiting(format!(
                        "{available} of {updated} updated replicas are available"
                    )));
                }
            }
            Self::DaemonSet => {
                let desired = status["desiredNumberScheduled"]
                    .as_u64()
                    .ok_or(Error::Response("desiredNumberScheduled"))?;
                let updated = count(status, "updatedNumberScheduled")?;
                let available = count(status, "numberAvailable")?;
                if updated < desired {
                    return Err(waiting(format!(
                        "{updated} out of {desired} new pods have been updated"
                    )));
                }
                if available < desired {
                    return Err(waiting(format!(
                        "{available} of {desired} updated pods are available"
                    )));
                }
            }
            Self::StatefulSet => {
                let desired = spec["replicas"]
                    .as_u64()
                    .ok_or(Error::Response("spec.replicas"))?;
                let ready = count(status, "readyReplicas")?;
                if ready < desired {
                    return Err(Pending(format!(
                        "Waiting for {} pods to be ready...",
                        desired - ready
                    )));
                }
                let updated = count(status, "updatedReplicas")?;
                if let Some(partition) = spec["updateStrategy"]["rollingUpdate"].get("partition") {
                    let partition = partition.as_u64().ok_or(Error::Response("partition"))?;
                    let required = desired.saturating_sub(partition);
                    if updated < required {
                        return Err(Pending(format!(
                            "Waiting for partitioned roll out to finish: {updated} out of {required} new pods have been updated..."
                        )));
                    }
                    return Ok(format!(
                        "partitioned roll out complete: {updated} new pods have been updated..."
                    ));
                }
                let revision = text(status, "updateRevision")?;
                if updated < desired || status["currentRevision"] != revision {
                    return Err(Pending(format!(
                        "Waiting for statefulset rolling update to complete {updated} pods at revision {revision}..."
                    )));
                }
                return Ok(format!(
                    "statefulset rolling update complete {} pods at revision {revision}...",
                    count(status, "currentReplicas")?
                ));
            }
        }
        Ok(format!("{label} \"{name}\" successfully rolled out"))
    }
}
