use std::io::Write;

use dekopon_provider_sdk::Stdout;
use serde_json::Value;

use crate::{
    Error, Result,
    api::{Client, Kind, text},
};

impl Client<'_> {
    pub fn explain(
        &self,
        target: &str,
        version: Option<&str>,
        recursive: bool,
        out: &mut Stdout,
    ) -> Result<()> {
        let catalog = self.discover_version(version)?;
        let (kind, path) = target
            .match_indices('.')
            .map(|(i, _)| i)
            .chain([target.len()])
            .rev()
            .find_map(|i| catalog.lookup(&target[..i]).map(|k| (k, &target[i..])))
            .ok_or_else(|| {
                Error::Input(format!(
                    "unknown resource {target:?} for API version {}, see kubectl api-resources",
                    version.unwrap_or("preferred")
                ))
            })?;
        let key = kind.api_path();
        let index = self.json("/openapi/v3")?;
        let url = text(&index["paths"][&key], "serverRelativeURL")?;
        let (path_part, query) = url.split_once('?').unwrap_or((url, ""));
        if path_part != format!("/openapi/v3/{key}")
            || (!query.is_empty()
                && !query
                    .strip_prefix("hash=")
                    .is_some_and(|s| s.bytes().all(|b| b.is_ascii_alphanumeric())))
        {
            return Err(Error::Response("unexpected OpenAPI document URL"));
        }
        let doc = self.json(url)?;
        let schemas = doc["components"]["schemas"]
            .as_object()
            .ok_or(Error::Response("OpenAPI schemas"))?;
        let root = schemas
            .values()
            .find(|schema| describes(schema, kind))
            .ok_or(Error::Response("no OpenAPI schema for the requested kind"))?;
        let mut field = Field::resolve(&doc, root)?;
        for name in path.split('.').skip(1) {
            let properties = &field.schema["properties"];
            let child = properties.get(name).ok_or_else(|| {
                let names = properties.as_object().map_or_else(
                    || "none".into(),
                    |fields| fields.keys().cloned().collect::<Vec<_>>().join(", "),
                );
                Error::Input(format!("unknown field {name:?}, available fields: {names}"))
            })?;
            field = Field::resolve(&doc, child)?;
        }
        writeln!(
            out,
            "KIND: {}\nVERSION: {}\nFIELD: {target} <{}>\nDESCRIPTION: {}",
            kind.kind,
            kind.api_version(),
            field.ty,
            field.description
        )?;
        if field.schema["properties"].is_object() {
            writeln!(out, "FIELDS:")?;
            field.fields(&doc, out, recursive, &mut Vec::new(), &mut 4096)?;
        }
        Ok(())
    }
}

fn describes(schema: &Value, kind: &Kind) -> bool {
    schema["x-kubernetes-group-version-kind"]
        .as_array()
        .is_some_and(|entries| {
            entries.iter().any(|e| {
                e["group"] == kind.group && e["version"] == kind.version && e["kind"] == kind.kind
            })
        })
}

struct Field<'a> {
    schema: &'a Value,
    ty: String,
    description: &'a str,
}

impl<'a> Field<'a> {
    fn resolve(doc: &'a Value, mut schema: &'a Value) -> Result<Self> {
        let mut description = None;
        let mut ty = String::new();
        for _ in 0..32 {
            description = description.or_else(|| schema["description"].as_str());
            if let Some(reference) = schema.get("$ref") {
                schema = reference
                    .as_str()
                    .and_then(|r| r.strip_prefix('#'))
                    .and_then(|p| doc.pointer(p))
                    .ok_or(Error::Response("invalid OpenAPI reference"))?;
            } else if let Some(inner) = schema["allOf"].get(0)
                && inner.get("$ref").is_some()
            {
                schema = inner;
            } else if let Some(items) = schema.get("items") {
                ty.push_str("[]");
                schema = items;
            } else if schema["additionalProperties"].is_object() {
                ty.push_str("map[string]");
                schema = &schema["additionalProperties"];
            } else {
                ty.push_str(schema["type"].as_str().unwrap_or(
                    if schema["x-kubernetes-int-or-string"] == true {
                        "integer or string"
                    } else {
                        "Object"
                    },
                ));
                return Ok(Self {
                    schema,
                    ty,
                    description: description.unwrap_or("<empty>"),
                });
            }
        }
        Err(Error::Response(
            "cyclic or too deeply nested OpenAPI reference",
        ))
    }

    fn fields(
        &self,
        doc: &'a Value,
        out: &mut Stdout,
        recursive: bool,
        parents: &mut Vec<&'a Value>,
        remaining: &mut usize,
    ) -> Result<()> {
        let Some(properties) = self.schema["properties"].as_object() else {
            return Ok(());
        };
        if parents.iter().any(|p| std::ptr::eq(*p, self.schema)) {
            return Ok(());
        }
        parents.push(self.schema);
        for (name, value) in properties {
            if *remaining == 0 || parents.len() > 32 {
                return Err(Error::Input(
                    "too many fields, use kubectl explain TYPE.FIELD to narrow the result".into(),
                ));
            }
            *remaining -= 1;
            let child = Self::resolve(doc, value)?;
            write!(out, "{}{name} <{}>", "  ".repeat(parents.len()), child.ty)?;
            if recursive {
                writeln!(out)?;
                child.fields(doc, out, recursive, parents, remaining)?;
            } else {
                writeln!(out, "  {}", child.description)?;
            }
        }
        parents.pop();
        Ok(())
    }
}
