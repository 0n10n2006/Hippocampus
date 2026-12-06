//! The workspace engine. Every write to memory goes through here, after the
//! trust engine has decided its tier and status; nothing else writes memory
//! files.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::json;

use crate::config::Config;
use crate::gitprov::GitPolicy;
use crate::index::{Admission, Hit, Index, Query};
use crate::ledger::{ChainReport, Event, Ledger, NewEvent, Op};
use crate::model::{
    Creator, FORMAT_VERSION, Kind, Memory, Meta, Source, SourceType, Status, Tier, Visibility,
    new_id, now, slugify,
};
use crate::store::{LoadError, Store, write_atomic};
use crate::trust::{self, Actor, SessionState, TaintEvent};

pub const DIR_NAME: &str = ".hippocampus";

pub struct Hippo {
    pub root: PathBuf,
    pub dir: PathBuf,
    pub config: Config,
    pub store: Store,
    pub ledger: Ledger,
    machine: String,
}

#[derive(Debug, Clone)]
pub struct RememberInput {
    pub kind: Kind,
    pub statement: String,
    pub rationale: String,
    pub sources: Vec<Source>,
    pub scope: Vec<String>,
    pub tags: Vec<String>,
    pub supersedes: Vec<String>,
    pub visibility: Visibility,
}

impl RememberInput {
    pub fn new(kind: Kind, statement: impl Into<String>) -> Self {
        Self {
            kind,
            statement: statement.into(),
            rationale: String::new(),
            sources: vec![],
            scope: vec![],
            tags: vec![],
            supersedes: vec![],
            visibility: Visibility::Shared,
        }
    }
    pub fn source(mut self, s: Source) -> Self {
        self.sources.push(s);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForgetTarget {
    Id(String),
    Source(String),
    Tag(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForgetPlan {
    /// Memories that will be deleted (tombstoned in the ledger).
    pub forget: Vec<String>,
    /// Memories that survive on independent support, with what is removed.
    pub trimmed: Vec<(String, Vec<String>)>,
}

#[derive(Debug)]
pub struct MigrateReport {
    pub total: usize,
    pub upgraded: Vec<(PathBuf, u32)>,
    pub errors: Vec<LoadError>,
}

#[derive(Debug, Clone)]
pub struct Lineage {
    pub memory: Memory,
    /// Parent memories, recursively: (depth, memory or missing id).
    pub ancestors: Vec<(usize, Result<Memory, String>)>,
    /// Memories that cite this one.
    pub derived_by: Vec<Memory>,
    pub events: Vec<(String, Event)>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Handoff {
    pub branch: String,
    pub goal: String,
    #[serde(default)]
    pub plan: String,
    #[serde(default)]
    pub done: Vec<String>,
    #[serde(default)]
    pub tried_failed: Vec<String>,
    #[serde(default)]
    pub next_steps: Vec<String>,
    #[serde(default)]
    pub open_questions: Vec<String>,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub agent: String,
    #[serde(default)]
    pub session: String,
    #[serde(default)]
    pub saved_at: String,
    #[serde(default)]
    pub saved_unix: i64,
}

impl Hippo {
    // ----------------------------------------------------------------- setup

    /// Find `.hippocampus/` in `start` or any parent.
    pub fn discover(start: &Path) -> Result<Self> {
        let start = simplify(start.canonicalize().unwrap_or_else(|_| start.to_path_buf()));
        for dir in start.ancestors() {
            if dir.join(DIR_NAME).is_dir() {
                return Self::open(dir);
            }
        }
        bail!(
            "no {DIR_NAME}/ found in {} or its parents; run `hippo init` first",
            start.display()
        )
    }

    pub fn open(root: &Path) -> Result<Self> {
        let root = root.to_path_buf();
        let dir = root.join(DIR_NAME);
        if !dir.is_dir() {
            bail!("{} does not exist; run `hippo init`", dir.display());
        }
        let config = Config::load(&dir.join("config.toml"))?;
        let store = Store::new(dir.join("memories"), dir.join(".local/private"));
        let ledger = Ledger::new(dir.join("ledger"));
        let machine = machine_id(&dir.join(".local"))?;
        Ok(Self {
            root,
            dir,
            config,
            store,
            ledger,
            machine,
        })
    }

    /// Create `.hippocampus/` in `root`. Idempotent.
    pub fn init(root: &Path) -> Result<Self> {
        let dir = root.join(DIR_NAME);
        for sub in [
            "memories",
            "ledger",
            ".local/handoffs",
            ".local/sessions",
            ".local/private",
        ] {
            fs::create_dir_all(dir.join(sub))?;
        }
        let cfg = dir.join("config.toml");
        if !cfg.exists() {
            Config::default().save(&cfg)?;
        }
        let gi = dir.join(".gitignore");
        if !gi.exists() {
            write_atomic(&gi, b"# Local index, sessions, handoffs and private memories never leave this machine.\n.local/\n")?;
        }
        for keep in ["memories/.gitkeep", "ledger/.gitkeep"] {
            let p = dir.join(keep);
            if !p.exists() {
                fs::write(p, b"")?;
            }
        }
        Self::open(root)
    }

    pub fn local_dir(&self) -> PathBuf {
        self.dir.join(".local")
    }

    pub fn save_config(&mut self) -> Result<()> {
        self.config.save(&self.dir.join("config.toml"))
    }

    pub fn set_git_trust(&mut self, actor: &Actor, policy: crate::config::GitTrust) -> Result<()> {
        let old = self.config.git_trust;
        self.config.git_trust = policy;
        self.save_config()?;
        self.log(
            actor,
            NewEvent::new(actor.display(), Op::PolicyChange)
                .detail(json!({"git_trust": {"from": old.as_str(), "to": policy.as_str()}})),
        )?;
        Ok(())
    }

    /// Ledger file name for an actor on this machine.
    fn writer_id(&self, actor: &Actor) -> String {
        let name = match actor {
            Actor::Human(n) => format!("human-{}", slugify(n, 24)),
            Actor::Agent { agent, .. } => slugify(agent, 24),
        };
        let name = if name.is_empty() || name == "human-" {
            "unknown".to_string()
        } else {
            name
        };
        format!("{name}-{}", self.machine)
    }

    fn log(&self, actor: &Actor, ev: NewEvent) -> Result<Event> {
        self.ledger.append(&self.writer_id(actor), ev)
    }

    // ----------------------------------------------------------------- index

    fn git_policy(&self) -> GitPolicy {
        GitPolicy::new(&self.root, self.config.git_trust)
    }

    pub fn index(&self) -> Result<Index> {
        let mut idx = Index::open(&self.local_dir().join("index.sqlite"))?;
        let policy = self.git_policy();
        let holds = || policy.holds(&self.store.shared_dir);
        idx.sync(
            &self.store,
            &Admission {
                salt: policy.salt(),
                holds: &holds,
            },
        )?;
        Ok(idx)
    }

    pub fn reindex(&self) -> Result<Vec<LoadError>> {
        let mut idx = Index::open(&self.local_dir().join("index.sqlite"))?;
        let policy = self.git_policy();
        let holds = || policy.holds(&self.store.shared_dir);
        idx.rebuild(
            &self.store,
            &Admission {
                salt: policy.salt(),
                holds: &holds,
            },
        )
    }

    /// Memory files held by the git trust policy: file name → reason.
    pub fn holds(&self) -> Result<HashMap<String, String>> {
        self.git_policy().holds(&self.store.shared_dir)
    }

    /// Every memory as agents see it: git trust holds applied.
    pub fn load_effective(&self) -> Result<Vec<Memory>> {
        let (loaded, _) = self.store.load_all()?;
        let holds = self.holds()?;
        Ok(loaded
            .into_iter()
            .map(|l| {
                let mut m = l.memory;
                if let Some(r) = l
                    .path
                    .file_name()
                    .and_then(|n| holds.get(&*n.to_string_lossy()))
                {
                    crate::gitprov::apply_hold(&mut m, r);
                }
                m
            })
            .collect())
    }

    /// One memory as agents see it, and whether git trust holds it.
    pub fn get_effective(&self, id: &str) -> Result<(Memory, Option<String>)> {
        let id = self.resolve_id(id)?;
        let path = self
            .store
            .find_path(&id)?
            .ok_or_else(|| anyhow!("no memory with id {id}"))?;
        let mut m = self.store.get(&id)?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let hold = self.holds()?.remove(&name);
        if let Some(r) = &hold {
            crate::gitprov::apply_hold(&mut m, r);
        }
        Ok((m, hold))
    }

    pub fn search(&self, q: &Query) -> Result<Vec<Hit>> {
        self.index()?.search(q)
    }

    pub fn get(&self, id: &str) -> Result<Memory> {
        self.store.get(&self.resolve_id(id)?)
    }

    /// Accept a unique id prefix, as `git` does for commits.
    pub fn resolve_id(&self, prefix: &str) -> Result<String> {
        let prefix = prefix.trim().to_ascii_uppercase();
        if prefix.len() < 4 {
            bail!("memory id `{prefix}` is too short; give at least 4 characters");
        }
        let mut matches: Vec<String> = self
            .store
            .paths()?
            .iter()
            .filter_map(|p| {
                p.file_stem()?
                    .to_str()
                    .map(|s| s.split('-').next().unwrap_or(s).to_string())
            })
            .filter(|id| id.starts_with(&prefix))
            .collect();
        matches.dedup();
        match matches.len() {
            0 => bail!("no memory with id {prefix}"),
            1 => Ok(matches.remove(0)),
            n => bail!("id prefix {prefix} is ambiguous ({n} memories)"),
        }
    }

    // -------------------------------------------------------------- sessions

    fn session_path(&self, session: &str) -> Result<PathBuf> {
        let clean: String = session
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if clean.is_empty() {
            bail!("invalid session id `{session}`");
        }
        Ok(self
            .local_dir()
            .join("sessions")
            .join(format!("{clean}.json")))
    }

    pub fn session(&self, session: &str) -> Result<Option<SessionState>> {
        let p = self.session_path(session)?;
        if !p.exists() {
            return Ok(None);
        }
        let text = fs::read_to_string(&p)?;
        Ok(Some(
            serde_json::from_str(&text).with_context(|| format!("parsing {}", p.display()))?,
        ))
    }

    fn put_session(&self, s: &SessionState) -> Result<()> {
        write_atomic(
            &self.session_path(&s.session)?,
            serde_json::to_string_pretty(s)?.as_bytes(),
        )
    }

    fn load_or_new_session(&self, agent: &str, session: &str) -> Result<SessionState> {
        let now = unix_now();
        Ok(self.session(session)?.unwrap_or_else(|| SessionState {
            session: session.to_string(),
            agent: agent.to_string(),
            first_seen: now,
            ..Default::default()
        }))
    }

    /// Record activity for a session. `hooked` means the event came from an
    /// agent hook, so taint tracking is in effect for it.
    pub fn touch_session(&self, agent: &str, session: &str, hooked: bool) -> Result<SessionState> {
        let mut s = self.load_or_new_session(agent, session)?;
        s.hooks_seen |= hooked;
        s.last_seen = unix_now();
        self.put_session(&s)?;
        Ok(s)
    }

    /// Record that a hook observed this session (taint tracking is live).
    pub fn session_seen(&self, agent: &str, session: &str) -> Result<SessionState> {
        self.touch_session(agent, session, true)
    }

    pub fn count_tool_call(&self, s: &SessionState) -> Result<()> {
        let mut s = self.session(&s.session)?.unwrap_or_else(|| s.clone());
        s.tool_calls = s.tool_calls.saturating_add(1);
        self.put_session(&s)
    }

    pub fn mark_stop_nudged(&self, s: &SessionState) -> Result<()> {
        let mut s = s.clone();
        s.stop_nudged = true;
        self.put_session(&s)
    }

    /// Mark a session as having ingested external content.
    pub fn taint(
        &self,
        agent: &str,
        session: &str,
        reference: &str,
        via: &str,
        from_hook: bool,
    ) -> Result<SessionState> {
        let mut s = self.load_or_new_session(agent, session)?;
        s.hooks_seen |= from_hook;
        s.last_seen = unix_now();
        let first_for_ref = !s.taint.iter().any(|t| t.reference == reference);
        s.taint.push(TaintEvent {
            ts: now(),
            at: s.last_seen,
            reference: reference.to_string(),
            via: via.to_string(),
        });
        // Keep the state file bounded.
        if s.taint.len() > 200 {
            s.taint.drain(..s.taint.len() - 200);
        }
        self.put_session(&s)?;
        if first_for_ref {
            let actor = Actor::Agent {
                agent: agent.to_string(),
                session: session.to_string(),
            };
            self.log(
                &actor,
                NewEvent::new(actor.display(), Op::Taint)
                    .detail(json!({"ref": reference, "via": via})),
            )?;
        }
        Ok(s)
    }

    /// The trust view for an MCP server process serving `agent`.
    ///
    /// Hooks know the agent's session id but the MCP server does not, so the
    /// server cannot pick out its own session. Instead it merges every
    /// session of the same agent active since `since` (unix seconds): taint
    /// from any of them applies. This can over-taint when two sessions of one
    /// agent run at once, which costs a review, but it never under-taints.
    pub fn agent_view(&self, agent: &str, own_session: &str, since: i64) -> Result<SessionState> {
        let mut view = SessionState {
            session: own_session.to_string(),
            agent: agent.to_string(),
            ..Default::default()
        };
        let dir = self.local_dir().join("sessions");
        if !dir.exists() {
            return Ok(view);
        }
        for entry in fs::read_dir(&dir)? {
            let p = entry?.path();
            if p.extension().is_none_or(|e| e != "json") {
                continue;
            }
            let Ok(text) = fs::read_to_string(&p) else {
                continue;
            };
            let Ok(s) = serde_json::from_str::<SessionState>(&text) else {
                continue;
            };
            if s.agent != agent || (s.last_seen < since && s.session != own_session) {
                continue;
            }
            view.hooks_seen |= s.hooks_seen;
            view.taint.extend(s.taint);
        }
        view.taint.sort_by_key(|t| t.at);
        Ok(view)
    }

    // -------------------------------------------------------------- remember

    pub fn remember(&self, actor: &Actor, input: RememberInput) -> Result<Memory> {
        let session = match actor {
            Actor::Agent { session, .. } => self.session(session)?,
            Actor::Human(_) => None,
        };
        self.remember_in(actor, input, session.as_ref())
    }

    /// Remember with an explicit session view (used by the MCP server).
    pub fn remember_in(
        &self,
        actor: &Actor,
        input: RememberInput,
        session: Option<&SessionState>,
    ) -> Result<Memory> {
        let statement = input.statement.trim().to_string();
        if statement.is_empty() {
            bail!("statement must not be empty");
        }
        if statement.len() > 4000 {
            bail!(
                "statement is too long ({} bytes, max 4000); keep memories atomic",
                statement.len()
            );
        }

        // Split memory sources into lineage; resolve every source's tier.
        let mut sources = Vec::new();
        let mut derived_from = Vec::new();
        let mut tiers = Vec::new();
        let lookup = |id: &str| -> Option<Tier> {
            let id = self.resolve_id(id).ok()?;
            self.store.get(&id).ok().map(|m| m.meta.tier)
        };
        for s in input.sources {
            tiers.push(trust::source_tier(&s, actor, &self.root, &lookup)?);
            if s.kind == SourceType::Memory {
                derived_from.push(self.resolve_id(&s.reference)?);
            } else {
                sources.push(s);
            }
        }
        if actor.is_human()
            && sources.iter().all(|s| s.kind != SourceType::Human)
            && let Actor::Human(name) = actor
        {
            sources.insert(0, Source::new(SourceType::Human, format!("git:{name}")));
        }

        let decision = trust::decide(
            input.kind,
            &tiers,
            actor,
            session,
            self.config.trust_policy(),
        );

        let mut notes = decision.notes;
        let secrets = crate::secrets::detect(&format!("{statement}\n{}", input.rationale));
        if !secrets.is_empty() {
            notes.push(format!(
                "warning: possible secret ({}); retract it or make it private, and rotate the secret if it was committed",
                secrets.join(", ")
            ));
        }

        let mut supersedes = Vec::new();
        for id in &input.supersedes {
            supersedes.push(self.resolve_id(id)?);
        }

        let (agent, session_id) = match actor {
            Actor::Human(name) => (format!("human:{name}"), String::new()),
            Actor::Agent { agent, session } => (agent.clone(), session.clone()),
        };
        let memory = Memory {
            meta: Meta {
                id: new_id(),
                format: FORMAT_VERSION,
                kind: input.kind,
                status: decision.status,
                tier: decision.tier,
                reviewed: decision.reviewed,
                visibility: input.visibility,
                scope: if input.scope.is_empty() {
                    vec!["**/*".into()]
                } else {
                    input.scope
                },
                tags: input.tags,
                created_at: now(),
                created_by: Creator {
                    agent,
                    session: session_id,
                },
                sources,
                derived_from,
                supersedes,
                notes,
            },
            statement,
            rationale: input.rationale.trim().to_string(),
        };

        self.store.put(&memory)?;
        self.log(
            actor,
            NewEvent::new(actor.display(), Op::Remember)
                .memory(memory.id(), Some(memory.content_hash()))
                .detail(json!({
                    "kind": memory.meta.kind,
                    "tier": memory.meta.tier,
                    "status": memory.meta.status,
                })),
        )?;
        if memory.meta.status == Status::Active {
            self.apply_supersessions(actor, &memory)?;
        }
        Ok(memory)
    }

    /// Whether `actor` may retire (retract or supersede) `m`.
    fn may_retire(actor: &Actor, m: &Memory) -> bool {
        match actor {
            Actor::Human(_) => true,
            Actor::Agent { agent, .. } => !m.meta.reviewed && m.meta.created_by.agent == *agent,
        }
    }

    /// Retire the memories an active memory supersedes. An agent may only
    /// supersede its own unreviewed memories; anything else waits until a
    /// person approves the new memory (otherwise "supersedes" would be a way
    /// around review).
    fn apply_supersessions(&self, actor: &Actor, new: &Memory) -> Result<()> {
        for old_id in &new.meta.supersedes {
            let Ok(mut old) = self.store.get(old_id) else {
                continue;
            };
            if !old.meta.status.is_live() || old.meta.status == Status::Superseded {
                continue;
            }
            if !Self::may_retire(actor, &old) {
                continue;
            }
            old.meta.status = Status::Superseded;
            old.meta
                .notes
                .push(format!("superseded by {} ({})", new.id(), actor.display()));
            self.store.put(&old)?;
            self.log(
                actor,
                NewEvent::new(actor.display(), Op::Supersede)
                    .memory(old.id(), Some(old.content_hash()))
                    .detail(json!({"by": new.id()})),
            )?;
        }
        Ok(())
    }

    // ---------------------------------------------------------------- review

    /// Human approval: the memory becomes active, reviewed and T0.
    pub fn approve(&self, actor: &Actor, id: &str) -> Result<Memory> {
        if !actor.is_human() {
            bail!("only a person can approve memories");
        }
        let (effective, hold) = self.get_effective(id)?;
        match effective.meta.status {
            Status::Pending | Status::Quarantined => {}
            Status::Active if !effective.meta.reviewed => {}
            Status::Active => bail!("{} is already active and reviewed", effective.id()),
            s => bail!("{} is {s}; it cannot be approved", effective.id()),
        }
        let before = (effective.meta.status, effective.meta.tier);
        // Rewrite the file as stored, not the held view: approving makes the
        // content local, which the git trust policy trusts.
        let mut m = self.store.get(effective.id())?;
        if let Some(r) = hold {
            m.meta.notes.push(format!("accepted from git ({r})"));
        }
        m.meta.status = Status::Active;
        m.meta.tier = Tier::T0;
        m.meta.reviewed = true;
        m.meta.notes.push(format!(
            "approved by {} (was {} {})",
            actor.display(),
            before.1,
            before.0
        ));
        self.store.put(&m)?;
        self.log(
            actor,
            NewEvent::new(actor.display(), Op::Approve)
                .memory(m.id(), Some(m.content_hash()))
                .detail(json!({"from_status": before.0, "from_tier": before.1})),
        )?;
        self.apply_supersessions(actor, &m)?;
        Ok(m)
    }

    pub fn reject(&self, actor: &Actor, id: &str, reason: &str) -> Result<Memory> {
        if !actor.is_human() {
            bail!("only a person can reject memories; agents can retract their own");
        }
        let mut m = self.get(id)?;
        if !m.meta.status.is_live() {
            bail!("{} is already {}", m.id(), m.meta.status);
        }
        m.meta.status = Status::Retracted;
        m.meta
            .notes
            .push(format!("rejected by {}: {reason}", actor.display()));
        self.store.put(&m)?;
        self.log(
            actor,
            NewEvent::new(actor.display(), Op::Reject)
                .memory(m.id(), Some(m.content_hash()))
                .detail(json!({"reason": reason})),
        )?;
        Ok(m)
    }

    /// Withdraw a memory. Agents may retract only their own unreviewed memories.
    pub fn retract(&self, actor: &Actor, id: &str, reason: &str) -> Result<Memory> {
        let mut m = self.get(id)?;
        if !m.meta.status.is_live() {
            bail!("{} is already {}", m.id(), m.meta.status);
        }
        if !Self::may_retire(actor, &m) {
            bail!(
                "{} was reviewed by a person or written by another agent; retract it from `hippo tui` or `hippo review`",
                m.id()
            );
        }
        m.meta.status = Status::Retracted;
        m.meta
            .notes
            .push(format!("retracted by {}: {reason}", actor.display()));
        self.store.put(&m)?;
        self.log(
            actor,
            NewEvent::new(actor.display(), Op::Retract)
                .memory(m.id(), Some(m.content_hash()))
                .detail(json!({"reason": reason})),
        )?;
        Ok(m)
    }

    /// Items that need a person: pending, quarantined, and unreviewed
    /// directives (facts at T1/T2 are trusted context and need no review).
    pub fn inbox(&self) -> Result<Vec<Memory>> {
        let mut items: Vec<Memory> = self
            .load_effective()?
            .into_iter()
            .filter(|m| {
                matches!(m.meta.status, Status::Pending | Status::Quarantined)
                    || (m.meta.status == Status::Active
                        && !m.meta.reviewed
                        && m.meta.kind.is_directive())
            })
            .collect();
        items.sort_by(|a, b| b.meta.id.cmp(&a.meta.id));
        Ok(items)
    }

    // ------------------------------------------------------------------- why

    pub fn why(&self, id: &str) -> Result<Lineage> {
        let memory = self.get_effective(id)?.0;
        let (loaded, _) = self.store.load_all()?;
        let by_id: HashMap<String, Memory> = loaded
            .into_iter()
            .map(|l| (l.memory.meta.id.clone(), l.memory))
            .collect();

        let mut ancestors = Vec::new();
        let mut seen = BTreeSet::new();
        seen.insert(memory.meta.id.clone());
        let mut stack: Vec<(usize, String)> = memory
            .meta
            .derived_from
            .iter()
            .rev()
            .map(|p| (1, p.clone()))
            .collect();
        while let Some((depth, pid)) = stack.pop() {
            if !seen.insert(pid.clone()) {
                continue;
            }
            match by_id.get(&pid) {
                Some(p) => {
                    for gp in p.meta.derived_from.iter().rev() {
                        stack.push((depth + 1, gp.clone()));
                    }
                    ancestors.push((depth, Ok(p.clone())));
                }
                None => ancestors.push((depth, Err(pid))),
            }
        }
        let mut derived_by: Vec<Memory> = by_id
            .values()
            .filter(|m| m.meta.derived_from.contains(&memory.meta.id))
            .cloned()
            .collect();
        derived_by.sort_by(|a, b| a.meta.id.cmp(&b.meta.id));
        let events = self.ledger.events_for_memory(memory.id())?;
        Ok(Lineage {
            memory,
            ancestors,
            derived_by,
            events,
        })
    }

    // ---------------------------------------------------------------- forget

    pub fn forget_plan(&self, target: &ForgetTarget) -> Result<ForgetPlan> {
        let (loaded, _) = self.store.load_all()?;
        let mut mems: BTreeMap<String, Memory> = loaded
            .into_iter()
            .map(|l| (l.memory.meta.id.clone(), l.memory))
            .collect();
        let mut forget: BTreeSet<String> = BTreeSet::new();
        let mut removed: BTreeMap<String, Vec<String>> = BTreeMap::new();

        match target {
            ForgetTarget::Id(id) => {
                let id = self.resolve_id(id)?;
                forget.insert(id);
            }
            ForgetTarget::Tag(tag) => {
                forget.extend(
                    mems.values()
                        .filter(|m| m.meta.tags.iter().any(|t| t == tag))
                        .map(|m| m.meta.id.clone()),
                );
            }
            ForgetTarget::Source(key) => {
                for m in mems.values_mut() {
                    let before = m.meta.sources.len();
                    m.meta
                        .sources
                        .retain(|s| s.key() != *key && s.reference != *key);
                    if m.meta.sources.len() != before {
                        removed
                            .entry(m.meta.id.clone())
                            .or_default()
                            .push(key.clone());
                        if m.meta.sources.is_empty() && m.meta.derived_from.is_empty() {
                            forget.insert(m.meta.id.clone());
                        }
                    }
                }
            }
        }
        if forget.is_empty() && removed.is_empty() {
            bail!("nothing matches {target:?}");
        }

        // Cascade: memories derived from forgotten ones lose that parent; any
        // left with no support at all are forgotten too.
        loop {
            let mut changed = false;
            for m in mems.values_mut() {
                if forget.contains(&m.meta.id) {
                    continue;
                }
                let before = m.meta.derived_from.len();
                let dropped: Vec<String> = m
                    .meta
                    .derived_from
                    .iter()
                    .filter(|p| forget.contains(*p))
                    .cloned()
                    .collect();
                m.meta.derived_from.retain(|p| !forget.contains(p));
                if m.meta.derived_from.len() != before {
                    changed = true;
                    removed
                        .entry(m.meta.id.clone())
                        .or_default()
                        .extend(dropped.into_iter().map(|p| format!("memory:{p}")));
                    if m.meta.sources.is_empty() && m.meta.derived_from.is_empty() {
                        forget.insert(m.meta.id.clone());
                    }
                }
            }
            if !changed {
                break;
            }
        }

        let trimmed = removed
            .into_iter()
            .filter(|(id, _)| !forget.contains(id))
            .collect();
        Ok(ForgetPlan {
            forget: forget.into_iter().collect(),
            trimmed,
        })
    }

    pub fn forget(&self, actor: &Actor, target: &ForgetTarget) -> Result<ForgetPlan> {
        if !actor.is_human() {
            bail!("only a person can forget memories");
        }
        let plan = self.forget_plan(target)?;
        for id in &plan.forget {
            let m = self.store.get(id)?;
            self.store.delete(id)?;
            self.log(
                actor,
                NewEvent::new(actor.display(), Op::Forget)
                    .memory(id, Some(m.content_hash()))
                    .detail(json!({"target": format!("{target:?}"), "tombstone": true})),
            )?;
        }
        for (id, removed) in &plan.trimmed {
            let mut m = self.store.get(id)?;
            m.meta
                .sources
                .retain(|s| !removed.contains(&s.key()) && !removed.contains(&s.reference));
            m.meta
                .derived_from
                .retain(|p| !removed.contains(&format!("memory:{p}")));
            // Removing a source never raises the tier: trust is not regained by forgetting.
            m.meta
                .notes
                .push(format!("lineage trimmed by forget: {}", removed.join(", ")));
            self.store.put(&m)?;
            self.log(
                actor,
                NewEvent::new(actor.display(), Op::Forget)
                    .memory(id, Some(m.content_hash()))
                    .detail(json!({"trimmed": removed})),
            )?;
        }
        Ok(plan)
    }

    // -------------------------------------------------------------- handoffs

    fn handoff_dir(&self) -> PathBuf {
        if self.config.handoffs.commit {
            self.dir.join("handoffs")
        } else {
            self.local_dir().join("handoffs")
        }
    }

    fn handoff_file(&self, branch: &str) -> PathBuf {
        let name = branch_file_name(branch);
        self.handoff_dir().join(format!("{name}.md"))
    }

    pub fn save_handoff(&self, actor: &Actor, mut h: Handoff) -> Result<PathBuf> {
        if h.goal.trim().is_empty() {
            bail!("a handoff needs a goal");
        }
        if h.branch.is_empty() {
            h.branch = current_branch(&self.root).unwrap_or_else(|| "default".into());
        }
        if let Actor::Agent { agent, session } = actor {
            h.agent = agent.clone();
            h.session = session.clone();
        } else {
            h.agent = actor.display();
        }
        h.saved_at = now();
        h.saved_unix = unix_now();
        let path = self.handoff_file(&h.branch);
        if path.exists() {
            let hist = self
                .handoff_dir()
                .join("history")
                .join(branch_file_name(&h.branch));
            fs::create_dir_all(&hist)?;
            let stamp = chrono::Local::now().format("%Y%m%dT%H%M%S%.3f");
            fs::rename(&path, hist.join(format!("{stamp}.md")))?;
        }
        write_atomic(&path, render_handoff(&h)?.as_bytes())?;
        Ok(path)
    }

    /// Latest handoff per branch, with the number of older versions.
    pub fn list_handoffs(&self) -> Result<Vec<(Handoff, usize)>> {
        let dir = self.handoff_dir();
        let mut out = Vec::new();
        if !dir.exists() {
            return Ok(out);
        }
        for entry in fs::read_dir(&dir)? {
            let p = entry?.path();
            if p.extension().is_none_or(|e| e != "md") {
                continue;
            }
            let Ok(text) = fs::read_to_string(&p) else {
                continue;
            };
            let Ok(h) = parse_handoff(&text) else {
                continue;
            };
            let hist = dir.join("history").join(branch_file_name(&h.branch));
            let n = fs::read_dir(hist).map(|r| r.count()).unwrap_or(0);
            out.push((h, n));
        }
        out.sort_by_key(|h| std::cmp::Reverse(h.0.saved_unix));
        Ok(out)
    }

    /// Delete a branch's latest handoff and its history.
    pub fn delete_handoff(&self, branch: &str) -> Result<()> {
        let path = self.handoff_file(branch);
        if path.exists() {
            fs::remove_file(path)?;
        }
        let hist = self
            .handoff_dir()
            .join("history")
            .join(branch_file_name(branch));
        if hist.exists() {
            fs::remove_dir_all(hist)?;
        }
        Ok(())
    }

    pub fn load_handoff(&self, branch: Option<&str>) -> Result<Option<Handoff>> {
        let branch = match branch {
            Some(b) if !b.is_empty() => b.to_string(),
            _ => current_branch(&self.root).unwrap_or_else(|| "default".into()),
        };
        let path = self.handoff_file(&branch);
        if !path.exists() {
            return Ok(None);
        }
        let text = fs::read_to_string(&path)?;
        Ok(Some(
            parse_handoff(&text).with_context(|| format!("parsing {}", path.display()))?,
        ))
    }

    // --------------------------------------------------------------- migrate

    /// Rewrite memory files written in an older format. Format 1 is the only
    /// format so far, so this is the hook future migrations plug into.
    pub fn migrate(&self, check_only: bool) -> Result<MigrateReport> {
        let (loaded, errors) = self.store.load_all()?;
        let mut report = MigrateReport {
            total: loaded.len() + errors.len(),
            upgraded: vec![],
            errors,
        };
        for l in loaded {
            let from = l.memory.meta.format;
            if from >= FORMAT_VERSION {
                continue;
            }
            if !check_only {
                let mut m = l.memory;
                m.meta.format = FORMAT_VERSION;
                self.store.put(&m)?;
            }
            report.upgraded.push((l.path, from));
        }
        Ok(report)
    }

    // ----------------------------------------------------------------- audit

    pub fn audit_verify(&self) -> Result<Vec<ChainReport>> {
        self.ledger.verify()
    }
}

/// Strip Windows' `\\?\` verbatim prefix from canonical paths (git and
/// many tools reject it). No-op elsewhere and for UNC paths.
pub fn simplify(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC") => PathBuf::from(rest.to_string()),
        _ => p,
    }
}

/// A stable random id for this checkout on this machine, used in ledger
/// file names so writers on different machines never share a file.
fn machine_id(local: &Path) -> Result<String> {
    let p = local.join("machine-id");
    if let Ok(s) = fs::read_to_string(&p) {
        let s = s.trim();
        if !s.is_empty() {
            return Ok(s.to_string());
        }
    }
    let id = new_id().to_ascii_lowercase()[16..].to_string();
    fs::create_dir_all(local)?;
    write_atomic(&p, id.as_bytes())?;
    Ok(id)
}

fn branch_file_name(branch: &str) -> String {
    let s: String = branch
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let s = s.trim_start_matches('.').to_string();
    if s.is_empty() { "default".into() } else { s }
}

pub fn unix_now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Current git branch, read from `.git/HEAD` without running git.
pub fn current_branch(root: &Path) -> Option<String> {
    let git = root.join(".git");
    let git_dir = if git.is_file() {
        let text = fs::read_to_string(&git).ok()?;
        let p = PathBuf::from(text.trim().strip_prefix("gitdir:")?.trim());
        if p.is_absolute() { p } else { root.join(p) }
    } else {
        git
    };
    let head = fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let head = head.trim();
    match head.strip_prefix("ref: refs/heads/") {
        Some(b) => Some(b.to_string()),
        None if head.len() >= 7 => Some(format!("detached-{}", &head[..7])),
        None => None,
    }
}

fn render_handoff(h: &Handoff) -> Result<String> {
    let front = toml::to_string(h)?;
    let mut body = format!("# Handoff: {}\n\n**Goal:** {}\n", h.branch, h.goal);
    if !h.plan.is_empty() {
        body.push_str(&format!("\n**Plan:** {}\n", h.plan));
    }
    for (title, items) in [
        ("Done", &h.done),
        ("Tried and failed", &h.tried_failed),
        ("Next steps", &h.next_steps),
        ("Open questions", &h.open_questions),
        ("Files", &h.files),
    ] {
        if !items.is_empty() {
            body.push_str(&format!("\n## {title}\n"));
            for i in items {
                body.push_str(&format!("- {i}\n"));
            }
        }
    }
    Ok(format!("+++\n{front}+++\n{body}"))
}

fn parse_handoff(text: &str) -> Result<Handoff> {
    let rest = text
        .strip_prefix("+++\n")
        .ok_or_else(|| anyhow!("missing front matter"))?;
    let end = rest
        .find("\n+++\n")
        .ok_or_else(|| anyhow!("unterminated front matter"))?;
    Ok(toml::from_str(&rest[..end + 1])?)
}

impl Handoff {
    /// Markdown shown to the next agent.
    pub fn render_for_agent(&self) -> String {
        let front_end = render_handoff(self).unwrap_or_default();
        let body = front_end
            .splitn(3, "+++\n")
            .nth(2)
            .unwrap_or("")
            .to_string();
        format!(
            "{body}\n_Saved by {} at {}._\n",
            if self.agent.is_empty() {
                "unknown"
            } else {
                &self.agent
            },
            self.saved_at
        )
    }
}
