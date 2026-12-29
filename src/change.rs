use std::io::{Read, Write};

use dekopon_provider_sdk::{
    Stdout,
    provider::{
        self, Header, HttpError, HttpErrorCode, Request, Storage, Workspace, method, workspace,
    },
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    Error, Result,
    api::{
        Client, JSON, Kind, View, array, count, namespace, omit_last_applied, parameter,
        summarize_secret, text,
    },
};

fn yaml_options() -> serde_saphyr::Options {
    serde_saphyr::options! {
        legacy_octal_numbers: true,
        with_snippet: false,
    }
}

#[derive(Clone, Copy, clap::ValueEnum, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum DryRun {
    Server,
}

#[derive(Clone, clap::ValueEnum, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum PatchType {
    Merge,
    Json,
    Strategic,
}

#[derive(clap::Args, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Patch {
    #[arg(value_name = "TYPE")]
    resource: String,
    name: String,
    #[arg(long = "type", value_enum)]
    format: PatchType,
    #[arg(short = 'p', long)]
    patch: String,
}

#[derive(clap::Args, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Scale {
    #[arg(value_name = "TYPE/NAME")]
    target: String,
    #[arg(long, value_parser=clap::value_parser!(i32).range(0..))]
    replicas: i32,
    #[arg(long, value_parser=clap::value_parser!(i32).range(0..))]
    current_replicas: Option<i32>,
}

#[derive(Clone, clap::ValueEnum, Deserialize, Serialize, JsonSchema)]
enum Cascade {
    Background,
    Foreground,
    Orphan,
}

#[derive(clap::Args, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Delete {
    #[arg(value_name = "TYPE [NAME...]", required_unless_present = "filename")]
    targets: Vec<String>,
    #[arg(short='f', long, value_name="FILE|-", conflicts_with_all=["targets","selector"])]
    filename: Option<String>,
    #[arg(short = 'l', long)]
    selector: Option<String>,
    #[arg(long)]
    grace_period: Option<u64>,
    #[arg(long, value_enum, default_value = "background")]
    cascade: Cascade,
    #[arg(long)]
    dry_run: Option<DryRun>,
}

pub struct Documents<'a> {
    pub files: Option<Storage<Workspace>>,
    pub explicit: Option<&'a str>,
}

impl From<workspace::StorageError> for Error {
    fn from(error: workspace::StorageError) -> Self {
        Self::Workspace {
            path: error.path,
            cause: error.failure,
        }
    }
}

impl Documents<'_> {
    fn read(&self, filename: &str) -> Result<String> {
        const LIMIT: usize = 1024 * 1024;
        let mut bytes = Vec::new();
        if filename == "-" {
            provider::stdin()
                .ok_or_else(|| Error::Input("pipe documents to -f - or use -f FILE".into()))?
                .take((LIMIT + 1) as u64)
                .read_to_end(&mut bytes)
                .map_err(Error::Stdin)?;
        } else {
            let file = self
                .files
                .as_ref()
                .ok_or_else(|| Error::Input("workspace unavailable, use -f -".into()))?
                .open(filename)?;
            while bytes.len() <= LIMIT {
                let part = file.read_at(bytes.len() as u64, 65536)?;
                if part.is_empty() {
                    break;
                }
                bytes.extend(part);
            }
        }
        if bytes.len() > LIMIT {
            return Err(Error::Input(
                "split input into files of at most 1 MiB".into(),
            ));
        }
        String::from_utf8(bytes)
            .map_err(|error| Error::Input(format!("use UTF-8 documents: {error}")))
    }

    fn load(&self, client: &Client<'_>, filename: &str) -> Result<Vec<Document>> {
        let fallback = client
            .ns
            .ok_or_else(|| Error::Input("select -n NAMESPACE for documents".into()))?;
        let input = self.read(filename)?;
        let catalog = client.document_catalog()?;
        let mut documents = Vec::new();
        for doc in serde_saphyr::iter_from_str_with_options::<Value>(&input, yaml_options()) {
            let mut body = doc.map_err(Box::new)?;
            let field =
                |key| Error::Input(format!("document {} requires {key}", documents.len() + 1));
            let version = body["apiVersion"]
                .as_str()
                .ok_or_else(|| field("apiVersion"))?;
            let kind =
                catalog.document(version, body["kind"].as_str().ok_or_else(|| field("kind"))?)?;
            let meta = &body["metadata"];
            let name = meta["name"]
                .as_str()
                .ok_or_else(|| field("metadata.name"))?;
            let ns = match meta.get("namespace") {
                Some(value) => namespace(
                    value
                        .as_str()
                        .ok_or_else(|| field("a string metadata.namespace"))?,
                )?,
                None => fallback,
            };
            if let Some(explicit) = self.explicit
                && explicit != ns
            {
                return Err(Error::Input(format!(
                    "{name} has namespace {ns}, conflicting with -n {explicit}"
                )));
            }
            let path = write_path(kind, Some(ns), Some(name))?;
            body["metadata"]["namespace"] = ns.to_owned().into();
            documents.push(Document {
                path,
                body,
                secret: kind.is_secret(),
            });
        }
        if documents.is_empty() {
            return Err(Error::Input(
                "provide at least one Kubernetes document".into(),
            ));
        }
        Ok(documents)
    }
}

struct Document {
    path: String,
    body: Value,
    secret: bool,
}

pub enum Apply {
    Write {
        dry_run: Option<DryRun>,
        force_conflicts: bool,
    },
    Diff,
}

pub enum Mutation {
    Apply {
        dry_run: Option<DryRun>,
        force_conflicts: bool,
    },
    Merge,
    Json,
    Strategic,
    Delete(Option<DryRun>),
}

pub fn write_path(kind: &Kind, ns: Option<&str>, name: Option<&str>) -> Result<String> {
    if !kind.namespaced() || ns.is_none() {
        return Err(Error::Input(
            "choose a namespaced resource and one namespace with -n".into(),
        ));
    }
    kind.path(ns, name)
}

impl Client<'_> {
    pub fn mutate(&self, path: &str, operation: Mutation, body: &Value) -> Result<Vec<u8>> {
        let (verb, media, dry_run) = match operation {
            Mutation::Apply { dry_run, .. } => {
                (method::PATCH, "application/apply-patch+yaml", dry_run)
            }
            Mutation::Merge => (method::PATCH, "application/merge-patch+json", None),
            Mutation::Json => (method::PATCH, "application/json-patch+json", None),
            Mutation::Strategic => (
                method::PATCH,
                "application/strategic-merge-patch+json",
                None,
            ),
            Mutation::Delete(dry_run) => (method::DELETE, JSON, dry_run),
        };
        let mut url = path.to_owned();
        if dry_run.is_some() {
            parameter(&mut url, "dryRun", "All");
        }
        if let Mutation::Apply {
            force_conflicts, ..
        } = operation
        {
            parameter(&mut url, "fieldManager", "dekopon");
            if force_conflicts {
                parameter(&mut url, "force", "true");
            }
        }
        let request = Request::new(verb, self.base.join(&url)?)?
            .with_header(Header::text("accept", JSON)?)
            .with_header(Header::text("content-type", media)?)
            .with_body(serde_json::to_vec(body)?);
        match self.send(request) {
            Err(
                cause @ (Error::Transport(HttpError {
                    code:
                        HttpErrorCode::Timeout
                        | HttpErrorCode::Protocol
                        | HttpErrorCode::Internal
                        | HttpErrorCode::ResponseTooLarge,
                    ..
                })
                | Error::Status(408 | 500..=599)
                | Error::Server {
                    status: 408 | 500..=599,
                    ..
                }),
            ) => match dry_run {
                Some(DryRun::Server) => Err(Error::Preview(path.to_owned(), Box::new(cause))),
                None => Err(Error::Unknown {
                    path: path.to_owned(),
                    cause: Box::new(cause),
                }),
            },
            Err(e @ (Error::Server { .. } | Error::Status(_))) => {
                Err(Error::Refused(path.to_owned(), Box::new(e)))
            }
            result => result,
        }
    }

    pub fn apply(
        &self,
        input: Documents<'_>,
        file: &str,
        mode: Apply,
        out: &mut Stdout,
    ) -> Result<()> {
        let docs = input.load(self, file)?;
        let mut different = false;
        for (i, doc) in docs.iter().enumerate() {
            match self.apply_one(doc, &mode, out) {
                Ok(changed) => different |= changed,
                Err(error) => {
                    for pending in &docs[i + 1..] {
                        writeln!(out, "{} untried", pending.path)?;
                    }
                    return Err(error);
                }
            }
        }
        if different {
            return Err(Error::Different);
        }
        Ok(())
    }

    fn apply_one(&self, doc: &Document, mode: &Apply, out: &mut Stdout) -> Result<bool> {
        match mode {
            Apply::Write {
                dry_run,
                force_conflicts,
            } => {
                self.mutate(
                    &doc.path,
                    Mutation::Apply {
                        dry_run: *dry_run,
                        force_conflicts: *force_conflicts,
                    },
                    &doc.body,
                )?;
                writeln!(
                    out,
                    "{} {}",
                    doc.path,
                    if dry_run.is_some() {
                        "applied (server dry run)"
                    } else {
                        "applied"
                    }
                )?;
                Ok(false)
            }
            Apply::Diff => {
                let live = match self.json(&doc.path) {
                    Ok(obj) => Some(obj),
                    Err(Error::Server { status: 404, .. } | Error::Status(404)) => None,
                    Err(error) => return Err(error),
                };
                let result = self.mutate(
                    &doc.path,
                    Mutation::Apply {
                        dry_run: Some(DryRun::Server),
                        force_conflicts: false,
                    },
                    &doc.body,
                )?;
                let proposed = serde_json::from_slice(&result)?;
                diff(out, doc, live, proposed)
            }
        }
    }

    pub fn patch(&self, options: Patch, out: &mut Stdout) -> Result<()> {
        let body: Value = serde_saphyr::from_str_with_options(&options.patch, yaml_options())
            .map_err(Box::new)?;
        let op = match options.format {
            PatchType::Json if body.is_array() => Mutation::Json,
            PatchType::Merge if body.is_object() => Mutation::Merge,
            PatchType::Strategic if body.is_object() => Mutation::Strategic,
            PatchType::Json => {
                return Err(Error::Input("provide a JSON Patch operations array".into()));
            }
            PatchType::Merge | PatchType::Strategic => {
                return Err(Error::Input("provide a patch object".into()));
            }
        };
        let catalog = self.discover()?;
        let path = write_path(
            catalog.find(&options.resource)?,
            self.ns,
            Some(&options.name),
        )?;
        if let Some(meta) = body.get("metadata")
            && (meta.get("name").is_some_and(|name| name != &options.name)
                || meta
                    .get("namespace")
                    .is_some_and(|ns| ns.as_str() != self.ns))
        {
            return Err(Error::Input(
                "match patch metadata.name and metadata.namespace to the target".into(),
            ));
        }
        self.mutate(&path, op, &body)?;
        writeln!(out, "{path} patched")?;
        Ok(())
    }

    pub fn scale(&self, options: Scale, out: &mut Stdout) -> Result<()> {
        let (resource, name) = options
            .target
            .split_once('/')
            .ok_or_else(|| Error::Input("use scale TYPE/NAME --replicas=N".into()))?;
        if options.replicas < 0 || options.current_replicas.is_some_and(|n| n < 0) {
            return Err(Error::Input("use nonnegative replicas".into()));
        }
        let catalog = self.discover()?;
        let path = format!(
            "{}/scale",
            write_path(catalog.find(resource)?, self.ns, Some(name))?
        );
        let scale = self.json(&path)?;
        if let Some(expected) = options.current_replicas {
            let spec = scale
                .get("spec")
                .filter(|spec| spec.is_object())
                .ok_or(Error::Response("spec"))?;
            let current = count(spec, "replicas")?;
            if current != expected as u64 {
                return Err(Error::Input(format!(
                    "expected {expected} replicas, found {current}, inspect with kubectl get --raw {path}"
                )));
            }
        }
        let version = resource_version(&scale)?;
        self.mutate(
            &path,
            Mutation::Merge,
            &json!({"metadata":{"resourceVersion":version},"spec":{"replicas":options.replicas}}),
        )?;
        writeln!(out, "{} scaled to {}", options.target, options.replicas)?;
        Ok(())
    }

    pub fn delete(&self, input: Documents<'_>, options: Delete, out: &mut Stdout) -> Result<()> {
        let targets = match (
            &options.filename,
            options.targets.as_slice(),
            &options.selector,
        ) {
            (Some(file), [], None) => input
                .load(self, file)?
                .into_iter()
                .map(|d| (d.path, None))
                .collect::<Vec<_>>(),
            (None, [resource, names @ ..], None) if !names.is_empty() => {
                let catalog = self.discover()?;
                let kind = catalog.find(resource)?;
                names
                    .iter()
                    .map(|n| Ok((write_path(kind, self.ns, Some(n))?, None)))
                    .collect::<Result<_>>()?
            }
            (None, [resource], Some(labels)) if !labels.trim().is_empty() => {
                let catalog = self.discover()?;
                let kind = catalog.find(resource)?;
                let mut path = write_path(kind, self.ns, None)?;
                parameter(&mut path, "labelSelector", labels);
                let list = self.fetch(path, View::Complete, true)?;
                array(&list, "items")?
                    .iter()
                    .map(|item| {
                        let meta = &item["metadata"];
                        if meta
                            .get("namespace")
                            .is_some_and(|ns| ns.as_str() != self.ns)
                        {
                            return Err(Error::Response("selector returned another namespace"));
                        }
                        let uid = text(meta, "uid")?;
                        if uid.is_empty() {
                            return Err(Error::Response("empty metadata.uid"));
                        }
                        Ok((
                            write_path(kind, self.ns, Some(text(meta, "name")?))?,
                            Some(uid.to_owned()),
                        ))
                    })
                    .collect::<Result<_>>()?
            }
            _ => {
                return Err(Error::Input(
                    "use delete TYPE NAME..., delete TYPE -l LABELS or delete -f FILE".into(),
                ));
            }
        };
        let mut body =
            json!({"apiVersion":"v1","kind":"DeleteOptions","propagationPolicy":options.cascade});
        if let Some(seconds) = options.grace_period {
            body["gracePeriodSeconds"] = seconds.into();
        }
        if options.dry_run.is_some() {
            body["dryRun"] = json!(["All"]);
        }
        for (i, (path, uid)) in targets.iter().enumerate() {
            if let Some(uid) = uid {
                body["preconditions"] = json!({"uid":uid});
            }
            if let Err(error) = self.mutate(path, Mutation::Delete(options.dry_run), &body) {
                for (pending, _) in &targets[i + 1..] {
                    writeln!(out, "{pending} untried")?;
                }
                return Err(error);
            }
            writeln!(
                out,
                "{path} {}",
                if options.dry_run.is_some() {
                    "deleted (server dry run)"
                } else {
                    "deletion requested"
                }
            )?;
        }
        Ok(())
    }
}

pub fn resource_version(object: &Value) -> Result<&str> {
    let version = text(&object["metadata"], "resourceVersion")?;
    if version.is_empty() {
        return Err(Error::Response("empty metadata.resourceVersion"));
    }
    Ok(version)
}

fn diff(
    out: &mut Stdout,
    doc: &Document,
    mut live: Option<Value>,
    mut proposed: Value,
) -> Result<bool> {
    for object in live.iter_mut().chain([&mut proposed]) {
        let meta = object
            .get_mut("metadata")
            .and_then(Value::as_object_mut)
            .ok_or(Error::Response("metadata"))?;
        meta.remove("managedFields");
    }
    if live.as_ref() == Some(&proposed) {
        return Ok(false);
    }
    for object in live.iter_mut().chain([&mut proposed]) {
        omit_last_applied(object);
        if doc.secret {
            summarize_secret(object)?;
        }
    }
    let path = &doc.path;
    writeln!(out, "--- live {path}\n+++ preview {path}")?;
    if live.as_ref() == Some(&proposed) {
        writeln!(out, "Only hidden fields differ")?;
    }
    if let Some(object) = live {
        writeln!(out, "-{object}")?;
    }
    writeln!(out, "+{proposed}")?;
    Ok(true)
}
