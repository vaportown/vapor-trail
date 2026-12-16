// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Attachments exist only in a protected in-memory reread of selected replies.
//! An attachment never authorizes a filesystem read or network fetch.

use crate::error::Result;
use crate::parser::{MAIL, MAIL_PATH};
use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub(super) const MAX_ATTACHMENTS: usize = 32;

#[derive(Serialize)]
pub(super) struct Reference {
    id: String,
    kind: String,
    label: String,
}

pub(crate) fn initialize(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE reply_media(
            exchange TEXT NOT NULL, id TEXT NOT NULL, kind TEXT NOT NULL, label TEXT NOT NULL,
            media_type TEXT NOT NULL, payload TEXT, generated INTEGER NOT NULL,
            PRIMARY KEY(exchange,id)
        )",
    )?;
    Ok(())
}

pub(super) fn references(db: &Connection, exchange: &str) -> Result<Vec<Reference>> {
    let mut stmt = db.prepare_cached("SELECT id,kind,label FROM reply_media WHERE exchange=? ORDER BY rowid LIMIT ?")?;
    let rows = stmt.query_map(params![exchange, MAX_ATTACHMENTS + 1], |row| {
        Ok(Reference {
            id: row.get(0)?,
            kind: row.get(1)?,
            label: row.get(2)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn resolve(db: &Connection, members: &[String], id: &str, revision: &str) -> Result<Value> {
    let selected = db
        .query_row(
            "SELECT kind,media_type,payload,exchange FROM reply_media WHERE id=? AND payload IS NOT NULL",
            [id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((kind, media_type, base64, _)) = selected.filter(|(_, _, _, exchange)| members.contains(exchange)) else {
        return Ok(json!({"action":"unavailable","reason":"attachment_unavailable"}));
    };
    Ok(json!({"action":"ready","source_revision":revision,"id":id,"kind":kind,"media_type":media_type,"base64":base64}))
}

// Only the explicit attachment read needs to retain a copy of the encoded data.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Read<'a> {
    References,
    Payload(&'a str),
}

#[derive(Clone, Copy)]
pub(crate) struct Capture<'a> {
    pub db: &'a Connection,
    pub exchange: &'a str,
    pub mode: Read<'a>,
}

// spec[impl summary.media.extract]
impl Capture<'_> {
    pub(crate) fn generated(&self, result: &str) -> Result<()> {
        let mime = if result.starts_with("iVBOR") {
            "image/png"
        } else if result.starts_with("/9j/") {
            "image/jpeg"
        } else if result.starts_with("UklGR") {
            "image/webp"
        } else {
            return Ok(());
        };
        self.add(mime, result, None, true)
    }

    // A later final answer replaces its inline blocks. Generated images belong to
    // the exchange even when the terminal's final text is only a placeholder.
    pub(crate) fn reply(&self, content: Option<&Value>) -> Result<()> {
        self.db
            .execute("DELETE FROM reply_media WHERE exchange=? AND generated=0", [self.exchange])?;
        let Some(content) = content else { return Ok(()) };
        if let Some(text) = content.as_str() {
            return self.diagrams(text);
        }
        for part in content
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_else(|| std::slice::from_ref(content))
        {
            let label = ["alt_text", "alt", "caption"].into_iter().find_map(|k| part[k].as_str());
            match part["type"].as_str() {
                Some("text" | "output_text" | "input_text") => {
                    if let Some(text) = part["text"].as_str() {
                        self.diagrams(text)?;
                    }
                }
                Some("diagram") => {
                    if let Some(text) = part["mermaid"].as_str() {
                        self.add("text/vnd.mermaid", &STANDARD.encode(text), label, false)?;
                    }
                }
                Some(
                    "image" | "input_image" | "output_image" | "video" | "output_video" | "audio" | "output_audio" | "document" | "file"
                    | "output_file",
                ) => {
                    let source = &part["source"];
                    if source["type"] == "base64" {
                        if let (Some(mime), Some(data)) = (source["media_type"].as_str(), source["data"].as_str()) {
                            self.add(mime, data, label, false)?;
                        }
                    } else if let (Some(mime), Some(data)) = (part["media_type"].as_str(), part["data"].as_str()) {
                        self.add(mime, data, label, false)?;
                    } else if let Some((mime, data)) = ["image_url", "video_url", "audio_url", "file_data", "url"]
                        .into_iter()
                        .filter_map(|k| part[k].as_str())
                        .find_map(|u| u.strip_prefix("data:")?.split_once(";base64,"))
                    {
                        self.add(mime, data, label, false)?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub(crate) fn diagrams(&self, text: &str) -> Result<()> {
        let mut lines = text.lines();
        while let Some(line) = lines.next() {
            let mime = match line.trim() {
                "```mermaid" => "text/vnd.mermaid",
                "```vapor-diagram" => "application/vnd.vapor.diagram+json",
                _ => continue,
            };
            let mut body = String::new();
            for row in lines.by_ref() {
                if row.trim() == "```" {
                    self.add(mime, &STANDARD.encode(&body), None, false)?;
                    break;
                }
                body.push_str(row);
                body.push('\n');
            }
        }
        Ok(())
    }

    fn add(&self, mime: &str, encoded: &str, label: Option<&str>, generated: bool) -> Result<()> {
        let (kind, fallback) = match mime {
            "image/png" | "image/jpeg" | "image/webp" | "image/gif" | "image/avif" => ("image", "Image"),
            "video/mp4" | "video/webm" | "video/quicktime" => ("video", "Video"),
            "audio/wav" | "audio/mpeg" | "audio/ogg" | "audio/mp4" => ("audio", "Audio"),
            "application/pdf" => ("document", "PDF"),
            "text/vnd.mermaid" | "application/vnd.vapor.diagram+json" | "image/svg+xml" => ("diagram", "Diagram"),
            _ => return Ok(()),
        };
        let Ok(bytes) = STANDARD.decode(encoded) else { return Ok(()) };
        if bytes.is_empty() {
            return Ok(());
        }
        // Block the selected group even if its only private text is in the media.
        let private = |s: &str| MAIL.is_match(s) || MAIL_PATH.is_match(s);
        if label.is_some_and(private) || std::str::from_utf8(&bytes).is_ok_and(private) {
            self.db.execute(
                "UPDATE exchanges SET prompt=NULL,final=NULL,words=0,chars=0,blocked=1 WHERE id=?",
                [self.exchange],
            )?;
            return Ok(());
        }
        let label = label
            .filter(|s| !s.trim().is_empty() && s.len() <= 384 && !s.chars().any(char::is_control))
            .unwrap_or(fallback);
        let mut hash = Sha256::new();
        hash.update(serde_json::to_vec(&("turn-media-v1", self.exchange, mime, label))?);
        hash.update(&bytes);
        let id = format!("{:x}", hash.finalize());
        self.db.execute(
            "INSERT OR IGNORE INTO reply_media(exchange,id,kind,label,media_type,payload,generated)
             VALUES (?,?,?,?,?,?,?)",
            params![
                self.exchange,
                id,
                kind,
                label,
                mime,
                (self.mode == Read::Payload(&id)).then_some(encoded),
                generated
            ],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reread_only_retains_the_requested_payload() {
        let db = Connection::open_in_memory().unwrap();
        initialize(&db).unwrap();
        let capture = Capture {
            db: &db,
            exchange: "synthetic",
            mode: Read::References,
        };
        let content = json!([
            {"type":"diagram","mermaid":"graph LR\nA-->B"},
            {"type":"diagram","mermaid":"graph LR\nC-->D"}
        ]);
        capture.reply(Some(&content)).unwrap();
        let ids = references(&db, capture.exchange).unwrap();
        let retained = || {
            db.query_row("SELECT count(payload) FROM reply_media", [], |row| row.get::<_, usize>(0))
                .unwrap()
        };
        assert_eq!(retained(), 0);
        Capture {
            mode: Read::Payload(&ids[1].id),
            ..capture
        }
        .reply(Some(&content))
        .unwrap();
        assert_eq!(retained(), 1);
        let member = [capture.exchange.to_owned()];
        assert_eq!(resolve(&db, &member, &ids[0].id, "revision").unwrap()["action"], "unavailable");
        assert_eq!(resolve(&db, &[], &ids[1].id, "revision").unwrap()["action"], "unavailable");
        assert_eq!(resolve(&db, &member, &ids[1].id, "revision").unwrap()["action"], "ready");
    }
}
