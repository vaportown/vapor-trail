// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Read receipts once in time order. Reports decide which evidence counts.
//! spec[harness.quota.shared-meters]

use crate::{db, error::Result, pricing::report_price};
use rusqlite::{params, Connection};
use serde_json::{Map, Value};

pub(crate) enum Evidence {
    Direct(String),
    Inherited(String),
    Unbound,
}

pub(crate) enum Scope<'a> {
    Windows { since: i64 },
    Forecast { account: &'a str, since: i64, through: i64 },
}

pub(crate) struct Receipt {
    pub at: f64,
    pub provider: String,
    pub evidence: Evidence,
    pub price: Option<i128>,
    pub fields: Map<String, Value>,
}

// trail_usage resolves the call's own billing window or sign-in. Only a worker
// shares its parent's process. Follow one parent and never cross a fork.
const USAGE: &str = "SELECT u.*, CASE WHEN u.account IS NULL THEN (SELECT coalesce(
     (SELECT w.account FROM billing_windows w
       WHERE w.session=s.parent AND w.start<=u.timestamp AND w.end>u.timestamp LIMIT 1),
     (SELECT p.account FROM sources p WHERE p.sid=s.parent AND p.active=1 AND p.account IS NOT NULL LIMIT 1))
   FROM calls c JOIN sources s ON s.src=c.src AND s.active=1
   WHERE c.exchange_id=u.exchange_id AND c.call_id=u.call_id AND s.kind='worker' LIMIT 1) END AS inherited
 FROM trail_usage u WHERE u.timestamp>=?1";

// Restrict candidates before reading receipts. A resumed session may have
// switched payers, so ownership of the source alone is insufficient.
const OWNED: &str = "WITH owned_sources AS (
    SELECT src FROM sources WHERE account=?2
    UNION SELECT s.src FROM billing_windows w JOIN sources s ON s.sid=w.session
        WHERE w.account=?2 AND w.end>=?1 AND w.start<=?3
    )";
const DIRECT: &str = "AND u.timestamp<=?3 AND u.account=?2 AND u.exchange_id IN
    (SELECT id FROM exchanges WHERE src IN (SELECT src FROM owned_sources))";

pub(crate) fn read(db: &Connection, scope: Scope<'_>, mut accept: impl FnMut(Receipt)) -> Result<()> {
    let sql = match scope {
        Scope::Windows { .. } => format!("{USAGE} ORDER BY u.timestamp"),
        Scope::Forecast { .. } => format!("{OWNED} {USAGE} {DIRECT} ORDER BY u.timestamp"),
    };
    let mut statement = db.prepare(&sql)?;
    let names: Vec<String> = statement.column_names().into_iter().map(str::to_owned).collect();
    let mut rows = match scope {
        Scope::Windows { since } => statement.query([since])?,
        Scope::Forecast { account, since, through } => statement.query(params![since, account, through])?,
    };
    while let Some(row) = rows.next()? {
        let mut fields = db::row_map(row, &names)?;
        let evidence = match (fields.remove("inherited"), fields["account"].as_str()) {
            (_, Some(account)) => Evidence::Direct(account.to_owned()),
            (Some(Value::String(parent)), None) => Evidence::Inherited(parent),
            _ => Evidence::Unbound,
        };
        accept(Receipt {
            at: fields["timestamp"].as_f64().unwrap_or(f64::NAN),
            provider: fields["provider"].as_str().unwrap_or_default().to_owned(),
            evidence,
            price: report_price(&fields),
            fields,
        });
    }
    Ok(())
}
