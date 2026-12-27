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
        "CREATE TABLE summary_prompts(exchange TEXT PRIMARY KEY, digest BLOB NOT NULL, notice INTEGER NOT NULL);
         CREATE TABLE reply_media(
            exchange TEXT NOT NULL, id TEXT NOT NULL, kind TEXT NOT NULL, label TEXT NOT NULL,
            media_type TEXT NOT NULL, payload TEXT, generated INTEGER NOT NULL,
            PRIMARY KEY(exchange,id)
        )",
    )?;
    Ok(())
}

pub(super) fn select_references(db: &Connection) -> rusqlite::Result<rusqlite::Statement<'_>> {
    db.prepare("SELECT id,kind,label FROM reply_media WHERE exchange=? ORDER BY rowid LIMIT ?")
}

pub(super) fn references(stmt: &mut rusqlite::Statement<'_>, exchange: &str) -> Result<Vec<Reference>> {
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

    // A completion receipt may repeat just the terminal's text, even when
    // the actual answer contains inline media. Only structured replacements
    // can retire that answer's attachments. A new final answer always can.
    pub(crate) fn receipt(&self, content: &Value, text: Option<&str>) -> Result<()> {
        if parts(content)
            .iter()
            .filter_map(public_part)
            .any(|part| !matches!(part, PublicPart::Text(_)))
        {
            return self.reply(Some(content));
        }
        if let Some(text) = text {
            self.diagrams(&mut None, text)?;
        }
        Ok(())
    }

    // A later final answer replaces its inline blocks. Generated images belong to
    // the exchange even when the terminal's final text is only a placeholder.
    pub(crate) fn reply(&self, content: Option<&Value>) -> Result<()> {
        self.db
            .execute("DELETE FROM reply_media WHERE exchange=? AND generated=0", [self.exchange])?;
        let Some(content) = content else { return Ok(()) };
        if let Some(text) = content.as_str() {
            return self.diagrams(&mut None, text);
        }
        let mut open = None;
        for part in parts(content) {
            let Some(block) = public_part(part) else { continue };
            let label = ["alt_text", "alt", "caption"].into_iter().find_map(|k| part[k].as_str());
            match block {
                PublicPart::Text(text) => self.diagrams(&mut open, text)?,
                PublicPart::Diagram(text) => self.add("text/vnd.mermaid", &STANDARD.encode(text), label, false)?,
                PublicPart::Media(mime, bytes) => self.add(mime, bytes, label, false)?,
            }
        }
        Ok(())
    }

    // Keep the literal or diagram fence across adjacent public text parts.
    // The selected response joins those parts with one newline.
    fn diagrams(&self, open: &mut Option<OpenFence>, text: &str) -> Result<()> {
        for line in text.split('\n') {
            let line = line.strip_suffix('\r').unwrap_or(line);
            let boundary = fence(line);
            if let Some(block) = open {
                if matches!(boundary, Some((ch, n, "")) if ch == block.marker && n >= block.count) {
                    if let Some(mime) = block.mime {
                        self.add(mime, &STANDARD.encode(&block.body), None, false)?;
                    }
                    *open = None;
                } else if block.mime.is_some() {
                    block.body.push_str(line);
                    block.body.push('\n');
                }
                continue;
            }
            let Some((marker, count, info)) = boundary else { continue };
            if marker == '`' && info.contains('`') {
                continue;
            }
            let mime = match info {
                "mermaid" => Some("text/vnd.mermaid"),
                "vapor-diagram" => Some("application/vnd.vapor.diagram+json"),
                _ => None,
            };
            *open = Some(OpenFence {
                marker,
                count,
                mime,
                body: String::new(),
            });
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

struct OpenFence {
    marker: char,
    count: usize,
    mime: Option<&'static str>,
    body: String,
}

fn parts(content: &Value) -> &[Value] {
    content
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(content))
}

// Apply one visibility decision to both the text and the attachments. Even
// a recognized public block type can carry a private thought marker.
fn visible(part: &Value) -> bool {
    part.as_object().is_some_and(visible_fields)
}

pub(crate) fn visible_fields(fields: &serde_json::Map<String, Value>) -> bool {
    fields.get("role").is_none_or(|role| role == "assistant" || role == "model") && public_fields(fields)
}

pub(crate) fn visible_request(fields: &serde_json::Map<String, Value>) -> bool {
    fields.get("role").is_none_or(|role| role == "user") && public_fields(fields)
}

fn public_fields(fields: &serde_json::Map<String, Value>) -> bool {
    !fields.iter().any(|(key, value)| match key.as_str() {
        "thought" | "hidden" | "is_thought" | "isThought" => value != false,
        "thoughtSignature" | "thought_signature" | "reasoning" | "thinking" | "tool_result" | "tool_use" | "functionCall"
        | "functionResponse" | "function_call" | "function_response" => true,
        _ => false,
    })
}

enum PublicPart<'a> {
    Text(&'a str),
    Diagram(&'a str),
    Media(&'a str, &'a str),
}

fn public_part(part: &Value) -> Option<PublicPart<'_>> {
    if !visible(part) {
        return None;
    }
    let (mime, bytes) = match part.get("type") {
        None if part.as_object()?.len() == 1 && part.get("text").is_some() => return Some(PublicPart::Text(part["text"].as_str()?)),
        None => inline_blob(part)?,
        Some(kind) => match kind.as_str()? {
            "text" | "output_text" | "input_text" => return Some(PublicPart::Text(part["text"].as_str()?)),
            "diagram" => return Some(PublicPart::Diagram(part["mermaid"].as_str()?)),
            key @ ("image_url" | "video_url" | "audio_url") => inline_url(&part[key])?,
            "input_audio" => {
                let audio = &part["input_audio"];
                if !visible(audio) {
                    return None;
                }
                let mime = match audio["format"].as_str()? {
                    "wav" => "audio/wav",
                    "mp3" => "audio/mpeg",
                    _ => return None,
                };
                (mime, audio["data"].as_str()?)
            }
            "image" | "input_image" | "output_image" | "video" | "output_video" | "audio" | "output_audio" | "document" | "file"
            | "output_file" => {
                let source = &part["source"];
                if source["type"] == "base64" {
                    if !visible(source) {
                        return None;
                    }
                    (source["media_type"].as_str()?, source["data"].as_str()?)
                } else if let (Some(mime), Some(data)) = (part["media_type"].as_str(), part["data"].as_str()) {
                    (mime, data)
                } else {
                    ["image_url", "video_url", "audio_url", "file_data", "url"]
                        .into_iter()
                        .find_map(|k| inline_url(&part[k]))?
                }
            }
            _ => return None,
        },
    };
    Some(PublicPart::Media(mime, bytes))
}

pub(crate) fn reply_text(content: Option<&Value>) -> String {
    let Some(content) = content else { return String::new() };
    if let Some(text) = content.as_str() {
        return text.to_owned();
    }
    parts(content)
        .iter()
        .filter_map(|part| match public_part(part)? {
            PublicPart::Text(text) => Some(text),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// Untagged media parts contain exactly one blob, optionally with a label.
// A thought, a tool result, or a second encoding makes the part ambiguous.
fn inline_blob(part: &Value) -> Option<(&str, &str)> {
    let mut content = part
        .as_object()?
        .keys()
        .map(String::as_str)
        .filter(|k| !matches!(*k, "alt_text" | "alt" | "caption"));
    let (field, mime) = match (content.next(), content.next()) {
        (Some("inlineData"), None) => ("inlineData", "mimeType"),
        (Some("inline_data"), None) => ("inline_data", "mime_type"),
        _ => return None,
    };
    let blob = &part[field];
    if !visible(blob) {
        return None;
    }
    Some((blob[mime].as_str()?, blob["data"].as_str()?))
}

// No file lookup or network fallback. Some clients wrap the URL in an
// object alongside display options. Only inspect the explicit URL field.
fn inline_url(value: &Value) -> Option<(&str, &str)> {
    let url = match value {
        Value::String(url) => url.as_str(),
        _ if visible(value) => value["url"].as_str()?,
        _ => return None,
    };
    url.strip_prefix("data:")?.split_once(";base64,")
}

fn fence(line: &str) -> Option<(char, usize, &str)> {
    let text = line.trim_start_matches(' ');
    if line.len() - text.len() > 3 {
        return None;
    }
    let marker = text.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let rest = text.trim_start_matches(marker);
    let count = text.len() - rest.len();
    (count >= 3).then(|| (marker, count, rest.trim()))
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
        let mut select = select_references(&db).unwrap();
        let ids = references(&mut select, capture.exchange).unwrap();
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
        let other = Capture {
            exchange: "other",
            ..capture
        };
        other.reply(Some(&content)).unwrap();
        capture.reply(None).unwrap();
        assert!(references(&mut select, capture.exchange).unwrap().is_empty());
        assert_eq!(references(&mut select, other.exchange).unwrap().len(), 2);
        assert_eq!(retained(), 0);
    }
}
