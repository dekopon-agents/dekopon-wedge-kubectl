use std::collections::BTreeSet;
use std::io::Write;

use dekopon_provider_sdk::Stdout;
use dekopon_provider_sdk::provider::{Clock, Header, Http, Request, endpoint::Base, method};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{Error, Grant, Result, notice, output::Table};

pub const JSON: &str = "application/json";
const TABLE: &str = "application/json;as=Table;v=v1;g=meta.k8s.io,application/json";
const DISCOVERY: &str = "application/json;v=v2;g=apidiscovery.k8s.io;as=APIGroupDiscoveryList";

#[derive(Clone, Copy)]
pub enum View {
    Table,
    Json,
}

pub fn raw_grant(raw: &str) -> Result<Grant> {
    let (path, query) = raw.split_once('?').unwrap_or((raw, ""));
    if !path.starts_with('/')
        || path.contains("//")
        || path.contains(['%', '\\'])
        || raw.contains('#')
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
        || path.split('/').any(|s| matches!(s, "." | ".."))
    {
        return Err(Error::Input(
            "use an absolute, unescaped API path without traversal".into(),
        ));
    }
    let parts: Vec<_> = path.trim_matches('/').split('/').collect();
    if parts.iter().any(|s| {
        matches!(
            *s,
            "watch" | "follow" | "exec" | "attach" | "portforward" | "proxy"
        )
    }) || form_urlencoded::parse(query.as_bytes()).any(|(k, v)| {
        matches!(k.as_ref(), "watch" | "follow") && !(v.eq_ignore_ascii_case("false") || v == "0")
    }) {
        return Err(Error::Unsupported(
            "get --raw streaming or connection path".into(),
        ));
    }
    Ok(
        if matches!(
            parts.as_slice(),
            ["api", _, "namespaces", _, "pods", _, "log", ..]
        ) {
            Grant::Logs
        } else {
            Grant::Get
        },
    )
}

pub fn segment(name: &str) -> Result<&str> {
    if name.is_empty()
        || matches!(name, "." | "..")
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-._:".contains(&c))
    {
        return Err(Error::Input(format!("invalid resource name {name:?}")));
    }
    Ok(name)
}

pub fn namespace(ns: &str) -> Result<&str> {
    if ns.is_empty()
        || ns.len() > 63
        || ns.starts_with('-')
        || ns.ends_with('-')
        || !ns
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
    {
        return Err(Error::Input(format!("invalid namespace {ns:?}")));
    }
    Ok(ns)
}

pub fn text<'a>(object: &'a Value, key: &'static str) -> Result<&'a str> {
    object[key].as_str().ok_or(Error::Response(key))
}

pub fn array<'a>(object: &'a Value, key: &'static str) -> Result<&'a [Value]> {
    object[key]
        .as_array()
        .map(Vec::as_slice)
        .ok_or(Error::Response(key))
}

pub fn array_mut<'a>(object: &'a mut Value, key: &'static str) -> Result<&'a mut Vec<Value>> {
    object
        .get_mut(key)
        .and_then(Value::as_array_mut)
        .ok_or(Error::Response(key))
}

fn continuation(value: &Value) -> Result<String> {
    match &value["metadata"]["continue"] {
        Value::Null => Ok(String::new()),
        Value::String(token) => Ok(token.clone()),
        _ => Err(Error::Response("metadata.continue")),
    }
}

pub fn parameter(path: &mut String, key: &str, value: &str) {
    path.push(if path.contains('?') { '&' } else { '?' });
    path.push_str(
        &form_urlencoded::Serializer::new(String::new())
            .append_pair(key, value)
            .finish(),
    );
}

#[derive(Deserialize)]
struct Discovery {
    items: Vec<Group>,
}
#[derive(Deserialize)]
struct Group {
    metadata: Metadata,
    versions: Vec<Version>,
}
#[derive(Deserialize)]
struct Metadata {
    #[serde(default)]
    name: String,
}
#[derive(Deserialize)]
struct Version {
    version: String,
    #[serde(default)]
    resources: Vec<Resource>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Resource {
    resource: String,
    #[serde(default)]
    singular_resource: String,
    #[serde(default)]
    short_names: Vec<String>,
    response_kind: Option<ResponseKind>,
    scope: Scope,
}
#[derive(Deserialize)]
struct ResponseKind {
    kind: String,
}
#[derive(Deserialize)]
enum Scope {
    Namespaced,
    Cluster,
}

pub struct Kind {
    pub group: String,
    version: String,
    resource: Resource,
    pub kind: String,
}

impl Kind {
    pub fn namespaced(&self) -> bool {
        match self.resource.scope {
            Scope::Namespaced => true,
            Scope::Cluster => false,
        }
    }

    pub fn path(&self, ns: Option<&str>, name: Option<&str>) -> Result<String> {
        let mut path = if self.group.is_empty() {
            format!("/api/{}", self.version)
        } else {
            format!("/apis/{}/{}", self.group, self.version)
        };
        if self.namespaced() {
            if let Some(ns) = ns {
                path.push_str(&format!("/namespaces/{ns}"));
            } else if name.is_some() {
                return Err(Error::Input(
                    "select -n NAMESPACE for a named object".into(),
                ));
            }
        }
        path.push_str(&format!("/{}", self.resource.resource));
        if let Some(name) = name {
            path.push_str(&format!("/{}", segment(name)?));
        }
        Ok(path)
    }
}

pub struct Catalog(Vec<Kind>);
impl Catalog {
    pub fn find(&self, target: &str) -> Result<&Kind> {
        let (word, group) = target
            .split_once('.')
            .map_or((target, None), |(w, g)| (w, Some(g)));
        self.0
            .iter()
            .find(|k| {
                let r = &k.resource;
                !word.is_empty()
                    && group.is_none_or(|g| g == k.group)
                    && [&k.kind, &r.resource, &r.singular_resource]
                        .into_iter()
                        .chain(&r.short_names)
                        .any(|s| s.eq_ignore_ascii_case(word))
            })
            .ok_or_else(|| {
                Error::Input(format!(
                    "unknown resource {target:?}, see kubectl api-resources"
                ))
            })
    }

    pub fn print(&self, out: &mut Stdout) -> Result<()> {
        let mut t = Table::new(&["NAME", "SHORTNAMES", "APIVERSION", "NAMESPACED", "KIND"]);
        for k in &self.0 {
            let version = if k.group.is_empty() {
                k.version.clone()
            } else {
                format!("{}/{}", k.group, k.version)
            };
            t.rows.push(vec![
                k.resource.resource.clone(),
                k.resource.short_names.join(","),
                version,
                k.namespaced().to_string(),
                k.kind.clone(),
            ]);
        }
        t.print(out, false)
    }
}

pub struct Client<'a> {
    pub base: &'a Base,
    pub http: Http,
    pub clock: Clock,
    pub ns: Option<&'a str>,
}

impl Client<'_> {
    fn send(&self, request: Request) -> Result<Vec<u8>> {
        let reply = self.http.send(request)?;
        if (200..300).contains(&reply.status) {
            return Ok(reply.body);
        }
        if let Ok(value) = serde_json::from_slice::<Value>(&reply.body)
            && value["kind"] == "Status"
        {
            return Err(Error::Server {
                reason: text(&value, "reason")?.into(),
                message: text(&value, "message")?.into(),
            });
        }
        Err(Error::Status(reply.status))
    }

    pub fn get(&self, path: &str, accept: &str) -> Result<Vec<u8>> {
        self.send(
            Request::new(method::GET, self.base.join(path)?)?
                .with_header(Header::text("accept", accept)?),
        )
    }

    pub fn json(&self, path: &str) -> Result<Value> {
        Ok(serde_json::from_slice(&self.get(path, JSON)?)?)
    }

    pub fn discover(&self) -> Result<Catalog> {
        let mut kinds = Vec::new();
        let mut seen = BTreeSet::new();
        for path in ["/api", "/apis"] {
            let discovery: Discovery = serde_json::from_slice(&self.get(path, DISCOVERY)?)?;
            for group in discovery.items {
                let name = group.metadata.name;
                if !name.is_empty() {
                    segment(&name)?;
                }
                for v in group.versions {
                    segment(&v.version)?;
                    for mut resource in v.resources {
                        let Some(response) = resource.response_kind.take() else {
                            continue;
                        };
                        if !seen.insert((name.clone(), segment(&resource.resource)?.to_owned())) {
                            continue;
                        }
                        kinds.push(Kind {
                            group: name.clone(),
                            version: v.version.clone(),
                            resource,
                            kind: response.kind,
                        });
                    }
                }
            }
        }
        Ok(Catalog(kinds))
    }

    pub fn fetch(&self, mut path: String, view: View, list: bool) -> Result<Value> {
        let accept = match view {
            View::Table => {
                parameter(&mut path, "includeObject", "None");
                TABLE
            }
            View::Json => JSON,
        };
        if list {
            parameter(&mut path, "limit", "500");
        }
        let mut result: Value = serde_json::from_slice(&self.get(&path, accept)?)?;
        if !list {
            return Ok(result);
        }
        let field = if result["kind"] == "Table" {
            "rows"
        } else {
            "items"
        };
        array(&result, field)?;
        let mut token = continuation(&result)?;
        for page in 1..=10 {
            if token.is_empty() {
                break;
            }
            if page == 10 {
                notice(
                    "List cut short after 10 pages. Narrow it with -n, -l or --field-selector.\n",
                );
                break;
            }
            let mut next = path.clone();
            parameter(&mut next, "continue", &token);
            let mut value: Value = serde_json::from_slice(&self.get(&next, accept)?)?;
            token = continuation(&value)?;
            array_mut(&mut result, field)?.append(array_mut(&mut value, field)?);
        }
        if let Some(meta) = result.get_mut("metadata").and_then(Value::as_object_mut) {
            meta.remove("continue");
            meta.remove("remainingItemCount");
        }
        Ok(result)
    }

    pub fn access(&self, verb: &str, target: &str, out: &mut Stdout) -> Result<()> {
        let catalog = self.discover()?;
        let kind = catalog.find(target)?;
        let mut attributes =
            json!({"verb":verb,"group":kind.group,"resource":kind.resource.resource});
        if kind.namespaced()
            && let Some(ns) = self.ns
        {
            attributes["namespace"] = ns.into();
        }
        let body = json!({"apiVersion":"authorization.k8s.io/v1","kind":"SelfSubjectAccessReview","spec":{"resourceAttributes":attributes}});
        let request = Request::new(
            method::POST,
            self.base
                .join("/apis/authorization.k8s.io/v1/selfsubjectaccessreviews")?,
        )?
        .with_header(Header::text("accept", JSON)?)
        .with_header(Header::text("content-type", JSON)?)
        .with_body(serde_json::to_vec(&body)?);
        let review: Value = serde_json::from_slice(&self.send(request)?)?;
        match review["status"]["allowed"].as_bool() {
            Some(true) => writeln!(out, "yes")?,
            Some(false) => {
                writeln!(out, "no")?;
                return Err(Error::Denied(
                    review["status"]["reason"]
                        .as_str()
                        .map_or_else(String::new, |s| format!(": {s}")),
                ));
            }
            None => return Err(Error::Response("status.allowed")),
        }
        Ok(())
    }

    pub fn describe(&self, target: &str, name: &str, out: &mut Stdout) -> Result<()> {
        let catalog = self.discover()?;
        let kind = catalog.find(target)?;
        let obj = self.json(&kind.path(self.ns, Some(name))?)?;
        text(&obj["metadata"], "name")?;
        let uid = text(&obj["metadata"], "uid")?;
        write!(out, "{}", serde_saphyr::to_string(&obj)?)?;
        writeln!(out, "Events:")?;
        self.event_list(
            &catalog,
            if kind.namespaced() { self.ns } else { None },
            &format!("involvedObject.uid={uid}"),
            &[],
            out,
        )
    }

    pub fn events(&self, target: Option<&str>, types: &[String], out: &mut Stdout) -> Result<()> {
        let catalog = self.discover()?;
        let mut fields = String::new();
        let mut ns = self.ns;
        if let Some(target) = target {
            let (ty, name) = target
                .split_once('/')
                .ok_or_else(|| Error::Input("use --for TYPE/NAME".into()))?;
            let k = catalog.find(ty)?;
            if !k.namespaced() {
                ns = None;
            }
            fields = format!(
                "involvedObject.kind={},involvedObject.name={}",
                k.kind,
                segment(name)?
            );
        }
        self.event_list(&catalog, ns, &fields, types, out)
    }

    fn event_list(
        &self,
        catalog: &Catalog,
        ns: Option<&str>,
        fields: &str,
        types: &[String],
        out: &mut Stdout,
    ) -> Result<()> {
        let mut path = catalog.find("events")?.path(ns, None)?;
        if !fields.is_empty() {
            parameter(&mut path, "fieldSelector", fields);
        }
        let events = self.fetch(path, View::Json, true)?;
        let mut t = Table::new(&["LAST SEEN", "TYPE", "REASON", "OBJECT", "MESSAGE"]);
        if ns.is_none() {
            t.headers.insert(0, "NAMESPACE".into());
        }
        for e in array(&events, "items")? {
            let ty = text(e, "type")?;
            if !types.is_empty() && !types.iter().any(|s| s.eq_ignore_ascii_case(ty)) {
                continue;
            }
            let obj = &e["involvedObject"];
            let when = e["lastTimestamp"]
                .as_str()
                .or(e["eventTime"].as_str())
                .unwrap_or("<unknown>");
            let mut row = vec![
                when.into(),
                ty.into(),
                text(e, "reason")?.into(),
                format!("{}/{}", text(obj, "kind")?, text(obj, "name")?),
                text(e, "message")?.into(),
            ];
            if ns.is_none() {
                row.insert(0, text(&e["metadata"], "namespace")?.into());
            }
            t.rows.push(row);
        }
        t.print(out, false)
    }
}
