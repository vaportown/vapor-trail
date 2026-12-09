// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Small helpers that read SQLite rows the way Trail's JSON output needs them.

use crate::error::Result;
use crate::py;
use rusqlite::types::{Value as Sql, ValueRef};
use rusqlite::{Connection, Params, Row, Statement};
use serde_json::{Map, Value};

/// One column as JSON, keeping SQLite's dynamic int and real types apart.
pub fn cell(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::from(i),
        ValueRef::Real(f) => py::float_value(f),
        ValueRef::Text(t) => Value::String(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => Value::String(String::from_utf8_lossy(b).into_owned()),
    }
}

/// `dict(row)` for a `sqlite3.Row`: column names in select order.
pub fn row_map(row: &Row<'_>, names: &[String]) -> rusqlite::Result<Map<String, Value>> {
    let mut map = Map::with_capacity(names.len());
    for (i, name) in names.iter().enumerate() {
        map.insert(name.clone(), cell(row.get_ref(i)?));
    }
    Ok(map)
}

fn names(statement: &Statement<'_>) -> Vec<String> {
    statement.column_names().into_iter().map(str::to_owned).collect()
}

/// Every row of a query as an ordered JSON object.
pub fn maps<P: Params>(conn: &Connection, sql: &str, params: P) -> Result<Vec<Map<String, Value>>> {
    let mut statement = conn.prepare_cached(sql)?;
    let names = names(&statement);
    let rows = statement.query_map(params, |row| row_map(row, &names))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The first row of a query, if any.
pub fn first<P: Params>(conn: &Connection, sql: &str, params: P) -> Result<Option<Map<String, Value>>> {
    let mut statement = conn.prepare_cached(sql)?;
    let names = names(&statement);
    let mut rows = statement.query(params)?;
    match rows.next()? {
        Some(row) => Ok(Some(row_map(row, &names)?)),
        None => Ok(None),
    }
}

/// Bind a decoded JSON scalar the way Python's sqlite3 module binds it.
pub fn bind(v: &Value) -> Sql {
    match v {
        Value::Null => Sql::Null,
        Value::Bool(b) => Sql::Integer(i64::from(*b)),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Sql::Integer(i)
            } else {
                Sql::Real(n.as_f64().unwrap_or(f64::NAN))
            }
        }
        Value::String(s) => Sql::Text(s.clone()),
        other => Sql::Text(other.to_string()),
    }
}

pub fn bind_opt(v: Option<&Value>) -> Sql {
    v.map(bind).unwrap_or(Sql::Null)
}

pub fn text(s: impl Into<String>) -> Sql {
    Sql::Text(s.into())
}

pub fn opt_text(s: Option<impl Into<String>>) -> Sql {
    s.map(|s| Sql::Text(s.into())).unwrap_or(Sql::Null)
}

pub fn real(f: f64) -> Sql {
    Sql::Real(f)
}

pub fn int(i: i64) -> Sql {
    Sql::Integer(i)
}

/// Read a JSON field as a string slice.
pub fn s<'a>(row: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    row.get(key).and_then(Value::as_str)
}

pub fn i(row: &Map<String, Value>, key: &str) -> Option<i64> {
    row.get(key).and_then(Value::as_i64)
}

pub fn f(row: &Map<String, Value>, key: &str) -> Option<f64> {
    row.get(key).and_then(Value::as_f64)
}
