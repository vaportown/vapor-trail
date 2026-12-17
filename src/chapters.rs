// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Read previously scrubbed digests of finished turns in one trail lane. A digest's
//! turn number is stable across harness switches. A revision changes whenever
//! its input, including the previous turn's running chapter summary, changes.

#[cfg(unix)]
pub mod completion;
#[cfg(unix)]
pub mod indexed;
#[cfg(unix)]
pub mod input;
#[cfg(unix)]
pub(crate) mod media;

use crate::error::{value, Error, Result};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};

const MAX_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Lane {
    finished_turns: u32,
    digests: Vec<Digest>,
}

// spec[impl summary.chapter.same-call]
// The host supplies one result per revision. Require its turn summary,
// chapter decision and running summary together before projecting any text.
#[derive(Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Digest {
    turn: u32,
    exchange_id: Option<String>,
    revision: u32,
    // Zero on the first turn. Each subsequent digest must name the revision
    // of the immediately preceding turn used to produce its chapter summary.
    previous_revision: u32,
    starts_chapter: bool,
    turn_summary: String,
    chapter_summary: String,
}

#[derive(Serialize)]
struct Chapter<'a> {
    first_turn: u32,
    last_turn: u32,
    summary: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    turns: Option<Vec<Turn<'a>>>,
}

#[derive(Serialize)]
struct Turn<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    exchange_id: Option<&'a str>,
    turn: u32,
    summary: &'a str,
}

#[derive(Serialize)]
struct Reader<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<&'static str>,
    chapters: Vec<Chapter<'a>>,
    // The latest summarized turn appears either here or inside its expanded chapter.
    latest_turn: Option<Turn<'a>>,
    pending_from: Option<u32>,
}

fn valid_summary(text: &str, limit: usize) -> bool {
    !text.trim().is_empty() && text.chars().take(limit + 1).count() <= limit && !text.chars().any(char::is_control)
}

impl Lane {
    fn project(&mut self, expand: Option<u32>) -> Result<Reader<'_>> {
        self.digests.sort_unstable_by_key(|d| (d.turn, d.revision));
        let mut chapters: Vec<Chapter<'_>> = Vec::new();
        let mut latest_turn = None;
        let mut through = 0_u32;
        let mut revision = 0;
        for versions in self.digests.chunk_by(|a, b| a.turn == b.turn) {
            let current = versions.last().expect("a group has a turn");
            if current.turn == 0 || current.turn > self.finished_turns {
                return value("A digest names a turn outside this lane");
            }
            for d in versions {
                if d.revision == 0 || (d.turn == 1) != (d.previous_revision == 0) || (d.turn == 1 && !d.starts_chapter) {
                    return value("Invalid chapter or revision at this turn");
                }
                if !valid_summary(&d.turn_summary, 512) || !valid_summary(&d.chapter_summary, 2048) {
                    return value("A summary is blank, too long, or contains control characters");
                }
            }
            if versions
                .windows(2)
                .any(|pair| pair[0].revision == pair[1].revision && pair[0] != pair[1])
            {
                return value("Conflicting digests have the same turn and revision");
            }
            if through.checked_add(1) != Some(current.turn) || current.previous_revision != revision {
                continue;
            }
            if current.starts_chapter {
                chapters.push(Chapter {
                    first_turn: current.turn,
                    last_turn: current.turn,
                    summary: &current.chapter_summary,
                    turns: (expand == Some(current.turn)).then(Vec::new),
                });
            }
            let chapter = chapters.last_mut().expect("the first turn opened a chapter");
            chapter.last_turn = current.turn;
            chapter.summary = &current.chapter_summary;
            let turn = Turn {
                exchange_id: current.exchange_id.as_deref(),
                turn: current.turn,
                summary: &current.turn_summary,
            };
            latest_turn = match &mut chapter.turns {
                Some(turns) => {
                    turns.push(turn);
                    None
                }
                None => Some(turn),
            };
            through = current.turn;
            revision = current.revision;
        }
        if expand.is_some_and(|first| !chapters.iter().any(|chapter| first == chapter.first_turn)) {
            return value("That chapter is unavailable");
        }
        let pending_from = (through < self.finished_turns).then(|| through + 1);
        Ok(Reader {
            source: None,
            chapters,
            latest_turn,
            pending_from,
        })
    }
}

fn parse(input: impl Read) -> Result<Lane> {
    let mut bytes = Vec::new();
    input.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES {
        return value("Chapter input exceeds 4 MiB");
    }
    serde_json::from_slice(&bytes).map_err(|_| Error::Value("Invalid chapter digest document".into()))
}

/// Read a JSON document describing one lane and write its chapter reader.
/// Input and output stay in memory. The caller supplies derived text it is
/// allowed to present. Error messages never include text from the document.
// spec[impl session.timeline.not-stored]
pub fn read(input: impl Read, mut out: impl Write, expand: Option<u32>) -> Result<()> {
    let mut lane = parse(input)?;
    if lane.digests.iter().any(|digest| digest.exchange_id.is_some()) {
        return value("Checking exchange IDs requires --from-session and --verify-digests");
    }
    let reader = lane.project(expand)?;
    serde_json::to_writer(&mut out, &reader)?;
    writeln!(out)?;
    Ok(())
}
