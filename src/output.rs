use dekopon_provider_sdk::Stdout;
use serde_json::{Value, json};
use serde_json_path::JsonPath;
use std::io::Write;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{
    Error, GetOptions, Result,
    api::{Client, Kind, View, array, array_mut, parameter, text},
};

pub struct Table {
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

impl Table {
    pub fn new(headers: &[&str]) -> Self {
        Self {
            headers: headers.iter().map(|s| s.to_string()).collect(),
            rows: Vec::new(),
        }
    }

    pub fn print(self, out: &mut Stdout, no_headers: bool) -> Result<()> {
        let lines = std::iter::once(&self.headers)
            .skip(usize::from(no_headers))
            .chain(&self.rows);
        let mut widths = Vec::new();
        for row in lines.clone() {
            for (i, cell) in row.iter().enumerate() {
                if i == widths.len() {
                    widths.push(0);
                }
                widths[i] = widths[i].max(cell.chars().count() + 3);
            }
        }
        let mut writer = std::io::BufWriter::new(out);
        for row in lines {
            for (i, cell) in row.iter().enumerate() {
                if i + 1 == row.len() {
                    writeln!(writer, "{cell}")?;
                } else {
                    write!(writer, "{cell:<width$}", width = widths[i])?;
                }
            }
        }
        writer.flush()?;
        Ok(())
    }
}

fn display(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => "<none>".into(),
        _ => value.to_string(),
    }
}

fn path(expr: &str) -> Result<JsonPath> {
    let expr = expr
        .trim()
        .trim_start_matches('{')
        .trim_end_matches('}')
        .trim_start_matches('$');
    let prefix = if expr.starts_with(['.', '[']) {
        "$"
    } else {
        "$."
    };
    JsonPath::parse(&format!("{prefix}{expr}"))
        .map_err(|e| Error::Input(format!("invalid JSONPath {expr}: {e}")))
}

enum Piece {
    Text(String),
    Field(JsonPath),
    Range(JsonPath, Vec<Piece>),
}

fn template(mut source: &str) -> Result<Vec<Piece>> {
    let mut parts = Vec::new();
    let mut stack = Vec::new();
    while let Some((literal, rest)) = source.split_once('{') {
        if !literal.is_empty() {
            parts.push(Piece::Text(literal.to_string()));
        }
        let (expr, tail) = rest
            .split_once('}')
            .ok_or_else(|| Error::Input("missing JSONPath }".into()))?;
        source = tail;
        let expr = expr.trim();
        if let Some(query) = expr.strip_prefix("range ") {
            if stack.len() >= 32 {
                return Err(Error::Input("JSONPath ranges nested too deeply".into()));
            }
            stack.push((path(query)?, std::mem::take(&mut parts)));
        } else if expr == "end" {
            let (query, mut outer) = stack
                .pop()
                .ok_or_else(|| Error::Input("unexpected JSONPath end".into()))?;
            outer.push(Piece::Range(query, parts));
            parts = outer;
        } else if expr.starts_with('"') {
            parts.push(Piece::Text(serde_json::from_str(expr)?));
        } else if let Some(literal) = expr.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
            parts.push(Piece::Text(
                literal.replace("\\n", "\n").replace("\\t", "\t"),
            ));
        } else {
            parts.push(Piece::Field(path(expr)?));
        }
    }
    if !stack.is_empty() {
        return Err(Error::Input("missing JSONPath {end}".into()));
    }
    if !source.is_empty() {
        parts.push(Piece::Text(source.to_string()));
    }
    Ok(parts)
}

fn render(parts: &[Piece], value: &Value, out: &mut Stdout) -> Result<()> {
    for part in parts {
        match part {
            Piece::Text(t) => write!(out, "{t}")?,
            Piece::Field(p) => write!(
                out,
                "{}",
                p.query(value)
                    .all()
                    .into_iter()
                    .map(display)
                    .collect::<Vec<_>>()
                    .join(" ")
            )?,
            Piece::Range(p, children) => {
                for item in p.query(value).all() {
                    render(children, item, out)?;
                }
            }
        }
    }
    Ok(())
}

enum Format {
    Server { wide: bool },
    Json,
    Yaml,
    Name,
    Path(Vec<Piece>),
    Columns(Vec<(String, JsonPath)>),
}

impl Format {
    fn parse(output: Option<&str>) -> Result<Self> {
        match output {
            None => Ok(Self::Server { wide: false }),
            Some("wide") => Ok(Self::Server { wide: true }),
            Some("json") => Ok(Self::Json),
            Some("yaml") => Ok(Self::Yaml),
            Some("name") => Ok(Self::Name),
            Some(s) if s.starts_with("jsonpath=") => Ok(Self::Path(template(&s[9..])?)),
            Some(s) if s.starts_with("custom-columns=") => {
                let mut columns = Vec::new();
                for column in s[15..].split(',') {
                    let (name, expr) = column.split_once(':').ok_or_else(|| {
                        Error::Input("use custom-columns=NAME:.metadata.name".into())
                    })?;
                    columns.push((name.to_owned(), path(expr)?));
                }
                Ok(Self::Columns(columns))
            }
            Some(s) => Err(Error::Input(format!(
                "unknown output {s}, see kubectl get --help"
            ))),
        }
    }
}

fn age(value: &Value, now: u64) -> Result<String> {
    let Some(s) = value["metadata"]["creationTimestamp"].as_str() else {
        return Ok("<unknown>".into());
    };
    let date = OffsetDateTime::parse(s, &Rfc3339)
        .map_err(|e| Error::Input(format!("invalid creationTimestamp: {e}")))?;
    let seconds = (now as i64 / 1000 - date.unix_timestamp()).max(0);
    Ok(match seconds {
        0..120 => format!("{seconds}s"),
        120..3600 => format!("{}m", seconds / 60),
        3600..86400 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86400),
    })
}

fn server_table(value: &Value, wide: bool, all: bool, now: u64) -> Result<Table> {
    let mut table = Table::new(&[]);
    if value["kind"] == "Table" {
        let mut indices = Vec::new();
        for (i, column) in array(value, "columnDefinitions")?.iter().enumerate() {
            if wide || column["priority"].as_i64().unwrap_or(0) <= 0 {
                table.headers.push(text(column, "name")?.to_uppercase());
                indices.push(i);
            }
        }
        for row in array(value, "rows")? {
            let cells = array(row, "cells")?;
            let mut line = Vec::new();
            if all {
                line.push(text(&row["object"]["metadata"], "namespace")?.to_owned());
            }
            for &i in &indices {
                line.push(display(cells.get(i).ok_or(Error::Response("table cell"))?));
            }
            table.rows.push(line);
        }
    } else {
        table = Table::new(&["NAME", "AGE"]);
        for item in items(value)? {
            let mut row = vec![text(&item["metadata"], "name")?.into(), age(item, now)?];
            if all {
                row.insert(0, text(&item["metadata"], "namespace")?.into());
            }
            table.rows.push(row);
        }
    }
    if all {
        table.headers.insert(0, "NAMESPACE".into());
    }
    Ok(table)
}

fn items(value: &Value) -> Result<&[Value]> {
    if value.get("items").is_some() {
        array(value, "items")
    } else {
        Ok(std::slice::from_ref(value))
    }
}

fn sort(values: &mut [Value], query: &JsonPath, object: impl Fn(&Value) -> &Value) {
    values.sort_by(|a, b| {
        let x = query.query(object(a));
        let y = query.query(object(b));
        match (
            x.first().unwrap_or(&Value::Null),
            y.first().unwrap_or(&Value::Null),
        ) {
            (Value::Number(x), Value::Number(y)) => x
                .as_f64()
                .partial_cmp(&y.as_f64())
                .unwrap_or(std::cmp::Ordering::Equal),
            (Value::Number(_), _) => std::cmp::Ordering::Less,
            (_, Value::Number(_)) => std::cmp::Ordering::Greater,
            (x, y) => display(x).cmp(&display(y)),
        }
    });
}

fn requests<'a>(
    targets: &'a [String],
    catalog: &'a crate::api::Catalog,
) -> Result<Vec<(&'a Kind, Option<&'a str>)>> {
    let Some((first, names)) = targets.split_first() else {
        return Err(Error::Input("use get TYPE or TYPE/NAME".into()));
    };
    let mut result = Vec::new();
    if first.contains('/') {
        for target in targets {
            let (ty, name) = target
                .split_once('/')
                .ok_or_else(|| Error::Input("use TYPE/NAME for each target".into()))?;
            result.push((catalog.find(ty)?, Some(name)));
        }
    } else {
        for ty in first.split(',') {
            let kind = catalog.find(ty)?;
            if names.is_empty() {
                result.push((kind, None));
            }
            for name in names {
                result.push((kind, Some(name.as_str())));
            }
        }
    }
    Ok(result)
}

impl Client<'_> {
    pub fn resources(&self, g: GetOptions, out: &mut Stdout) -> Result<()> {
        let format = Format::parse(g.output.as_deref())?;
        let order = g.sort_by.as_deref().map(path).transpose()?;
        let catalog = self.discover()?;
        let targets = requests(&g.targets, &catalog)?;
        let mut objects = Vec::new();
        let mut single = None;
        let mut tables: Vec<Table> = Vec::new();
        for &(kind, name) in &targets {
            let mut url = kind.path(self.ns, name)?;
            if let Some(selector) = &g.selector {
                parameter(&mut url, "labelSelector", selector);
            }
            if let Some(fields) = &g.field_selector {
                parameter(&mut url, "fieldSelector", fields);
            }
            if let Format::Server { wide } = format {
                let all = self.ns.is_none() && kind.namespaced();
                let mut value = self.fetch(url.clone(), View::Table, name.is_none())?;
                if value["kind"] == "Table" && (order.is_some() || all) && name.is_none() {
                    let mut full = self.fetch(url, View::Json, true)?;
                    let name_column = array(&value, "columnDefinitions")?
                        .iter()
                        .position(|column| column["format"] == "name");
                    let entries = array_mut(&mut full, "items")?;
                    let rows = array_mut(&mut value, "rows")?;
                    if rows.len() != entries.len() {
                        return Err(Error::Response("list changed while printing table"));
                    }
                    for (row, item) in rows.iter_mut().zip(entries.drain(..)) {
                        if !row.is_object() {
                            return Err(Error::Response("table row"));
                        }
                        if name_column.is_some_and(|i| row["cells"][i] != item["metadata"]["name"])
                        {
                            return Err(Error::Response("list changed while printing table"));
                        }
                        row["object"] = item;
                    }
                    if let Some(query) = &order {
                        sort(rows, query, |row| &row["object"]);
                    }
                } else if let Some(order) = &order
                    && let Some(entries) = value.get_mut("items").and_then(Value::as_array_mut)
                {
                    sort(entries, order, |v| v);
                }
                let table = server_table(&value, wide, all, self.clock.now_unix_millis())?;
                if let Some(last) = tables.last_mut()
                    && last.headers == table.headers
                {
                    last.rows.extend(table.rows);
                } else {
                    tables.push(table);
                }
                continue;
            }
            let mut value = self.fetch(url, View::Json, name.is_none())?;
            if let Format::Name = format {
                let mut prefix = kind.kind.to_lowercase();
                if !kind.group.is_empty() {
                    prefix.push('.');
                    prefix.push_str(&kind.group);
                }
                if let Some(sorter) = &order
                    && let Some(entries) = value.get_mut("items").and_then(Value::as_array_mut)
                {
                    sort(entries, sorter, |v| v);
                }
                for item in items(&value)? {
                    writeln!(out, "{prefix}/{}", text(&item["metadata"], "name")?)?;
                }
            } else if targets.len() == 1 {
                single = Some(value);
            } else if name.is_some() {
                objects.push(value);
            } else {
                objects.append(array_mut(&mut value, "items")?);
            }
        }
        let mut data = single.unwrap_or_else(
            || json!({"apiVersion":"v1","kind":"List","items":objects,"metadata":{}}),
        );
        if let Some(query) = &order
            && let Some(entries) = data.get_mut("items").and_then(Value::as_array_mut)
        {
            sort(entries, query, |v| v);
        }
        match format {
            Format::Server { .. } => {
                for table in tables {
                    table.print(out, g.no_headers)?;
                }
            }
            Format::Json => writeln!(out, "{data:#}")?,
            Format::Yaml => write!(out, "{}", serde_saphyr::to_string(&data)?)?,
            Format::Name => (),
            Format::Path(parts) => render(&parts, &data, out)?,
            Format::Columns(columns) => {
                let mut table = Table::new(&[]);
                table.headers = columns.iter().map(|(name, _)| name.clone()).collect();
                for item in items(&data)? {
                    let mut row = Vec::new();
                    for (_, query) in &columns {
                        let values = query.query(item).all();
                        row.push(if values.is_empty() {
                            "<none>".into()
                        } else {
                            values
                                .into_iter()
                                .map(display)
                                .collect::<Vec<_>>()
                                .join(",")
                        });
                    }
                    table.rows.push(row);
                }
                table.print(out, g.no_headers)?;
            }
        }
        Ok(())
    }
}
