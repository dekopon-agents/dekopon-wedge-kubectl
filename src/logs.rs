use dekopon_provider_sdk::Stdout;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Write;

use crate::{
    Error, Result,
    api::{ANY, Client, View, array, parameter, segment, text},
    notice,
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
    #[arg(long)]
    tail: Option<u64>,
    #[arg(long, conflicts_with = "since_time")]
    since: Option<String>,
    #[arg(long)]
    since_time: Option<String>,
    #[arg(long)]
    timestamps: bool,
    #[arg(short = 'f', long, hide = true)]
    pub follow: bool,
}

fn duration(mut input: &str) -> Result<u64> {
    let error = || Error::Input("use a positive duration such as --since=1h30m".into());
    let mut total = 0u64;
    while !input.is_empty() {
        let end = input
            .find(|c: char| !c.is_ascii_digit())
            .ok_or_else(error)?;
        let amount = input[..end]
            .parse::<u64>()
            .map_err(|e| Error::Input(format!("invalid --since: {e}")))?;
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

fn selector(obj: &Value) -> Result<String> {
    let selector = &obj["spec"]["selector"];
    let labels = selector.get("matchLabels").unwrap_or(selector);
    let mut terms = Vec::new();
    if let Some(labels) = labels.as_object() {
        for (key, value) in labels {
            if key != "matchExpressions" {
                terms.push(format!(
                    "{key}={}",
                    value.as_str().ok_or(Error::Response("selector label"))?
                ));
            }
        }
    }
    if let Some(expressions) = selector["matchExpressions"].as_array() {
        for expr in expressions {
            let key = text(expr, "key")?;
            terms.push(match text(expr, "operator")? {
                "Exists" => key.to_owned(),
                "DoesNotExist" => format!("!{key}"),
                op @ ("In" | "NotIn") => {
                    let values = array(expr, "values")?
                        .iter()
                        .map(|v| v.as_str().ok_or(Error::Response("selector value")))
                        .collect::<Result<Vec<_>>>()?;
                    format!("{key} {} ({})", op.to_ascii_lowercase(), values.join(","))
                }
                _ => return Err(Error::Response("selector operator")),
            });
        }
    }
    if terms.is_empty() {
        return Err(Error::Input(
            "no pod selector, use logs POD or -l LABELS".into(),
        ));
    }
    Ok(terms.join(","))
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
    pub fn logs(&self, options: LogOptions, out: &mut Stdout) -> Result<()> {
        if self.ns.is_none() {
            return Err(Error::Input("select -n NAMESPACE for logs".into()));
        }
        let since = options.since.as_deref().map(duration).transpose()?;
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
        let mut fetch = |name: &str, container: &str| -> Result<()> {
            let mut url = format!("{}/log", pods.path(self.ns, Some(name))?);
            parameter(&mut url, "container", container);
            if options.previous {
                parameter(&mut url, "previous", "true");
            }
            parameter(
                &mut url,
                "tailLines",
                &options.tail.unwrap_or(1000).to_string(),
            );
            if let Some(seconds) = since {
                parameter(&mut url, "sinceSeconds", &seconds.to_string());
            }
            if let Some(time) = &options.since_time {
                parameter(&mut url, "sinceTime", time);
            }
            if options.timestamps {
                parameter(&mut url, "timestamps", "true");
            }
            out.write_all(&self.get(&url, ANY)?)?;
            Ok(())
        };
        let objects;
        let selected = if let Some(name) = name
            && std::ptr::eq(kind, pods)
        {
            if let Some(container) = &options.container {
                return fetch(name, container);
            }
            objects = self.json(&pods.path(self.ns, Some(name))?)?;
            std::slice::from_ref(&objects)
        } else {
            let workload_selector;
            let labels = if let Some(name) = name {
                workload_selector = selector(&self.json(&kind.path(self.ns, Some(name))?)?)?;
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
        for pod in selected {
            let name = text(&pod["metadata"], "name")?;
            if let Some(container) = &options.container {
                fetch(name, container)?;
            } else {
                for container in containers(pod, &options)? {
                    fetch(name, container)?;
                }
            }
        }
        Ok(())
    }
}
