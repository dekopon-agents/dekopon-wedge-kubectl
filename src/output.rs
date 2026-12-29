use dekopon_provider_sdk::Stdout;
use serde_json::{Value, json};
use serde_json_path::JsonPath;
use std::{collections::BTreeMap, io::Write, ops::ControlFlow};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{
    Error, GetOptions, Result,
    api::{Client, Kind, View, array, array_mut, omit_managed_fields, parameter, text},
    notice,
    watch::{self, Change, Cursor, Step, quote},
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

    fn qualify(&mut self, kind: &Kind) -> Result<()> {
        let label = kind.qualified_name();
        if let Some(index) = self.headers.iter().position(|h| h == "NAME") {
            let prefix = format!("{label}/");
            for row in &mut self.rows {
                row.get_mut(index)
                    .ok_or(Error::Response("table name cell"))?
                    .insert_str(0, &prefix);
            }
        } else {
            self.headers.insert(0, "KIND".into());
            for row in &mut self.rows {
                row.insert(0, label.clone());
            }
        }
        Ok(())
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

fn expression(expr: &str) -> &str {
    let expr = expr.trim().trim_start_matches('{').trim_end_matches('}');
    expr.strip_prefix(['$', '@']).unwrap_or(expr)
}

fn path(expr: &str) -> Result<JsonPath> {
    let query = expression(expr);
    let mut normalized = String::from("$");
    let mut chars = std::iter::once('.')
        .filter(|_| !query.is_empty() && !query.starts_with(['.', '[']))
        .chain(query.chars())
        .peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' | '\'' => {
                normalized.push(c);
                while let Some(ch) = chars.next() {
                    normalized.push(ch);
                    if ch == c {
                        break;
                    }
                    if ch == '\\'
                        && let Some(escaped) = chars.next()
                    {
                        normalized.push(escaped);
                    }
                }
            }
            '.' if chars
                .peek()
                .is_some_and(|ch| ch.is_alphabetic() || matches!(ch, '_' | '-' | '\\')) =>
            {
                let mut key = String::new();
                while let Some(&next) = chars.peek() {
                    if next == '\\' {
                        chars.next();
                        key.push(chars.next().ok_or_else(|| {
                            Error::Input(format!("unfinished escape in JSONPath {expr}"))
                        })?);
                    } else if next.is_alphanumeric() || matches!(next, '_' | '-' | '/') {
                        key.push(next);
                        chars.next();
                    } else {
                        break;
                    }
                }
                if normalized.ends_with('.') {
                    normalized.push('.');
                }
                normalized.push('[');
                normalized.push_str(&serde_json::to_string(&key)?);
                normalized.push(']');
            }
            _ => normalized.push(c),
        }
    }
    JsonPath::parse(&normalized).map_err(|e| Error::Input(format!("invalid JSONPath {expr}: {e}")))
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
    fn hide_managed_fields(&self, options: &GetOptions) -> bool {
        match self {
            Self::Json | Self::Yaml => !options.show_managed_fields,
            Self::Server { .. } | Self::Name | Self::Path(_) | Self::Columns(_) => false,
        }
    }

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

enum SortField<'a> {
    Empty,
    Missing(&'a str),
    Found,
}

impl<'a> SortField<'a> {
    fn sort(
        &mut self,
        values: &mut [Value],
        (expr, query): &(&'a str, JsonPath),
        object: impl Fn(&Value) -> &Value,
    ) {
        if values.is_empty() {
            return;
        }
        if !values
            .iter()
            .any(|v| query.query(object(v)).first().is_some())
        {
            if let Self::Empty = self {
                *self = Self::Missing(expr);
            }
            return;
        }
        *self = Self::Found;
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

    fn check(&self) -> Result<()> {
        match self {
            Self::Empty | Self::Found => Ok(()),
            Self::Missing(expr) => {
                let field = expression(expr);
                let field = field.strip_prefix('.').unwrap_or(field);
                Err(Error::Input(format!(
                    "couldn't find any field with path \"{{.{field}}}\" in the list of objects"
                )))
            }
        }
    }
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

impl GetOptions {
    pub fn continuation(&self) -> String {
        let mode = if self.watch_only {
            "--watch-only"
        } else {
            "--watch"
        };
        let mut line = format!("kubectl get {} {mode}", quote(&self.targets.join(",")));
        for (flag, value) in [
            ("-l", &self.selector),
            ("--field-selector", &self.field_selector),
            ("-o", &self.output),
        ] {
            if let Some(v) = value {
                line.push_str(&format!(" {flag} {}", quote(v)));
            }
        }
        if self.no_headers {
            line.push_str(" --no-headers");
        }
        if self.show_managed_fields {
            line.push_str(" --show-managed-fields");
        }
        line
    }
}

impl Client<'_> {
    pub fn resources(&self, g: &GetOptions, out: &mut Stdout) -> Result<()> {
        let format = Format::parse(g.output.as_deref())?;
        let order = g
            .sort_by
            .as_deref()
            .map(|expr| path(expr).map(|p| (expr, p)))
            .transpose()?;
        let catalog = self.discover()?;
        let targets = requests(&g.targets, &catalog)?;
        let named = targets.iter().any(|(_, name)| name.is_some());
        if named && (g.selector.is_some() || g.field_selector.is_some()) {
            return Err(Error::Input(
                "name cannot be provided when a selector is specified".into(),
            ));
        }
        let summary = match format {
            Format::Server { .. } | Format::Name => true,
            Format::Json | Format::Yaml | Format::Path(_) | Format::Columns(_) => false,
        };
        if named && targets.len() > 1 && order.is_some() && summary {
            return Err(Error::Input("--sort-by can't sort resources given by name here. Leave out the names, or use -o json".into()));
        }
        let mut objects = Vec::new();
        let mut single = None;
        let mixed = targets
            .windows(2)
            .any(|pair| !std::ptr::eq(pair[0].0, pair[1].0));
        let mut tables: Vec<(&Kind, Table)> = Vec::new();
        let mut printed_name = false;
        let mut pending_names = Vec::new();
        let mut field = SortField::Empty;
        let reads = targets.iter().map(|&(kind, name)| -> Result<()> {
            let mut url = kind.path(self.ns, name)?;
            if let Some(selector) = &g.selector {
                parameter(&mut url, "labelSelector", selector);
            }
            if let Some(fields) = &g.field_selector {
                parameter(&mut url, "fieldSelector", fields);
            }
            if g.watch || g.watch_only {
                return self.watch_list(g, kind, &url, &format, out);
            }
            if let Format::Server { wide } = format {
                let all = self.ns.is_none() && kind.namespaced();
                let mut value = self.fetch(url.clone(), View::Table, name.is_none())?;
                if value["kind"] == "Table" && (order.is_some() || all) && name.is_none() {
                    let version = value["metadata"]["resourceVersion"]
                        .as_str()
                        .filter(|v| !v.is_empty());
                    let mut full = self.fetch(url, View::TableObjects(version), true)?;
                    if version.is_some_and(|v| full["metadata"]["resourceVersion"] != v) {
                        return Err(Error::Response("list changed while printing table"));
                    }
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
                        field.sort(rows, query, |row| &row["object"]);
                    }
                } else if let Some(query) = &order
                    && let Some(entries) = value.get_mut("items").and_then(Value::as_array_mut)
                {
                    field.sort(entries, query, |v| v);
                }
                let mut table = server_table(&value, wide, all, self.clock.now_unix_millis())?;
                if table.rows.is_empty() {
                    return Ok(());
                }
                if mixed {
                    table.qualify(kind)?;
                }
                if let Some((previous, last)) = tables.last_mut()
                    && std::ptr::eq(*previous, kind)
                    && last.headers == table.headers
                {
                    last.rows.extend(table.rows);
                } else {
                    tables.push((kind, table));
                }
                return Ok(());
            }
            let mut value = self.fetch(url, View::Json, name.is_none())?;
            if let Format::Name = format {
                let prefix = kind.qualified_name();
                if let Some(query) = &order
                    && let Some(entries) = value.get_mut("items").and_then(Value::as_array_mut)
                {
                    field.sort(entries, query, |v| v);
                    if let SortField::Found = field
                        && !pending_names.is_empty()
                    {
                        out.write_all(&pending_names)?;
                        pending_names.clear();
                    }
                }
                for item in items(&value)? {
                    let name = text(&item["metadata"], "name")?;
                    if let SortField::Missing(_) = field {
                        writeln!(pending_names, "{prefix}/{name}")?;
                    } else {
                        printed_name = true;
                        writeln!(out, "{prefix}/{name}")?;
                    }
                }
                return Ok(());
            }
            if name.is_none() {
                for item in array_mut(&mut value, "items")? {
                    let fields = item.as_object_mut().ok_or(Error::Response("list item"))?;
                    fields
                        .entry("kind")
                        .or_insert_with(|| kind.kind.as_str().into());
                    fields
                        .entry("apiVersion")
                        .or_insert_with(|| kind.api_version().into());
                }
            }
            if targets.len() == 1 {
                single = Some(value);
            } else if name.is_some() {
                objects.push(value);
            } else {
                objects.append(array_mut(&mut value, "items")?);
            }
            Ok(())
        });
        let mut outcome = Ok(());
        for result in reads {
            if let Err(error) = result {
                if !named {
                    return Err(error);
                }
                if let Err(previous) = outcome {
                    notice(&format!("{previous}\n"));
                }
                let missing = error.not_found();
                outcome = Err(error);
                if !missing {
                    break;
                }
            }
        }
        if summary {
            field.check()?;
            if tables.is_empty() && !printed_name && !g.watch && !g.watch_only && outcome.is_ok() {
                match self
                    .ns
                    .filter(|_| targets.iter().all(|(kind, _)| kind.namespaced()))
                {
                    Some(ns) => notice(&format!("No resources found in {ns} namespace.\n")),
                    None => notice("No resources found\n"),
                }
            }
            for (i, (_, table)) in tables.into_iter().enumerate() {
                if i != 0 && !g.no_headers {
                    writeln!(out)?;
                }
                table.print(out, g.no_headers)?;
            }
            return outcome;
        }
        if objects.is_empty() && single.is_none() && outcome.is_err() {
            return outcome;
        }
        let mut data = single.unwrap_or_else(
            || json!({"apiVersion":"v1","kind":"List","items":objects,"metadata":{}}),
        );
        if let Some(query) = &order
            && let Some(entries) = data.get_mut("items").and_then(Value::as_array_mut)
        {
            field.sort(entries, query, |v| v);
        }
        if let Err(error) = field.check() {
            if outcome.is_ok() {
                return Err(error);
            }
            notice(&format!("{error}\n"));
        }
        if format.hide_managed_fields(g) {
            if targets.len() == 1 && named {
                omit_managed_fields(&mut data);
            } else {
                for item in array_mut(&mut data, "items")? {
                    omit_managed_fields(item);
                }
            }
        }
        format.print(&data, out, g.no_headers)?;
        outcome
    }

    fn watch_list(
        &self,
        g: &GetOptions,
        kind: &Kind,
        path: &str,
        format: &Format,
        out: &mut Stdout,
    ) -> Result<()> {
        let all = self.ns.is_none() && kind.namespaced();
        let mut no_headers = g.no_headers;
        let mut print = |event: &str, item: &mut Value| -> Result<()> {
            let meta = &item["metadata"];
            match format {
                Format::Server { .. } => {
                    let ns = if all { "NAMESPACE\t" } else { "" };
                    if !no_headers {
                        writeln!(out, "EVENT\t{ns}NAME\tVERSION")?;
                    }
                    write!(out, "{event}\t")?;
                    if all {
                        write!(out, "{}\t", text(meta, "namespace")?)?;
                    }
                    writeln!(out, "{}\t{}", text(meta, "name")?, watch::version(item)?)?;
                }
                Format::Name => writeln!(out, "{}/{}", kind.qualified_name(), text(meta, "name")?)?,
                other => {
                    if let Format::Yaml = other {
                        writeln!(out, "---")?;
                    }
                    if other.hide_managed_fields(g) {
                        omit_managed_fields(item);
                    }
                    other.print(item, out, no_headers)?;
                }
            }
            no_headers = true;
            Ok(())
        };
        let key = |value: &Value| -> Result<_> {
            let meta = &value["metadata"];
            let ns = if all { text(meta, "namespace")? } else { "" };
            Ok(format!("{ns}/{}", text(meta, "name")?))
        };
        let mut cursor = Cursor::Current;
        let mut versions = BTreeMap::new();
        loop {
            let initial = matches!(cursor, Cursor::Current);
            let mut current = BTreeMap::new();
            self.pages(path.to_owned(), View::Json, true, |mut page| {
                cursor = Cursor::After(watch::version(&page)?.to_owned());
                for item in array_mut(&mut page, "items")? {
                    let id = key(item)?;
                    let version = watch::version(item)?.to_owned();
                    if !(initial && g.watch_only) && versions.get(&id) != Some(&version) {
                        print(if initial { "LIST" } else { "SYNC" }, item)?;
                    }
                    current.insert(id, version);
                }
                Ok(())
            })?;
            versions = current;
            loop {
                let step = self.watch(path, &mut cursor, |change, item| {
                    let id = key(item)?;
                    let event = match change {
                        Change::Deleted => {
                            versions.remove(&id);
                            "DELETED"
                        }
                        Change::Added | Change::Modified => {
                            versions.insert(id, watch::version(item)?.to_owned());
                            if change == Change::Added {
                                "ADDED"
                            } else {
                                "MODIFIED"
                            }
                        }
                        Change::Bookmark | Change::Error => return Ok(ControlFlow::Continue(())),
                    };
                    print(event, item)?;
                    Ok(ControlFlow::Continue(()))
                })?;
                match step {
                    Step::Next => {}
                    Step::Refresh => break,
                    Step::Done => return Ok(()),
                }
            }
        }
    }
}

impl Format {
    fn print(&self, data: &Value, out: &mut Stdout, no_headers: bool) -> Result<()> {
        match self {
            Format::Server { .. } => (),
            Format::Json => writeln!(out, "{data:#}")?,
            Format::Yaml => write!(out, "{}", serde_saphyr::to_string(&data)?)?,
            Format::Name => (),
            Format::Path(parts) => render(parts, data, out)?,
            Format::Columns(columns) => {
                let mut table = Table::new(&[]);
                table.headers = columns.iter().map(|(name, _)| name.clone()).collect();
                for item in items(data)? {
                    let mut row = Vec::new();
                    for (_, query) in columns {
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
                table.print(out, no_headers)?;
            }
        }
        Ok(())
    }
}
