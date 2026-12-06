//! Append-only, hash-chained event ledger. One JSONL file per writer
//! (`<actor>-<machine>.jsonl`) so concurrent writers on different machines
//! never touch the same file and git merges stay conflict-free.
//!
//! Each line's `hash` is SHA-256 over the previous line's hash and the
//! canonical JSON of the line's body; `hippo audit verify` recomputes it.

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::hash::sha256_hex;

pub const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    Remember,
    Approve,
    Reject,
    Retract,
    Supersede,
    Forget,
    Taint,
    PolicyChange,
}

/// The hashed part of an event. Field order is fixed, which keeps the
/// serialized form canonical.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventBody {
    pub seq: u64,
    pub ts: String,
    pub actor: String,
    pub op: Op,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<serde_json::Value>,
    pub prev_hash: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    #[serde(flatten)]
    pub body: EventBody,
    pub hash: String,
}

/// What a caller supplies; sequence numbers and hashes are filled in here.
#[derive(Debug, Clone, Default)]
pub struct NewEvent {
    pub actor: String,
    pub op: Option<Op>,
    pub memory_id: Option<String>,
    pub content_hash: Option<String>,
    pub detail: Option<serde_json::Value>,
}

impl NewEvent {
    pub fn new(actor: impl Into<String>, op: Op) -> Self {
        Self {
            actor: actor.into(),
            op: Some(op),
            ..Default::default()
        }
    }
    pub fn memory(mut self, id: impl Into<String>, content_hash: Option<String>) -> Self {
        self.memory_id = Some(id.into());
        self.content_hash = content_hash;
        self
    }
    pub fn detail(mut self, v: serde_json::Value) -> Self {
        self.detail = Some(v);
        self
    }
}

fn body_hash(body: &EventBody) -> Result<String> {
    let json = serde_json::to_string(body)?;
    Ok(sha256_hex(
        format!("{}\n{}", body.prev_hash, json).as_bytes(),
    ))
}

pub struct Ledger {
    dir: PathBuf,
}

impl Ledger {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn path_for(&self, writer: &str) -> PathBuf {
        self.dir.join(format!("{writer}.jsonl"))
    }

    /// Append one event to `writer`'s chain. Holds an exclusive file lock for
    /// the read-last-line/append sequence so concurrent processes on the same
    /// machine cannot fork the chain.
    pub fn append(&self, writer: &str, ev: NewEvent) -> Result<Event> {
        fs::create_dir_all(&self.dir)?;
        let path = self.path_for(writer);
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("opening ledger {}", path.display()))?;
        file.lock().context("locking ledger")?;

        // Read through the locked handle (Windows locks are mandatory).
        let mut existing = String::new();
        file.seek(SeekFrom::Start(0))?;
        file.read_to_string(&mut existing)?;
        let last = last_event(&existing, &path)?;
        let (seq, prev_hash) = match last {
            Some(e) => (e.body.seq + 1, e.hash),
            None => (1, GENESIS.to_string()),
        };
        let body = EventBody {
            seq,
            ts: crate::model::now(),
            actor: ev.actor,
            op: ev.op.expect("event op"),
            memory_id: ev.memory_id,
            content_hash: ev.content_hash,
            detail: ev.detail,
            prev_hash,
        };
        let hash = body_hash(&body)?;
        let event = Event { body, hash };
        let mut line = serde_json::to_string(&event)?;
        line.push('\n');
        file.write_all(line.as_bytes())?;
        file.sync_data().ok();
        file.unlock().ok();
        Ok(event)
    }

    pub fn writers(&self) -> Result<Vec<String>> {
        let mut out = Vec::new();
        if !self.dir.exists() {
            return Ok(out);
        }
        for entry in fs::read_dir(&self.dir)? {
            let p = entry?.path();
            if p.extension().is_some_and(|e| e == "jsonl")
                && let Some(stem) = p.file_stem().and_then(|s| s.to_str())
            {
                out.push(stem.to_string());
            }
        }
        out.sort();
        Ok(out)
    }

    /// Every event from every writer, ordered by timestamp.
    pub fn all_events(&self) -> Result<Vec<(String, Event)>> {
        let mut out = Vec::new();
        for w in self.writers()? {
            for line in read_lines(&self.path_for(&w))? {
                if let Ok(e) = serde_json::from_str::<Event>(&line) {
                    out.push((w.clone(), e));
                }
            }
        }
        out.sort_by(|a, b| a.1.body.ts.cmp(&b.1.body.ts));
        Ok(out)
    }

    pub fn events_for_memory(&self, id: &str) -> Result<Vec<(String, Event)>> {
        Ok(self
            .all_events()?
            .into_iter()
            .filter(|(_, e)| e.body.memory_id.as_deref() == Some(id))
            .collect())
    }

    /// Verify every writer's chain.
    pub fn verify(&self) -> Result<Vec<ChainReport>> {
        self.writers()?
            .into_iter()
            .map(|w| self.verify_writer(&w))
            .collect()
    }

    pub fn verify_writer(&self, writer: &str) -> Result<ChainReport> {
        let lines = read_lines(&self.path_for(writer))?;
        verify_lines(writer, &lines)
    }
}

/// Verify a ledger file's content (used by `hippo ci` on committed blobs).
pub fn verify_text(writer: &str, text: &str) -> Result<ChainReport> {
    let lines: Vec<String> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(String::from)
        .collect();
    verify_lines(writer, &lines)
}

fn verify_lines(writer: &str, lines: &[String]) -> Result<ChainReport> {
    let mut report = ChainReport {
        writer: writer.to_string(),
        events: lines.len(),
        problems: vec![],
    };
    let mut prev = GENESIS.to_string();
    let mut expected_seq = 1;
    for (i, line) in lines.iter().enumerate() {
        let lineno = i + 1;
        let ev: Event = match serde_json::from_str(line) {
            Ok(e) => e,
            Err(e) => {
                report
                    .problems
                    .push(format!("line {lineno}: unparseable ({e})"));
                // The chain cannot continue past an unparseable line.
                break;
            }
        };
        if ev.body.seq != expected_seq {
            report.problems.push(format!(
                "line {lineno}: seq {} (expected {expected_seq})",
                ev.body.seq
            ));
        }
        if ev.body.prev_hash != prev {
            report.problems.push(format!(
                "line {lineno}: prev_hash does not match the previous line"
            ));
        }
        let computed = body_hash(&ev.body)?;
        if computed != ev.hash {
            report
                .problems
                .push(format!("line {lineno}: hash mismatch (event was edited)"));
        }
        prev = ev.hash.clone();
        expected_seq = ev.body.seq + 1;
    }
    Ok(report)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainReport {
    pub writer: String,
    pub events: usize,
    pub problems: Vec<String>,
}

impl ChainReport {
    pub fn ok(&self) -> bool {
        self.problems.is_empty()
    }
}

fn read_lines(path: &Path) -> Result<Vec<String>> {
    if !path.exists() {
        return Ok(vec![]);
    }
    let f = File::open(path)?;
    let mut out = Vec::new();
    for line in BufReader::new(f).lines() {
        let line = line?;
        if !line.trim().is_empty() {
            out.push(line);
        }
    }
    Ok(out)
}

fn last_event(text: &str, path: &Path) -> Result<Option<Event>> {
    match text.lines().rev().find(|l| !l.trim().is_empty()) {
        None => Ok(None),
        Some(l) => match serde_json::from_str(l) {
            Ok(e) => Ok(Some(e)),
            Err(e) => bail!(
                "ledger {} ends with an unparseable line: {e}",
                path.display()
            ),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn append_and_verify() {
        let dir = tempfile::tempdir().unwrap();
        let l = Ledger::new(dir.path());
        for i in 0..5 {
            l.append(
                "codex-m1",
                NewEvent::new("codex:s1", Op::Remember).memory(format!("id{i}"), Some("h".into())),
            )
            .unwrap();
        }
        l.append(
            "human-m1",
            NewEvent::new("human:n", Op::Approve).memory("id1", None),
        )
        .unwrap();
        let reports = l.verify().unwrap();
        assert_eq!(reports.len(), 2);
        assert!(reports.iter().all(|r| r.ok()), "{reports:?}");
        assert_eq!(reports.iter().map(|r| r.events).sum::<usize>(), 6);
        assert_eq!(l.events_for_memory("id1").unwrap().len(), 2);
    }

    #[test]
    fn detects_edit_deletion_and_reorder() {
        let dir = tempfile::tempdir().unwrap();
        let l = Ledger::new(dir.path());
        for i in 0..4 {
            l.append(
                "w",
                NewEvent::new("a", Op::Remember)
                    .memory(format!("id{i}"), None)
                    .detail(json!({"i": i})),
            )
            .unwrap();
        }
        let path = l.path_for("w");
        let original = fs::read_to_string(&path).unwrap();

        // Edit a past event's content.
        fs::write(
            &path,
            original.replacen("\"op\":\"remember\"", "\"op\":\"approve\"", 1),
        )
        .unwrap();
        assert!(!l.verify_writer("w").unwrap().ok());

        // Delete a middle line.
        let lines: Vec<&str> = original.lines().collect();
        let without: String = [lines[0], lines[2], lines[3]]
            .iter()
            .map(|l| format!("{l}\n"))
            .collect();
        fs::write(&path, without).unwrap();
        assert!(!l.verify_writer("w").unwrap().ok());

        // Swap two lines.
        let swapped: String = [lines[1], lines[0], lines[2], lines[3]]
            .iter()
            .map(|l| format!("{l}\n"))
            .collect();
        fs::write(&path, swapped).unwrap();
        assert!(!l.verify_writer("w").unwrap().ok());

        fs::write(&path, &original).unwrap();
        assert!(l.verify_writer("w").unwrap().ok());
    }
}
