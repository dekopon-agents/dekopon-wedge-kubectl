use dekopon_provider_sdk::Stdout;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    Error, Result,
    api::{Client, View, array, parameter, text},
    output::Table,
};

#[derive(clap::Args, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Options {
    resource: Resource,
    /// Read one pod or node (3 GETs including discovery)
    name: Option<String>,
    #[arg(short = 'l', long)]
    selector: Option<String>,
    #[arg(long)]
    containers: bool,
    #[arg(long)]
    sort_by: Option<Sort>,
}

#[derive(Clone, clap::ValueEnum, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum Resource {
    #[value(alias = "pods", alias = "po")]
    Pod,
    #[value(alias = "nodes", alias = "no")]
    Node,
}

#[derive(Clone, clap::ValueEnum, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum Sort {
    Cpu,
    Memory,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Identity<'a> {
    namespace: Option<&'a str>,
    name: &'a str,
    container: Option<&'a str>,
}

#[derive(Default)]
struct Usage {
    nanocores: f64,
    bytes: f64,
}

fn quantity(value: &str) -> Result<f64> {
    let end = value
        .trim_end_matches(|c: char| c.is_ascii_alphabetic())
        .len();
    let (number, unit) = value.split_at(end);
    let scale = match unit {
        "n" => 1e-9,
        "u" => 1e-6,
        "m" => 1e-3,
        "" => 1.0,
        "k" => 1e3,
        "M" => 1e6,
        "G" => 1e9,
        "T" => 1e12,
        "P" => 1e15,
        "E" => 1e18,
        "Ki" => 1024.,
        "Mi" => 1024_f64.powi(2),
        "Gi" => 1024_f64.powi(3),
        "Ti" => 1024_f64.powi(4),
        "Pi" => 1024_f64.powi(5),
        "Ei" => 1024_f64.powi(6),
        _ => return Err(Error::Response("unknown metrics unit")),
    };
    let scaled = number.parse::<f64>()? * scale;
    if !(0.0..=i64::MAX as f64).contains(&scaled) {
        return Err(Error::Response("metrics quantity out of range"));
    }
    Ok(scaled)
}

impl Usage {
    fn add(&mut self, item: &Value) -> Result<()> {
        self.nanocores += (quantity(text(&item["usage"], "cpu")?)? * 1e9).round();
        self.bytes += quantity(text(&item["usage"], "memory")?)?;
        Ok(())
    }
}

impl Client<'_> {
    pub fn top(&self, options: Options, out: &mut Stdout) -> Result<()> {
        if options.name.is_some() && options.selector.is_some() {
            return Err(Error::Input(
                "only one of NAME or selector can be provided".into(),
            ));
        }
        let (target, namespaced) = match options.resource {
            Resource::Pod => ("pods.metrics.k8s.io", true),
            Resource::Node if options.containers => {
                return Err(Error::Input("use --containers with top pod".into()));
            }
            Resource::Node => ("nodes.metrics.k8s.io", false),
        };
        let catalog = self.discover()?;
        let kind = catalog.lookup(target).ok_or(Error::MetricsUnavailable)?;
        let all = namespaced && self.ns.is_none();
        if kind.namespaced() != namespaced {
            return Err(Error::Response("unexpected metrics scope"));
        }
        let mut path = kind.path(self.ns, options.name.as_deref())?;
        if let Some(labels) = options.selector {
            parameter(&mut path, "labelSelector", &labels);
        }
        let metrics = self.fetch(path, View::Json, options.name.is_none())?;
        let items = if options.name.is_some() {
            std::slice::from_ref(&metrics)
        } else {
            array(&metrics, "items")?
        };
        let mut table = Table::new(&["NAME", "CPU(cores)", "MEMORY(bytes)"]);
        if options.containers {
            table.headers.splice(..1, ["POD".into(), "NAME".into()]);
        }
        if all {
            table.headers.insert(0, "NAMESPACE".into());
        }
        let mut rows = Vec::new();
        for item in items {
            let metadata = &item["metadata"];
            let name = text(metadata, "name")?;
            let namespace = if all {
                Some(text(metadata, "namespace")?)
            } else {
                None
            };
            let identity = |container| Identity {
                namespace,
                name,
                container,
            };
            let mut total = Usage::default();
            match options.resource {
                Resource::Node => total.add(item)?,
                Resource::Pod => {
                    for container in array(item, "containers")? {
                        if options.containers {
                            let mut usage = Usage::default();
                            usage.add(container)?;
                            rows.push((identity(Some(text(container, "name")?)), usage));
                        } else {
                            total.add(container)?;
                        }
                    }
                }
            }
            if !options.containers {
                rows.push((identity(None), total));
            }
        }
        rows.sort_by(|(left, a), (right, b)| match options.sort_by {
            Some(Sort::Cpu) => b.nanocores.total_cmp(&a.nanocores),
            Some(Sort::Memory) => b.bytes.total_cmp(&a.bytes),
            None => left.cmp(right),
        });
        for (id, usage) in rows {
            let mut row: Vec<_> = [id.namespace, Some(id.name), id.container]
                .into_iter()
                .flatten()
                .map(str::to_owned)
                .collect();
            row.push(format!("{}m", (usage.nanocores / 1e6).ceil()));
            row.push(format!("{}Mi", (usage.bytes / 1048576.).floor()));
            table.rows.push(row);
        }
        table.print(out, false)
    }
}
