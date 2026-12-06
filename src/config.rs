//! `.hippocampus/config.toml`: committed project settings.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::trust::UnhookedPolicy;

/// How memories that arrive through git are treated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum GitTrust {
    /// Not chosen yet; the pre-push hook blocks the first push of `.hippocampus/`.
    #[default]
    Unset,
    /// Keep every memory's recorded tier.
    All,
    /// Memories committed by other people are held as pending.
    OthersPending,
    /// Only memories from signed commits keep their tier.
    Signed,
}

impl GitTrust {
    pub fn as_str(self) -> &'static str {
        match self {
            GitTrust::Unset => "unset",
            GitTrust::All => "all",
            GitTrust::OthersPending => "others-pending",
            GitTrust::Signed => "signed",
        }
    }
}

impl std::str::FromStr for GitTrust {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        Ok(match s {
            "all" => GitTrust::All,
            "others-pending" => GitTrust::OthersPending,
            "signed" => GitTrust::Signed,
            other => anyhow::bail!(
                "unknown git trust policy `{other}` (expected all, others-pending or signed)"
            ),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub format: u32,
    pub git_trust: GitTrust,
    pub briefing: BriefingConfig,
    pub taint: TaintConfig,
    pub handoffs: HandoffConfig,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BriefingConfig {
    /// Approximate token budget for `hippo_briefing`.
    pub token_budget: usize,
    /// How many recent decisions to include.
    pub recent_decisions: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaintConfig {
    /// Directives from sessions that no hook has observed.
    pub unhooked_directives: UnhookedPolicy,
    /// Directives an agent relays from the user (T1): `active-unreviewed`
    /// (default; listed first in every briefing) or `pending` (strict mode).
    pub user_relayed_directives: UnhookedPolicy,
    /// Tool names (as reported by hooks) that always taint the session.
    pub tainting_tools: Vec<String>,
    /// Shell command words that taint the session when run.
    pub tainting_commands: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
#[derive(Default)]
pub struct HandoffConfig {
    /// Commit handoffs to the repo instead of keeping them local.
    pub commit: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            format: 1,
            git_trust: GitTrust::Unset,
            briefing: BriefingConfig::default(),
            taint: TaintConfig::default(),
            handoffs: HandoffConfig::default(),
        }
    }
}

impl Default for BriefingConfig {
    fn default() -> Self {
        Self {
            token_budget: 2000,
            recent_decisions: 5,
        }
    }
}

impl Default for TaintConfig {
    fn default() -> Self {
        Self {
            unhooked_directives: UnhookedPolicy::Pending,
            user_relayed_directives: UnhookedPolicy::ActiveUnreviewed,
            tainting_tools: [
                "WebFetch",
                "WebSearch",
                "web_search",
                "web_fetch",
                "fetch",
                "browser",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            tainting_commands: ["curl", "wget", "http", "xh", "gh", "lynx", "w3m"]
                .into_iter()
                .map(String::from)
                .collect(),
        }
    }
}

impl Config {
    pub fn trust_policy(&self) -> crate::trust::Policy {
        crate::trust::Policy {
            unhooked: self.taint.unhooked_directives,
            user_relayed: self.taint.user_relayed_directives,
        }
    }

    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text =
            fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let body = toml::to_string_pretty(self)?;
        let text = format!(
            "# Hippocampus project settings. Committed to the repo.\n\
             # git_trust: how memories arriving by git are treated (all, others-pending, signed).\n\n{body}"
        );
        crate::store::write_atomic(path, text.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.toml");
        assert_eq!(Config::load(&p).unwrap(), Config::default());
        let c = Config {
            git_trust: GitTrust::OthersPending,
            ..Config::default()
        };
        c.save(&p).unwrap();
        assert_eq!(Config::load(&p).unwrap(), c);
        // Partial files fill in defaults.
        fs::write(&p, "git_trust = \"all\"\n").unwrap();
        let c = Config::load(&p).unwrap();
        assert_eq!(c.git_trust, GitTrust::All);
        assert_eq!(c.briefing.token_budget, 2000);
    }
}
