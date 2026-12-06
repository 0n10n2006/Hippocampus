//! Core data model: memory kinds, trust tiers, statuses, sources and the
//! on-disk memory file format (TOML front matter + Markdown body).

use std::fmt;
use std::str::FromStr;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

/// Version of the memory file format. Bumped when the front matter changes
/// in a way that needs a migration.
pub const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Fact,
    Decision,
    Rule,
    Procedure,
}

impl Kind {
    /// Directives tell an agent what to do, so they get the strictest treatment.
    pub fn is_directive(self) -> bool {
        matches!(self, Kind::Rule | Kind::Procedure)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Fact => "fact",
            Kind::Decision => "decision",
            Kind::Rule => "rule",
            Kind::Procedure => "procedure",
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Kind {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "fact" => Kind::Fact,
            "decision" => Kind::Decision,
            "rule" => Kind::Rule,
            "procedure" => Kind::Procedure,
            other => {
                bail!("unknown memory kind `{other}` (expected fact, decision, rule or procedure)")
            }
        })
    }
}

/// Trust tier. Lower number = more trusted. Ordering follows the number, so
/// `max` of two tiers is the *less* trusted one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Tier {
    /// Written or approved by a person.
    T0,
    /// An agent reports the user said it, in a clean session.
    T1,
    /// The agent's own observation inside the repo.
    T2,
    /// Content from outside the project.
    T3,
}

impl Tier {
    pub fn as_str(self) -> &'static str {
        match self {
            Tier::T0 => "T0",
            Tier::T1 => "T1",
            Tier::T2 => "T2",
            Tier::T3 => "T3",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Tier::T0 => "human",
            Tier::T1 => "user-relayed",
            Tier::T2 => "observed",
            Tier::T3 => "external",
        }
    }
}

impl fmt::Display for Tier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Tier {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        Ok(match s.to_ascii_uppercase().as_str() {
            "T0" => Tier::T0,
            "T1" => Tier::T1,
            "T2" => Tier::T2,
            "T3" => Tier::T3,
            other => bail!("unknown tier `{other}`"),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// Binding (directives) or trusted context (facts). Unreviewed T1
    /// directives are also `Active`, with `reviewed = false`.
    Active,
    /// Proposal awaiting human approval; never served as binding.
    Pending,
    /// External content; served only on explicit request, wrapped as untrusted.
    Quarantined,
    /// Withdrawn; kept for lineage.
    Retracted,
    /// Replaced by a newer memory; kept for lineage.
    Superseded,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Active => "active",
            Status::Pending => "pending",
            Status::Quarantined => "quarantined",
            Status::Retracted => "retracted",
            Status::Superseded => "superseded",
        }
    }

    /// Whether memories with this status are served to agents at all
    /// (quarantine only on explicit request).
    pub fn is_live(self) -> bool {
        matches!(self, Status::Active | Status::Pending | Status::Quarantined)
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Status {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "active" => Status::Active,
            "pending" => Status::Pending,
            "quarantined" => Status::Quarantined,
            "retracted" => Status::Retracted,
            "superseded" => Status::Superseded,
            other => bail!("unknown status `{other}`"),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Visibility {
    /// Committed to the repo and shared with every agent and teammate.
    Shared,
    /// Kept in `.hippocampus/.local/private/`, never committed.
    Private,
}

/// Where a piece of a memory's content came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceType {
    /// A person, through the CLI or TUI. Agents can never claim this.
    Human,
    /// The agent reports the user said it.
    User,
    /// The agent's own observation: test results, build output, repo code.
    Observation,
    /// Output of a tool the agent ran locally.
    Tool,
    /// Web pages, issues, PR comments, emails, files outside the repo,
    /// other MCP servers.
    External,
    /// Another memory, by id.
    Memory,
}

impl SourceType {
    pub fn as_str(self) -> &'static str {
        match self {
            SourceType::Human => "human",
            SourceType::User => "user",
            SourceType::Observation => "observation",
            SourceType::Tool => "tool",
            SourceType::External => "external",
            SourceType::Memory => "memory",
        }
    }
}

impl FromStr for SourceType {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "human" => SourceType::Human,
            "user" => SourceType::User,
            "observation" => SourceType::Observation,
            "tool" => SourceType::Tool,
            "external" => SourceType::External,
            "memory" => SourceType::Memory,
            other => bail!("unknown source type `{other}`"),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Source {
    #[serde(rename = "type")]
    pub kind: SourceType,
    #[serde(rename = "ref", default)]
    pub reference: String,
}

impl Source {
    pub fn new(kind: SourceType, reference: impl Into<String>) -> Self {
        Self {
            kind,
            reference: reference.into(),
        }
    }

    /// Parse `type:ref` (e.g. `external:https://example.com`, `user`).
    pub fn parse(s: &str) -> Result<Self> {
        let (kind, reference) = match s.split_once(':') {
            Some((k, r)) => (k, r),
            None => (s, ""),
        };
        Ok(Self::new(kind.parse()?, reference))
    }

    /// The canonical `type:ref` string used for matching in `forget --source`.
    pub fn key(&self) -> String {
        if self.reference.is_empty() {
            self.kind.as_str().to_string()
        } else {
            format!("{}:{}", self.kind.as_str(), self.reference)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Creator {
    pub agent: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session: String,
}

/// TOML front matter of a memory file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Meta {
    pub id: String,
    #[serde(default = "default_format")]
    pub format: u32,
    pub kind: Kind,
    pub status: Status,
    pub tier: Tier,
    #[serde(default)]
    pub reviewed: bool,
    #[serde(default = "default_visibility")]
    pub visibility: Visibility,
    #[serde(default = "default_scope")]
    pub scope: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub created_at: String,
    pub created_by: Creator,
    #[serde(default)]
    pub sources: Vec<Source>,
    #[serde(default)]
    pub derived_from: Vec<String>,
    #[serde(default)]
    pub supersedes: Vec<String>,
    /// Why the trust engine chose this status (e.g. "session tainted").
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

fn default_format() -> u32 {
    FORMAT_VERSION
}
fn default_visibility() -> Visibility {
    Visibility::Shared
}
fn default_scope() -> Vec<String> {
    vec!["**/*".to_string()]
}

#[derive(Debug, Clone, PartialEq)]
pub struct Memory {
    pub meta: Meta,
    pub statement: String,
    pub rationale: String,
}

const FENCE: &str = "+++";
const RATIONALE_PREFIX: &str = "Rationale: ";

impl Memory {
    pub fn id(&self) -> &str {
        &self.meta.id
    }

    /// The text whose hash is recorded in the ledger.
    pub fn content(&self) -> String {
        if self.rationale.is_empty() {
            self.statement.clone()
        } else {
            format!(
                "{}\n\n{}{}",
                self.statement, RATIONALE_PREFIX, self.rationale
            )
        }
    }

    pub fn content_hash(&self) -> String {
        crate::hash::sha256_hex(self.content().as_bytes())
    }

    /// File name: `<id>-<slug>.md`, so files sort by creation time.
    pub fn file_name(&self) -> String {
        let slug = slugify(&self.statement, 40);
        if slug.is_empty() {
            format!("{}.md", self.meta.id)
        } else {
            format!("{}-{}.md", self.meta.id, slug)
        }
    }

    pub fn to_file_string(&self) -> Result<String> {
        let front = toml::to_string(&self.meta).context("serializing memory front matter")?;
        Ok(format!("{FENCE}\n{front}{FENCE}\n{}\n", self.content()))
    }

    pub fn parse_file(text: &str) -> Result<Self> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let text = text.replace("\r\n", "\n");
        let rest = text
            .strip_prefix(&format!("{FENCE}\n"))
            .ok_or_else(|| anyhow!("missing `+++` front matter fence"))?;
        let end = rest
            .find(&format!("\n{FENCE}\n"))
            .or_else(|| rest.strip_suffix(&format!("\n{FENCE}")).map(|s| s.len()))
            .ok_or_else(|| anyhow!("unterminated front matter"))?;
        let front = &rest[..end];
        let body = rest.get(end + FENCE.len() + 2..).unwrap_or("").trim();
        let meta: Meta = toml::from_str(front).context("parsing front matter")?;
        if meta.format > FORMAT_VERSION {
            bail!(
                "memory format {} is newer than this binary supports ({FORMAT_VERSION})",
                meta.format
            );
        }
        if ulid::Ulid::from_string(&meta.id).is_err() {
            bail!("memory id `{}` is not a ULID", meta.id);
        }
        let (statement, rationale) = match body.find(&format!("\n\n{RATIONALE_PREFIX}")) {
            Some(i) => (
                body[..i].trim().to_string(),
                body[i + 2 + RATIONALE_PREFIX.len()..].trim().to_string(),
            ),
            None => (body.to_string(), String::new()),
        };
        if statement.is_empty() {
            bail!("memory has an empty statement");
        }
        Ok(Self {
            meta,
            statement,
            rationale,
        })
    }
}

pub fn slugify(s: &str, max: usize) -> String {
    let mut out = String::new();
    let mut dash = false;
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            dash = false;
        } else if !out.is_empty() && !dash {
            out.push('-');
            dash = true;
        }
        if out.len() >= max {
            break;
        }
    }
    out.trim_end_matches('-').to_string()
}

/// New ULID. Monotonic within this process, so ids created in the same
/// millisecond still sort in creation order.
pub fn new_id() -> String {
    static GEN: std::sync::Mutex<Option<ulid::Generator>> = std::sync::Mutex::new(None);
    let mut guard = GEN.lock().unwrap_or_else(|e| e.into_inner());
    let generator = guard.get_or_insert_with(ulid::Generator::new);
    match generator.generate() {
        Ok(id) => id.to_string(),
        Err(_) => ulid::Ulid::generate().to_string(),
    }
}

pub fn now() -> String {
    chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Memory {
        Memory {
            meta: Meta {
                id: new_id(),
                format: FORMAT_VERSION,
                kind: Kind::Rule,
                status: Status::Active,
                tier: Tier::T1,
                reviewed: false,
                visibility: Visibility::Shared,
                scope: default_scope(),
                tags: vec![],
                created_at: now(),
                created_by: Creator {
                    agent: "cursor".into(),
                    session: "s_9b2".into(),
                },
                sources: vec![Source::new(SourceType::User, "session:s_9b2")],
                derived_from: vec![],
                supersedes: vec![],
                notes: vec![],
            },
            statement: "Always use pnpm, never npm.".into(),
            rationale: "lockfile is pnpm-lock.yaml; npm installs break the workspace links.".into(),
        }
    }

    #[test]
    fn file_round_trip() {
        let m = sample();
        let text = m.to_file_string().unwrap();
        assert!(text.starts_with("+++\n"));
        assert!(text.contains("Rationale: lockfile"));
        let back = Memory::parse_file(&text).unwrap();
        assert_eq!(back, m);
    }

    #[test]
    fn round_trip_without_rationale() {
        let mut m = sample();
        m.rationale.clear();
        let back = Memory::parse_file(&m.to_file_string().unwrap()).unwrap();
        assert_eq!(back, m);
    }

    #[test]
    fn rejects_malformed() {
        assert!(Memory::parse_file("no front matter").is_err());
        assert!(Memory::parse_file("+++\nid = \"x\"\n").is_err());
        let m = sample();
        let bad_id = m
            .to_file_string()
            .unwrap()
            .replace(&m.meta.id, "not-a-ulid");
        assert!(Memory::parse_file(&bad_id).is_err());
        let empty = m
            .to_file_string()
            .unwrap()
            .replace("Always use pnpm, never npm.", "");
        let empty = empty.replace(
            "\n\nRationale: lockfile is pnpm-lock.yaml; npm installs break the workspace links.",
            "",
        );
        assert!(Memory::parse_file(&empty).is_err());
    }

    #[test]
    fn tier_ordering_means_less_trusted_is_greater() {
        assert!(Tier::T3 > Tier::T0);
        assert_eq!(Tier::T1.max(Tier::T2), Tier::T2);
    }

    #[test]
    fn slug() {
        assert_eq!(
            slugify("Always use pnpm, never npm.", 40),
            "always-use-pnpm-never-npm"
        );
    }

    #[test]
    fn source_parse() {
        let s = Source::parse("external:https://x.test/a:b").unwrap();
        assert_eq!(s.kind, SourceType::External);
        assert_eq!(s.reference, "https://x.test/a:b");
        assert_eq!(s.key(), "external:https://x.test/a:b");
        assert_eq!(Source::parse("user").unwrap().key(), "user");
    }
}
