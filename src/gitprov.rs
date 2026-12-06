//! Git provenance: who committed each memory file, used to enforce the git
//! trust policy for memories that arrive by `git pull`.
//!
//! - `all`: every memory keeps its recorded tier and status.
//! - `others-pending`: memories whose current content was last committed by
//!   someone else are held as pending until approved here. Author emails
//!   can be forged, so this is a review aid, not a security boundary.
//! - `signed`: only memories whose last commit carries a good signature
//!   (`%G?` = `G`) keep their status. This is the strong option.
//!
//! Content that is not committed yet (untracked or locally modified files)
//! was written on this machine and is trusted under every policy. Approving
//! a held memory rewrites its file, which makes it local, and therefore
//! trusted, until it is committed.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::config::GitTrust;

pub fn git(root: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .context("running git")?;
    if !out.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Decides which memory files are held under the configured policy.
pub struct GitPolicy {
    root: PathBuf,
    pub policy: GitTrust,
}

impl GitPolicy {
    pub fn new(root: &Path, policy: GitTrust) -> Self {
        Self {
            root: root.to_path_buf(),
            policy,
        }
    }

    fn enforced(&self) -> bool {
        matches!(self.policy, GitTrust::OthersPending | GitTrust::Signed)
    }

    /// Mixed into the index fingerprint so a new commit or a policy change
    /// rebuilds the index even when no memory file changed.
    pub fn salt(&self) -> String {
        if !self.enforced() {
            return self.policy.as_str().to_string();
        }
        let head = git(&self.root, &["rev-parse", "-q", "--verify", "HEAD"]).unwrap_or_default();
        format!("{}@{}", self.policy.as_str(), head.trim())
    }

    /// File name → reason, for every memory file held by the policy.
    pub fn holds(&self, memories_dir: &Path) -> Result<HashMap<String, String>> {
        let mut holds = HashMap::new();
        if !self.enforced() || !memories_dir.exists() {
            return Ok(holds);
        }
        // Not a git repository: nothing arrived by git.
        if git(&self.root, &["rev-parse", "--git-dir"]).is_err() {
            return Ok(holds);
        }
        let dir = memories_dir.to_string_lossy().to_string();

        // Uncommitted content is local and trusted.
        let mut local: HashSet<String> = HashSet::new();
        let status = git(
            &self.root,
            &[
                "status",
                "--porcelain",
                "-z",
                "--untracked-files=all",
                "--",
                &dir,
            ],
        )?;
        for entry in status.split('\0').filter(|e| e.len() > 3) {
            local.insert(file_name(&entry[3..]));
        }

        let me = git(&self.root, &["config", "user.email"])
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let format = match self.policy {
            GitTrust::Signed => "--format=\x1e%ae\x1f%G?",
            _ => "--format=\x1e%ae\x1f-",
        };
        let log = git(
            &self.root,
            &["log", format, "--name-only", "--no-renames", "--", &dir],
        )
        .unwrap_or_default();
        // Newest commit first: the first time a file appears is its last commit.
        let mut last: HashMap<String, (String, String)> = HashMap::new();
        for commit in log.split('\x1e').filter(|c| !c.trim().is_empty()) {
            let mut lines = commit.lines();
            let header = lines.next().unwrap_or("");
            let (email, sig) = header.split_once('\x1f').unwrap_or((header, "N"));
            for f in lines.filter(|l| l.ends_with(".md")) {
                last.entry(file_name(f))
                    .or_insert_with(|| (email.to_ascii_lowercase(), sig.to_string()));
            }
        }

        for entry in std::fs::read_dir(memories_dir)? {
            let path = entry?.path();
            if path.extension().is_none_or(|e| e != "md") {
                continue;
            }
            let name = file_name(&path.to_string_lossy());
            if local.contains(&name) {
                continue;
            }
            let reason = match (self.policy, last.get(&name)) {
                (_, None) => Some("no commit found for this file (shallow clone?)".to_string()),
                (GitTrust::OthersPending, Some((email, _))) if email != &me => Some(format!(
                    "committed by {email}; git trust policy is others-pending"
                )),
                (GitTrust::Signed, Some((email, sig))) if sig != "G" => Some(format!(
                    "last commit by {email} has no good signature ({sig}); git trust policy is signed"
                )),
                _ => None,
            };
            if let Some(r) = reason {
                holds.insert(name, r);
            }
        }
        Ok(holds)
    }
}

fn file_name(path: &str) -> String {
    Path::new(path.trim())
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// Hold a memory: an active memory is served as a pending proposal until a
/// person approves it on this machine.
pub fn apply_hold(m: &mut crate::model::Memory, reason: &str) {
    use crate::model::Status;
    if m.meta.status == Status::Active {
        m.meta.status = Status::Pending;
        m.meta.reviewed = false;
    }
    m.meta.notes.push(format!("held: {reason}"));
}
