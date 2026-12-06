//! Disposable SQLite index (FTS5 full-text search + filters) over the memory
//! files. It is rebuilt whenever the files change, and can be deleted at any
//! time: `hippo reindex` or the next query rebuilds it.

use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};

use crate::hash::sha256_hex;
use crate::model::{Kind, Status, Tier};
use crate::store::{LoadError, Store};

const SCHEMA_VERSION: &str = "1";

/// How memories arriving by git are admitted (see [`crate::gitprov`]).
pub struct Admission<'a> {
    /// Changes when the policy or git HEAD changes, forcing a rebuild.
    pub salt: String,
    /// File name → reason for files held by the policy. Called only on rebuild.
    pub holds: &'a dyn Fn() -> Result<std::collections::HashMap<String, String>>,
}

impl Admission<'_> {
    pub fn none() -> Admission<'static> {
        Admission {
            salt: String::new(),
            holds: &|| Ok(Default::default()),
        }
    }
}

pub struct Index {
    conn: Connection,
}

#[derive(Debug, Clone, Default)]
pub struct Query {
    pub text: Option<String>,
    pub kinds: Vec<Kind>,
    pub statuses: Vec<Status>,
    pub max_tier: Option<Tier>,
    pub agent: Option<String>,
    pub limit: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub id: String,
    pub kind: Kind,
    pub status: Status,
    pub tier: Tier,
    pub reviewed: bool,
    pub created_at: String,
    pub agent: String,
    pub statement: String,
}

impl Index {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let conn = match Self::try_open(path) {
            Ok(c) => c,
            Err(_) => {
                // A corrupt index is just a cache: delete and start over.
                let _ = fs::remove_file(path);
                Self::try_open(path)?
            }
        };
        Ok(Self { conn })
    }

    fn try_open(path: &Path) -> Result<Connection> {
        let conn =
            Connection::open(path).with_context(|| format!("opening index {}", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
        )?;
        let version: Option<String> = conn
            .query_row("SELECT value FROM meta WHERE key='schema'", [], |r| {
                r.get(0)
            })
            .optional()?;
        if version.as_deref() != Some(SCHEMA_VERSION) {
            conn.execute_batch(
                "DROP TABLE IF EXISTS memories;
                 DROP TABLE IF EXISTS memories_fts;
                 DROP TABLE IF EXISTS errors;
                 CREATE TABLE memories (
                    id TEXT PRIMARY KEY, kind TEXT NOT NULL, status TEXT NOT NULL, tier TEXT NOT NULL,
                    reviewed INTEGER NOT NULL, visibility TEXT NOT NULL, created_at TEXT NOT NULL,
                    agent TEXT NOT NULL, session TEXT NOT NULL, statement TEXT NOT NULL,
                    rationale TEXT NOT NULL, tags TEXT NOT NULL, path TEXT NOT NULL);
                 CREATE INDEX memories_status ON memories(status, kind);
                 CREATE VIRTUAL TABLE memories_fts USING fts5(
                    id UNINDEXED, statement, rationale, tags, tokenize='porter unicode61');
                 CREATE TABLE errors (path TEXT NOT NULL, error TEXT NOT NULL);
                 DELETE FROM meta;",
            )?;
            conn.execute(
                "INSERT INTO meta(key, value) VALUES ('schema', ?1)",
                [SCHEMA_VERSION],
            )?;
        }
        Ok(conn)
    }

    /// Cheap fingerprint of the memory files: names, sizes and mtimes.
    fn fingerprint(store: &Store) -> Result<String> {
        let mut acc = String::new();
        for p in store.paths()? {
            let md = fs::metadata(&p)?;
            let mtime = md
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos());
            acc.push_str(&format!("{}|{}|{:?}\n", p.display(), md.len(), mtime));
        }
        Ok(sha256_hex(acc.as_bytes()))
    }

    /// Cheap signature: the generation marker bumped by every Hippocampus
    /// write, plus each memory directory's mtime and entry count. Catches our
    /// own writes and files added or removed by git without a stat per file.
    fn quick_signature(store: &Store) -> String {
        let mut acc = fs::read_to_string(store.generation_path()).unwrap_or_default();
        for dir in [&store.shared_dir, &store.private_dir] {
            let mtime = fs::metadata(dir)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos());
            let count = fs::read_dir(dir).map(|r| r.count()).unwrap_or(0);
            acc.push_str(&format!("|{mtime:?}:{count}"));
        }
        acc
    }

    fn meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM meta WHERE key=?1", [key], |r| r.get(0))
            .optional()?)
    }

    fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES (?1, ?2)",
            [key, value],
        )?;
        Ok(())
    }

    /// Rebuild if the files changed since the last build. Returns the load
    /// errors recorded at the last build.
    ///
    /// When the quick signature is unchanged, the full per-file fingerprint
    /// is skipped for up to `FULL_CHECK_SECS`; files edited in place by hand
    /// are therefore picked up within that window (or by `hippo reindex`).
    pub fn sync(&mut self, store: &Store, adm: &Admission) -> Result<Vec<LoadError>> {
        const FULL_CHECK_SECS: i64 = 30;
        let quick = format!("{}#{}", Self::quick_signature(store), adm.salt);
        let now = chrono::Utc::now().timestamp();
        let checked_at: i64 = self
            .meta("full_checked_at")?
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        if self.meta("quick")?.as_deref() == Some(quick.as_str())
            && (0..FULL_CHECK_SECS).contains(&(now - checked_at))
        {
            return self.errors();
        }
        let fp = format!("{}#{}", Self::fingerprint(store)?, adm.salt);
        if self.meta("fingerprint")?.as_deref() != Some(fp.as_str()) {
            self.rebuild_with(store, &fp, adm)?;
        }
        self.set_meta("quick", &quick)?;
        self.set_meta("full_checked_at", &now.to_string())?;
        self.errors()
    }

    pub fn rebuild(&mut self, store: &Store, adm: &Admission) -> Result<Vec<LoadError>> {
        let fp = format!("{}#{}", Self::fingerprint(store)?, adm.salt);
        self.rebuild_with(store, &fp, adm)?;
        self.errors()
    }

    fn rebuild_with(&mut self, store: &Store, fp: &str, adm: &Admission) -> Result<()> {
        let (mut loaded, errors) = store.load_all()?;
        let holds = (adm.holds)()?;
        for l in &mut loaded {
            if let Some(reason) = l
                .path
                .file_name()
                .and_then(|n| holds.get(&*n.to_string_lossy()))
            {
                crate::gitprov::apply_hold(&mut l.memory, reason);
            }
        }
        let tx = self.conn.transaction()?;
        tx.execute_batch("DELETE FROM memories; DELETE FROM memories_fts; DELETE FROM errors;")?;
        {
            let mut ins = tx.prepare(
                "INSERT INTO memories (id, kind, status, tier, reviewed, visibility, created_at, agent, session,
                                       statement, rationale, tags, path)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            )?;
            let mut fts = tx.prepare(
                "INSERT INTO memories_fts (id, statement, rationale, tags) VALUES (?1, ?2, ?3, ?4)",
            )?;
            for l in &loaded {
                let m = &l.memory.meta;
                let tags = m.tags.join(" ");
                ins.execute(params![
                    m.id,
                    m.kind.as_str(),
                    m.status.as_str(),
                    m.tier.as_str(),
                    m.reviewed,
                    format!("{:?}", m.visibility).to_lowercase(),
                    m.created_at,
                    m.created_by.agent,
                    m.created_by.session,
                    l.memory.statement,
                    l.memory.rationale,
                    tags,
                    l.path.display().to_string(),
                ])?;
                fts.execute(params![m.id, l.memory.statement, l.memory.rationale, tags])?;
            }
            let mut err = tx.prepare("INSERT INTO errors (path, error) VALUES (?1, ?2)")?;
            for e in &errors {
                err.execute(params![e.path.display().to_string(), e.error])?;
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES ('fingerprint', ?1)",
            [fp],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn errors(&self) -> Result<Vec<LoadError>> {
        let mut stmt = self
            .conn
            .prepare("SELECT path, error FROM errors ORDER BY path")?;
        let rows = stmt.query_map([], |r| {
            Ok(LoadError {
                path: r.get::<_, String>(0)?.into(),
                error: r.get(1)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn search(&self, q: &Query) -> Result<Vec<Hit>> {
        let mut sql = String::from(
            "SELECT m.id, m.kind, m.status, m.tier, m.reviewed, m.created_at, m.agent, m.statement FROM memories m",
        );
        let mut clauses: Vec<String> = Vec::new();
        let mut args: Vec<String> = Vec::new();
        let fts = q.text.as_deref().map(fts_query).filter(|s| !s.is_empty());
        if let Some(f) = &fts {
            sql.push_str(" JOIN memories_fts f ON f.id = m.id");
            args.push(f.clone());
            clauses.push(format!("memories_fts MATCH ?{}", args.len()));
        }
        if !q.kinds.is_empty() {
            let list: Vec<String> = q
                .kinds
                .iter()
                .map(|k| format!("'{}'", k.as_str()))
                .collect();
            clauses.push(format!("m.kind IN ({})", list.join(",")));
        }
        if !q.statuses.is_empty() {
            let list: Vec<String> = q
                .statuses
                .iter()
                .map(|s| format!("'{}'", s.as_str()))
                .collect();
            clauses.push(format!("m.status IN ({})", list.join(",")));
        }
        if let Some(t) = q.max_tier {
            clauses.push(format!("m.tier <= '{}'", t.as_str()));
        }
        if let Some(a) = &q.agent {
            args.push(a.clone());
            clauses.push(format!("m.agent = ?{}", args.len()));
        }
        if !clauses.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&clauses.join(" AND "));
        }
        if fts.is_some() {
            sql.push_str(" ORDER BY bm25(memories_fts), m.created_at DESC");
        } else {
            sql.push_str(" ORDER BY m.created_at DESC, m.id DESC");
        }
        let limit = if q.limit == 0 { 20 } else { q.limit };
        sql.push_str(&format!(" LIMIT {limit}"));

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(args.iter()), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, bool>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, kind, status, tier, reviewed, created_at, agent, statement) = row?;
            out.push(Hit {
                id,
                kind: kind.parse()?,
                status: status.parse()?,
                tier: tier.parse()?,
                reviewed,
                created_at,
                agent,
                statement,
            });
        }
        Ok(out)
    }
}

/// Turn free text into a safe FTS5 query: each word quoted, OR-ed together,
/// so user input can never be parsed as FTS syntax.
fn fts_query(text: &str) -> String {
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
        .map(|w| format!("\"{w}\""))
        .collect::<Vec<_>>()
        .join(" OR ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fts_query_is_quoted() {
        assert_eq!(
            fts_query("pnpm NEAR(npm) \"x"),
            "\"pnpm\" OR \"NEAR\" OR \"npm\" OR \"x\""
        );
        assert_eq!(fts_query("  -- "), "");
    }
}
