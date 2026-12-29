use std::{collections::BTreeMap, io::Write, ops::ControlFlow};

use dekopon_provider_sdk::Stdout;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    Error, Result,
    api::{Catalog, Client, View, array_mut, parameter, selector, text},
    output::Table,
    watch::{self, Change, Cursor, Step},
};

#[derive(clap::Subcommand, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub enum Action {
    /// Wait for completion (get and watch the workload, up to 10 GETs in 55s)
    Status {
        #[arg(value_name = "TYPE/NAME")]
        target: String,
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
        #[arg(value_name = "TYPE/NAME")]
        target: String,
        #[arg(long)]
        revision: Option<u64>,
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
        let (target, history) = match action {
            Action::Status {
                watch: false,
                timeout: Some(_),
                ..
            } => return Err(Error::Input("omit --timeout with --watch=false".into())),
            Action::Status { target, .. } => (target, None),
            Action::History { target, revision } => (target, Some(revision.unwrap_or(0))),
            Action::Unsupported(_) => {
                return Err(Error::Input("see kubectl rollout --help".into()));
            }
        };
        let (resource, name) = target
            .split_once('/')
            .ok_or_else(|| Error::Input("use TYPE/NAME, for example deployment/api".into()))?;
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
        if let Some(revision) = history {
            return self.history(&catalog, workload, &object, revision, out);
        }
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

    fn history(
        &self,
        catalog: &Catalog,
        workload: Workload,
        object: &Value,
        revision: u64,
        out: &mut Stdout,
    ) -> Result<()> {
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
        let mut list = self.fetch(path, View::Json, true)?;
        let mut revisions = BTreeMap::new();
        for item in array_mut(&mut list, "items")? {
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
            if revision == 0 {
                revisions.insert(
                    number,
                    annotations["kubernetes.io/change-cause"]
                        .as_str()
                        .unwrap_or("<none>"),
                );
            } else if number == revision {
                let path = match workload {
                    Workload::Deployment => "/spec/template",
                    Workload::StatefulSet | Workload::DaemonSet => "/data/spec/template",
                };
                let template = item
                    .pointer_mut(path)
                    .and_then(Value::as_object_mut)
                    .ok_or(Error::Response("missing revision pod template"))?;
                template.remove("$patch");
                writeln!(out, "Revision: {number}\nPod Template:")?;
                write!(out, "{}", serde_saphyr::to_string(template)?)?;
                return Ok(());
            }
        }
        if revision != 0 {
            return Err(Error::Input(format!(
                "unable to find the specified revision {revision} in the history, omit --revision to list available revisions"
            )));
        }
        let mut table = Table::new(&["REVISION", "CHANGE-CAUSE"]);
        for (number, cause) in revisions {
            table.rows.push(vec![number.to_string(), cause.into()]);
        }
        table.print(out, false)
    }
}

fn count(value: &Value, field: &'static str) -> Result<u64> {
    match value.get(field) {
        Some(n) => n.as_u64().ok_or(Error::Response(field)),
        None => Ok(0),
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
