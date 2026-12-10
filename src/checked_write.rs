// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Keep decoded writes in memory until the caller checks the text bound for SQLite.

use crate::error::{value, Error, Result};
use rusqlite::{params_from_iter, types::Value, Connection};
use std::cell::RefCell;

pub type TextCheck<'a> = dyn Fn(&[&str]) -> Result<Vec<String>> + 'a;

pub(crate) const MAX_TEXTS: usize = 64;
pub(crate) const MAX_BODY: usize = 64 * 1024;
const EMPTY_BODY: usize = b"{\"texts\":[]}".len();

fn check_texts(check: &TextCheck<'_>, texts: &[&str]) -> Result<Vec<String>> {
    let mut answers = Vec::with_capacity(texts.len());
    let mut first = 0;
    while first < texts.len() {
        let mut count = 0;
        let mut bytes = EMPTY_BODY;
        for &text in texts[first..].iter().take(MAX_TEXTS) {
            if text.len() > MAX_BODY {
                return value("Text exceeds the maximum size for a storage check");
            }
            let encoded = serde_json::to_vec(text)?.len();
            if bytes + encoded + usize::from(count != 0) > MAX_BODY {
                break;
            }
            bytes += encoded + usize::from(count != 0);
            count += 1;
        }
        if count == 0 {
            return value("Text exceeds the maximum size for a storage check");
        }
        let reply = check(&texts[first..first + count]).map_err(|_| Error::Value("Trail could not check text for storage".into()))?;
        if reply.len() != count {
            return value("Trail received an incomplete text check");
        }
        answers.extend(reply);
        first += count;
    }
    Ok(answers)
}

struct Write {
    sql: &'static str,
    values: Vec<Value>,
    display: Option<usize>,
}

#[derive(Default)]
struct Batch {
    writes: Vec<Write>,
    texts: usize,
    bytes: usize,
}

pub(crate) struct Writes<'a> {
    db: &'a Connection,
    check: Option<&'a TextCheck<'a>>,
    pending: RefCell<Batch>,
}

impl<'a> Writes<'a> {
    pub(crate) fn new(db: &'a Connection, check: Option<&'a TextCheck<'a>>) -> Self {
        Self {
            db,
            check,
            pending: RefCell::default(),
        }
    }

    pub(crate) fn execute(&self, sql: &'static str, values: Vec<Value>, display: Option<usize>) -> Result<()> {
        if self.check.is_none() {
            self.db.prepare_cached(sql)?.execute(params_from_iter(values))?;
            return Ok(());
        }
        let strings = values.iter().filter_map(|v| if let Value::Text(s) = v { Some(s) } else { None });
        let (texts, bytes) = strings.fold((0, 0), |(count, bytes), s| (count + 1, bytes + s.len()));
        let mut batch = self.pending.borrow_mut();
        if batch.texts + texts > MAX_TEXTS || batch.bytes + bytes > MAX_BODY || batch.writes.len() >= MAX_TEXTS {
            drop(batch);
            self.flush()?;
            batch = self.pending.borrow_mut();
        }
        batch.texts += texts;
        batch.bytes += bytes;
        batch.writes.push(Write { sql, values, display });
        Ok(())
    }

    pub(crate) fn flush(&self) -> Result<()> {
        let Some(check) = self.check else { return Ok(()) };
        let batch = std::mem::take(&mut *self.pending.borrow_mut());
        let texts: Vec<_> = batch
            .writes
            .iter()
            .flat_map(|w| &w.values)
            .filter_map(|v| if let Value::Text(s) = v { Some(s.as_str()) } else { None })
            .collect();
        let mut answers = check_texts(check, &texts)?.into_iter();
        for mut write in batch.writes {
            for (i, v) in write.values.iter_mut().enumerate() {
                if let Value::Text(s) = v {
                    let answer = answers.next().expect("checked batch count");
                    if answer != *s && write.display != Some(i) {
                        return value("Trail could not preserve an index identifier or accounting field after its text check");
                    }
                    *s = answer;
                }
            }
            self.db.prepare_cached(write.sql)?.execute(params_from_iter(write.values))?;
        }
        Ok(())
    }
}
