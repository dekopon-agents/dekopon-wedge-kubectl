use std::collections::BTreeSet;
use std::io::Write;

use dekopon_provider_sdk::Stdout;
use dekopon_provider_sdk::provider::{Clock, Header, Http, Request, endpoint::Base, method};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{Error, Grant, Result, notice, output::Table};

pub const ANY: &str = "*/*";
pub const JSON: &str = "application/json";
const TABLE: &str = "application/json;as=Table;v=v1;g=meta.k8s.io,application/json";
const DISCOVERY: &str = "application/json;v=v2;g=apidiscovery.k8s.io;as=APIGroupDiscoveryList";

#[derive(Clone, Copy)]
pub enum View<'a> {
    Table,
    TableObjects(Option<&'a str>),
    Json,
    Complete,
}

enum Versions<'a> {
    Preferred,
    Exact(&'a str),
    All,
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
    let resource = match parts.as_slice() {
        ["api", _, tail @ ..] | ["apis", _, _, tail @ ..] => tail,
        other => other,
    };
    let resource = match resource {
        ["namespaces", _, tail @ ..] => tail,
        other => other,
    };
    let connection = matches!(
        resource,
        ["watch" | "proxy", ..]
            | [
                _,
                _,
                "watch" | "follow" | "exec" | "attach" | "portforward" | "proxy",
                ..
            ]
    );
    if connection
        || form_urlencoded::parse(query.as_bytes()).any(|(k, v)| {
            matches!(k.as_ref(), "watch" | "follow")
                && !(v.eq_ignore_ascii_case("false") || v == "0")
        })
    {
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

pub fn count(value: &Value, field: &'static str) -> Result<u64> {
    match value.get(field) {
        Some(n) => n.as_u64().ok_or(Error::Response(field)),
        None => Ok(0),
    }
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

fn continuation(value: &Value, view: View<'_>) -> Result<String> {
    let meta = &value["metadata"];
    let token = match &meta["continue"] {
        Value::Null => String::new(),
        Value::String(token) => token.clone(),
        _ => return Err(Error::Response("metadata.continue")),
    };
    if matches!(view, View::Complete)
        && token.is_empty()
        && meta
            .get("remainingItemCount")
            .is_some_and(|count| count != 0)
    {
        return Err(Error::Response(
            "incomplete list without a continuation token",
        ));
    }
    Ok(token)
}

pub fn parameter(path: &mut String, key: &str, value: &str) {
    path.push(if path.contains('?') { '&' } else { '?' });
    path.push_str(
        &form_urlencoded::Serializer::new(String::new())
            .append_pair(key, value)
            .finish(),
    );
}

pub fn selector(obj: &Value) -> Result<Option<String>> {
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
    Ok((!terms.is_empty()).then(|| terms.join(",")))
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
    pub version: String,
    resource: Resource,
    pub kind: String,
}

impl Kind {
    pub fn is_secret(&self) -> bool {
        self.group.is_empty() && self.resource.resource == "secrets"
    }

    pub fn qualified_name(&self) -> String {
        let kind = self.kind.to_lowercase();
        if self.group.is_empty() {
            kind
        } else {
            format!("{kind}.{}", self.group)
        }
    }

    pub fn api_version(&self) -> String {
        if self.group.is_empty() {
            self.version.clone()
        } else {
            format!("{}/{}", self.group, self.version)
        }
    }

    pub fn namespaced(&self) -> bool {
        match self.resource.scope {
            Scope::Namespaced => true,
            Scope::Cluster => false,
        }
    }

    pub fn api_path(&self) -> String {
        if self.group.is_empty() {
            format!("api/{}", self.version)
        } else {
            format!("apis/{}/{}", self.group, self.version)
        }
    }

    pub fn path(&self, ns: Option<&str>, name: Option<&str>) -> Result<String> {
        let mut path = format!("/{}", self.api_path());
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
    pub fn lookup(&self, target: &str) -> Option<&Kind> {
        let (word, group) = target
            .split_once('.')
            .map_or((target, None), |(w, g)| (w, Some(g)));
        self.0.iter().find(|k| {
            let r = &k.resource;
            !word.is_empty()
                && group.is_none_or(|g| g == k.group)
                && [&k.kind, &r.resource, &r.singular_resource]
                    .into_iter()
                    .chain(&r.short_names)
                    .any(|s| s.eq_ignore_ascii_case(word))
        })
    }

    pub fn find(&self, target: &str) -> Result<&Kind> {
        self.lookup(target).ok_or_else(|| {
            Error::Input(format!(
                "unknown resource {target:?}, see kubectl api-resources"
            ))
        })
    }

    pub fn document(&self, version: &str, kind: &str) -> Result<&Kind> {
        self.0
            .iter()
            .find(|k| k.kind == kind && k.api_version() == version)
            .ok_or_else(|| {
                Error::Input(format!(
                    "unknown {version} {kind}, see kubectl api-resources"
                ))
            })
    }

    pub fn print(&self, out: &mut Stdout) -> Result<()> {
        let mut t = Table::new(&["NAME", "SHORTNAMES", "APIVERSION", "NAMESPACED", "KIND"]);
        for k in &self.0 {
            t.rows.push(vec![
                k.resource.resource.clone(),
                k.resource.short_names.join(","),
                k.api_version(),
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

pub fn omit_last_applied(obj: &mut Value) {
    if let Some(annotations) = obj
        .pointer_mut("/metadata/annotations")
        .and_then(Value::as_object_mut)
    {
        annotations.remove("kubectl.kubernetes.io/last-applied-configuration");
    }
}

pub fn summarize_secret(obj: &mut Value) -> Result<()> {
    let fields = obj.as_object_mut().ok_or(Error::Response("Secret"))?;
    fields.remove("stringData");
    if let Some(data) = fields.get_mut("data").filter(|v| !v.is_null()) {
        for encoded in data
            .as_object_mut()
            .ok_or(Error::Response("Secret.data"))?
            .values_mut()
        {
            let value = encoded
                .as_str()
                .ok_or(Error::Response("Secret.data value"))?;
            // Count bytes from unpadded base64 without decoding the secret.
            let bytes = value.trim_end_matches('=').len() * 3 / 4;
            *encoded = format!("{bytes} bytes").into();
        }
    }
    Ok(())
}

impl Client<'_> {
    pub fn send(&self, request: Request) -> Result<Vec<u8>> {
        let reply = self.http.send(request)?;
        if (200..300).contains(&reply.status) {
            return Ok(reply.body);
        }
        if let Ok(value) = serde_json::from_slice::<Value>(&reply.body)
            && value["kind"] == "Status"
        {
            return Err(Error::Server {
                status: reply.status,
                reason: value["reason"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                message: value["message"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map_or_else(|| format!("HTTP {}", reply.status), str::to_owned),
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
        self.discover_version(None)
    }

    pub fn discover_version(&self, version: Option<&str>) -> Result<Catalog> {
        self.catalog(version.map_or(Versions::Preferred, Versions::Exact))
    }

    pub fn document_catalog(&self) -> Result<Catalog> {
        self.catalog(Versions::All)
    }

    fn catalog(&self, versions: Versions<'_>) -> Result<Catalog> {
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
                    if let Versions::Exact(api) = versions {
                        let (group, wanted) = api.split_once('/').unwrap_or(("", api));
                        if group != name || wanted != v.version {
                            continue;
                        }
                    }
                    segment(&v.version)?;
                    for mut resource in v.resources {
                        let Some(response) = resource.response_kind.take() else {
                            continue;
                        };
                        segment(&resource.resource)?;
                        if !matches!(versions, Versions::All)
                            && !seen.insert((name.clone(), resource.resource.clone()))
                        {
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

    pub fn fetch(&self, mut path: String, view: View<'_>, list: bool) -> Result<Value> {
        let accept = match view {
            View::Table => {
                parameter(&mut path, "includeObject", "None");
                TABLE
            }
            View::Json | View::Complete | View::TableObjects(_) => JSON,
        };
        if list {
            parameter(&mut path, "limit", "500");
        }
        let continuation_path = path.len();
        if let View::TableObjects(Some(version)) = view {
            parameter(&mut path, "resourceVersion", version);
            parameter(&mut path, "resourceVersionMatch", "Exact");
        }
        let mut result: Value = serde_json::from_slice(&self.get(&path, accept)?)?;
        path.truncate(continuation_path);
        if !list {
            return Ok(result);
        }
        let field = if result["kind"] == "Table" {
            if result.get("rows") == Some(&Value::Null) {
                result["rows"] = json!([]);
            }
            "rows"
        } else {
            "items"
        };
        array(&result, field)?;
        let mut token = continuation(&result, view)?;
        for page in 1..=10 {
            if token.is_empty() {
                break;
            }
            if page == 10 {
                match view {
                    View::Table | View::Json => notice(
                        "List cut short after 10 pages. Narrow it with -n, -l or --field-selector.\n",
                    ),
                    View::TableObjects(_) => (),
                    View::Complete => {
                        return Err(Error::Response(
                            "incomplete list after 10 pages, narrow the selector",
                        ));
                    }
                }
                break;
            }
            let mut next = path.clone();
            parameter(&mut next, "continue", &token);
            let mut value: Value = serde_json::from_slice(&self.get(&next, accept)?)?;
            token = continuation(&value, view)?;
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
        let mut obj = self.json(&kind.path(self.ns, Some(name))?)?;
        if let Some(meta) = obj.get_mut("metadata").and_then(Value::as_object_mut) {
            meta.remove("managedFields");
        }
        omit_last_applied(&mut obj);
        if kind.is_secret() {
            summarize_secret(&mut obj)?;
        }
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
            let ty = e["type"].as_str().unwrap_or("");
            if !types.is_empty() && !types.iter().any(|s| s.eq_ignore_ascii_case(ty)) {
                continue;
            }
            let obj = &e["involvedObject"];
            let object = [obj["kind"].as_str(), obj["name"].as_str()]
                .into_iter()
                .flatten()
                .filter(|v| !v.is_empty())
                .collect::<Vec<_>>()
                .join("/");
            let when = [
                &e["series"]["lastObservedTime"],
                &e["lastTimestamp"],
                &e["eventTime"],
            ]
            .into_iter()
            .filter_map(Value::as_str)
            .find(|s| !s.is_empty())
            .unwrap_or("<unknown>");
            let mut row = vec![
                when.into(),
                ty.into(),
                e["reason"].as_str().unwrap_or("").into(),
                object,
                e["message"].as_str().unwrap_or("").into(),
            ];
            if ns.is_none() {
                row.insert(0, e["metadata"]["namespace"].as_str().unwrap_or("").into());
            }
            t.rows.push(row);
        }
        t.print(out, false)
    }
}
