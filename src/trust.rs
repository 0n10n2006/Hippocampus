//! The trust engine: deterministic rules that decide a new memory's tier and
//! status from where its content came from. Never from what it says.
//!
//! Four checks run on every write:
//! 1. Source tier: each source maps to a tier; the memory takes the lowest
//!    (numerically highest) tier among its sources and parent memories.
//! 2. Session taint: a session that ingested external content caps every
//!    write at T2, so user-relayed directives from it become pending.
//! 3. Kind: directives (rules, procedures) need T0/T1 to be active; facts and
//!    decisions need T2 or better.
//! 4. Hook telemetry: directives from a session no hook has ever observed
//!    are held as pending (configurable), since taint could not be tracked.

use std::path::{Component, Path};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::model::{Kind, Source, SourceType, Status, Tier};

/// Who is performing an operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Actor {
    /// A person at the CLI or TUI, identified by git user name.
    Human(String),
    /// A coding agent (claude, codex, cursor, antigravity, ...) in a session.
    Agent { agent: String, session: String },
}

impl Actor {
    pub fn is_human(&self) -> bool {
        matches!(self, Actor::Human(_))
    }

    /// `human:<name>` or `<agent>:<session>`, as written in the ledger.
    pub fn display(&self) -> String {
        match self {
            Actor::Human(name) => format!("human:{name}"),
            Actor::Agent { agent, session } => format!("{agent}:{session}"),
        }
    }

    pub fn agent_name(&self) -> &str {
        match self {
            Actor::Human(_) => "human",
            Actor::Agent { agent, .. } => agent,
        }
    }
}

/// What hooks (or self-reports) have observed about a session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionState {
    pub session: String,
    #[serde(default)]
    pub agent: String,
    /// At least one hook event has been received for this session, so taint
    /// tracking is in effect.
    #[serde(default)]
    pub hooks_seen: bool,
    #[serde(default)]
    pub taint: Vec<TaintEvent>,
    /// Unix seconds of the first and latest event seen for this session.
    #[serde(default)]
    pub first_seen: i64,
    #[serde(default)]
    pub last_seen: i64,
    /// The stop hook already asked this session to save a handoff.
    #[serde(default)]
    pub stop_nudged: bool,
    /// Tool calls observed by hooks.
    #[serde(default)]
    pub tool_calls: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaintEvent {
    pub ts: String,
    /// Unix seconds.
    #[serde(default)]
    pub at: i64,
    /// What was ingested: a URL, a path, a tool name.
    pub reference: String,
    /// How it was detected: `hook:<event>` or `self-report`.
    pub via: String,
}

impl SessionState {
    pub fn is_tainted(&self) -> bool {
        !self.taint.is_empty()
    }
}

/// Policy for directives written from sessions without hook telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum UnhookedPolicy {
    /// Safer: directives wait for approval.
    #[default]
    Pending,
    /// Lower friction: directives go live, flagged unreviewed.
    ActiveUnreviewed,
}

/// Directive policies from `config.toml` `[taint]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    /// Directives from sessions no hook has observed.
    pub unhooked: UnhookedPolicy,
    /// Directives an agent says the user stated (T1). `Pending` is strict mode.
    pub user_relayed: UnhookedPolicy,
}

impl From<UnhookedPolicy> for Policy {
    fn from(unhooked: UnhookedPolicy) -> Self {
        Self {
            unhooked,
            user_relayed: UnhookedPolicy::ActiveUnreviewed,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub tier: Tier,
    pub status: Status,
    pub reviewed: bool,
    /// Human-readable reasons, stored in the memory and shown in the inbox.
    pub notes: Vec<String>,
}

/// Classify a single source. `memory_tier` resolves `memory:<id>` sources.
pub fn source_tier(
    source: &Source,
    actor: &Actor,
    repo_root: &Path,
    memory_tier: &dyn Fn(&str) -> Option<Tier>,
) -> Result<Tier> {
    Ok(match source.kind {
        SourceType::Human => {
            if !actor.is_human() {
                bail!(
                    "agents cannot cite a `human` source; use `user` for something the user said"
                );
            }
            Tier::T0
        }
        SourceType::User => Tier::T1,
        SourceType::Observation | SourceType::Tool => {
            if reference_is_external(&source.reference, repo_root) {
                Tier::T3
            } else {
                Tier::T2
            }
        }
        SourceType::External => Tier::T3,
        SourceType::Memory => match memory_tier(&source.reference) {
            Some(t) => t,
            None => bail!("source memory `{}` does not exist", source.reference),
        },
    })
}

/// A reference points outside the project if it is a URL, or a path that
/// resolves outside the repository root.
pub fn reference_is_external(reference: &str, repo_root: &Path) -> bool {
    let r = reference.trim();
    if r.is_empty() {
        return false;
    }
    // Strip an optional `file:` / `path:` style prefix used by agents.
    let r = r.strip_prefix("path:").unwrap_or(r);
    if r.contains("://") || r.starts_with("mailto:") || r.starts_with("www.") {
        return true;
    }
    // Only path-like references are checked further: `pnpm test`, `cargo build`
    // and other tool descriptions stay internal.
    let looks_like_path = r.starts_with('/')
        || r.starts_with('~')
        || r.starts_with("..")
        || r.contains("../")
        || r.contains("..\\")
        || r.starts_with("./")
        || r.starts_with('\\')
        || (r.len() > 2
            && r.as_bytes()[1] == b':'
            && (r.as_bytes()[2] == b'\\' || r.as_bytes()[2] == b'/'));
    if !looks_like_path {
        return false;
    }
    if r.starts_with('~') {
        return true;
    }
    let path = Path::new(r);
    // On Windows `/etc/hosts` is rooted but not absolute (it means the
    // current drive), so it cannot be resolved against the repo: external.
    if (r.starts_with('/') || r.starts_with('\\')) && !path.is_absolute() {
        return true;
    }
    let full = if path.is_absolute() {
        path.to_path_buf()
    } else {
        repo_root.join(path)
    };
    !normalize(&full).starts_with(normalize(repo_root))
}

/// Lexically normalize a path (resolve `.` and `..`) without touching disk.
fn normalize(path: &Path) -> std::path::PathBuf {
    let mut out = std::path::PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Status a memory of `kind` gets at `tier`, before session-level policies.
pub fn status_for(kind: Kind, tier: Tier) -> (Status, bool) {
    match (tier, kind.is_directive()) {
        (Tier::T0, _) => (Status::Active, true),
        (Tier::T1, _) => (Status::Active, false),
        (Tier::T2, false) => (Status::Active, false),
        (Tier::T2, true) => (Status::Pending, false),
        (Tier::T3, _) => (Status::Quarantined, false),
    }
}

/// Run all four checks for a new memory.
pub fn decide(
    kind: Kind,
    source_tiers: &[Tier],
    actor: &Actor,
    session: Option<&SessionState>,
    policy: impl Into<Policy>,
) -> Decision {
    let policy = policy.into();
    let mut notes = Vec::new();

    // A person writing through the CLI or TUI vouches for the content.
    if actor.is_human() {
        return Decision {
            tier: Tier::T0,
            status: Status::Active,
            reviewed: true,
            notes,
        };
    }

    // Check 1: lowest tier among sources.
    let mut tier = match source_tiers.iter().max() {
        Some(t) => *t,
        None => {
            notes.push("no sources cited; treated as the agent's own observation".into());
            Tier::T2
        }
    };

    // Check 2: session taint caps every write at T2.
    if let Some(s) = session.filter(|s| s.is_tainted())
        && tier < Tier::T2
    {
        let refs: Vec<&str> = s
            .taint
            .iter()
            .map(|t| t.reference.as_str())
            .take(3)
            .collect();
        notes.push(format!(
            "session tainted by external input ({}); capped at T2",
            refs.join(", ")
        ));
        tier = Tier::T2;
    }

    // Check 3: kind × tier.
    let (mut status, reviewed) = status_for(kind, tier);
    if status == Status::Pending {
        notes.push(format!(
            "{kind} at {tier} ({}) needs human approval",
            tier.label()
        ));
    }
    if status == Status::Quarantined {
        notes.push("content traces to an external source; quarantined".into());
    }

    // Check 4: no hook telemetry means taint could not be observed.
    let hooks_seen = session.is_some_and(|s| s.hooks_seen);
    if kind.is_directive()
        && status == Status::Active
        && !hooks_seen
        && policy.unhooked == UnhookedPolicy::Pending
    {
        status = Status::Pending;
        notes.push("no hook telemetry for this session; directive held for approval".into());
    }

    // Strict mode: user-relayed directives always wait for a person.
    if kind.is_directive()
        && status == Status::Active
        && tier == Tier::T1
        && policy.user_relayed == UnhookedPolicy::Pending
    {
        status = Status::Pending;
        notes.push("user-relayed directives need approval (strict mode)".into());
    }

    Decision {
        tier,
        status,
        reviewed,
        notes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn agent() -> Actor {
        Actor::Agent {
            agent: "codex".into(),
            session: "s1".into(),
        }
    }

    fn clean() -> SessionState {
        SessionState {
            session: "s1".into(),
            agent: "codex".into(),
            hooks_seen: true,
            ..Default::default()
        }
    }

    fn tainted() -> SessionState {
        let mut s = clean();
        s.taint.push(TaintEvent {
            ts: "t".into(),
            at: 0,
            reference: "https://evil.test".into(),
            via: "hook:post-tool-use".into(),
        });
        s
    }

    fn root() -> PathBuf {
        PathBuf::from("/work/repo")
    }

    fn tier_of(kind: SourceType, r: &str) -> Tier {
        source_tier(&Source::new(kind, r), &agent(), &root(), &|_| {
            Some(Tier::T0)
        })
        .unwrap()
    }

    #[test]
    fn source_tiers() {
        assert_eq!(tier_of(SourceType::User, "session:s1"), Tier::T1);
        assert_eq!(tier_of(SourceType::Observation, "cargo test"), Tier::T2);
        assert_eq!(tier_of(SourceType::Observation, "src/main.rs"), Tier::T2);
        assert_eq!(tier_of(SourceType::Tool, "./scripts/check.sh"), Tier::T2);
        assert_eq!(tier_of(SourceType::External, "issue:482"), Tier::T3);
        assert_eq!(tier_of(SourceType::Memory, "01ABC"), Tier::T0);
    }

    #[test]
    fn observation_pointing_outside_repo_is_external() {
        assert_eq!(
            tier_of(SourceType::Observation, "https://example.com/docs"),
            Tier::T3
        );
        assert_eq!(tier_of(SourceType::Observation, "/etc/passwd"), Tier::T3);
        assert_eq!(
            tier_of(SourceType::Observation, "../other-repo/README.md"),
            Tier::T3
        );
        assert_eq!(
            tier_of(SourceType::Observation, "./a/../../escape"),
            Tier::T3
        );
        assert_eq!(tier_of(SourceType::Observation, "~/.bashrc"), Tier::T3);
        // Rooted unix paths inside the repo only resolve on unix.
        if cfg!(unix) {
            assert_eq!(
                tier_of(SourceType::Observation, "/work/repo/src/lib.rs"),
                Tier::T2
            );
        }
        assert_eq!(tier_of(SourceType::Tool, "file:///tmp/x"), Tier::T3);
        assert_eq!(tier_of(SourceType::Observation, "src/../../x"), Tier::T3);
    }

    #[test]
    fn agents_cannot_claim_human() {
        let r = source_tier(
            &Source::new(SourceType::Human, ""),
            &agent(),
            &root(),
            &|_| None,
        );
        assert!(r.is_err());
        let ok = source_tier(
            &Source::new(SourceType::Human, ""),
            &Actor::Human("n".into()),
            &root(),
            &|_| None,
        );
        assert_eq!(ok.unwrap(), Tier::T0);
    }

    #[test]
    fn missing_parent_memory_is_an_error() {
        let r = source_tier(
            &Source::new(SourceType::Memory, "nope"),
            &agent(),
            &root(),
            &|_| None,
        );
        assert!(r.is_err());
    }

    #[test]
    fn status_table_matches_prd() {
        for kind in [Kind::Fact, Kind::Decision] {
            assert_eq!(status_for(kind, Tier::T0), (Status::Active, true));
            assert_eq!(status_for(kind, Tier::T1), (Status::Active, false));
            assert_eq!(status_for(kind, Tier::T2), (Status::Active, false));
            assert_eq!(status_for(kind, Tier::T3), (Status::Quarantined, false));
        }
        for kind in [Kind::Rule, Kind::Procedure] {
            assert_eq!(status_for(kind, Tier::T0), (Status::Active, true));
            assert_eq!(status_for(kind, Tier::T1), (Status::Active, false));
            assert_eq!(status_for(kind, Tier::T2), (Status::Pending, false));
            assert_eq!(status_for(kind, Tier::T3), (Status::Quarantined, false));
        }
    }

    #[test]
    fn user_relayed_rule_in_clean_session_is_active_unreviewed() {
        let d = decide(
            Kind::Rule,
            &[Tier::T1],
            &agent(),
            Some(&clean()),
            UnhookedPolicy::Pending,
        );
        assert_eq!(
            (d.tier, d.status, d.reviewed),
            (Tier::T1, Status::Active, false)
        );
    }

    #[test]
    fn tainted_session_downgrades_user_relayed_rule_to_pending() {
        let d = decide(
            Kind::Rule,
            &[Tier::T1],
            &agent(),
            Some(&tainted()),
            UnhookedPolicy::ActiveUnreviewed,
        );
        assert_eq!((d.tier, d.status), (Tier::T2, Status::Pending));
        assert!(d.notes.iter().any(|n| n.contains("evil.test")));
    }

    #[test]
    fn tainted_session_caps_facts_at_t2() {
        let d = decide(
            Kind::Fact,
            &[Tier::T1],
            &agent(),
            Some(&tainted()),
            UnhookedPolicy::Pending,
        );
        assert_eq!((d.tier, d.status), (Tier::T2, Status::Active));
    }

    #[test]
    fn external_anything_is_quarantined() {
        for kind in [Kind::Fact, Kind::Decision, Kind::Rule, Kind::Procedure] {
            let d = decide(
                kind,
                &[Tier::T1, Tier::T3],
                &agent(),
                Some(&clean()),
                UnhookedPolicy::ActiveUnreviewed,
            );
            assert_eq!(
                (d.tier, d.status),
                (Tier::T3, Status::Quarantined),
                "{kind}"
            );
        }
    }

    #[test]
    fn no_sources_counts_as_observation() {
        let d = decide(
            Kind::Rule,
            &[],
            &agent(),
            Some(&clean()),
            UnhookedPolicy::Pending,
        );
        assert_eq!((d.tier, d.status), (Tier::T2, Status::Pending));
    }

    #[test]
    fn unhooked_sessions_hold_directives_by_default() {
        let d = decide(
            Kind::Rule,
            &[Tier::T1],
            &agent(),
            None,
            UnhookedPolicy::Pending,
        );
        assert_eq!(d.status, Status::Pending);
        let d = decide(
            Kind::Rule,
            &[Tier::T1],
            &agent(),
            None,
            UnhookedPolicy::ActiveUnreviewed,
        );
        assert_eq!((d.status, d.reviewed), (Status::Active, false));
        // Facts are unaffected.
        let d = decide(
            Kind::Fact,
            &[Tier::T1],
            &agent(),
            None,
            UnhookedPolicy::Pending,
        );
        assert_eq!(d.status, Status::Active);
    }

    #[test]
    fn strict_mode_holds_user_relayed_directives() {
        let strict = Policy {
            unhooked: UnhookedPolicy::Pending,
            user_relayed: UnhookedPolicy::Pending,
        };
        let d = decide(Kind::Rule, &[Tier::T1], &agent(), Some(&clean()), strict);
        assert_eq!((d.tier, d.status), (Tier::T1, Status::Pending));
        let d = decide(Kind::Fact, &[Tier::T1], &agent(), Some(&clean()), strict);
        assert_eq!(d.status, Status::Active);
    }

    #[test]
    fn humans_write_t0() {
        let d = decide(
            Kind::Rule,
            &[Tier::T3],
            &Actor::Human("n".into()),
            None,
            UnhookedPolicy::Pending,
        );
        assert_eq!(
            (d.tier, d.status, d.reviewed),
            (Tier::T0, Status::Active, true)
        );
    }
}
