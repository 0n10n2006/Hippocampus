//! `hippo ci`: review gate for pull requests. Fails when a diff adds or
//! changes directives, raises a memory's tier or status, rewrites ledger
//! history, or changes trust settings, so a person looks at it before merge.
//! Memory files are plain text, so the flagged items are readable in the
//! diff itself.

use std::path::Path;

use anyhow::{Result, bail};

use crate::config::Config;
use crate::gitprov::git;
use crate::ledger::verify_text;
use crate::model::{Memory, SourceType, Status, Tier};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// Worth a look; does not fail the check.
    Note,
    /// Needs a person's review; fails the check.
    Review,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub severity: Severity,
    pub path: String,
    pub message: String,
}

fn review(path: &str, message: impl Into<String>) -> Finding {
    Finding {
        severity: Severity::Review,
        path: path.to_string(),
        message: message.into(),
    }
}

fn note(path: &str, message: impl Into<String>) -> Finding {
    Finding {
        severity: Severity::Note,
        path: path.to_string(),
        message: message.into(),
    }
}

/// The default comparison base: `origin/HEAD` when it exists, else `HEAD~1`.
pub fn default_base(root: &Path) -> String {
    for candidate in ["origin/HEAD", "origin/main", "origin/master"] {
        if git(root, &["rev-parse", "-q", "--verify", candidate]).is_ok() {
            return candidate.to_string();
        }
    }
    "HEAD~1".to_string()
}

/// Compare `.hippocampus/` between the merge base of `base` and `head`.
pub fn check(root: &Path, base: &str, head: &str) -> Result<Vec<Finding>> {
    let top = git(root, &["rev-parse", "--show-toplevel"])?
        .trim()
        .to_string();
    let top = Path::new(&top);
    let merge_base = git(top, &["merge-base", base, head])
        .map(|s| s.trim().to_string())
        .or_else(|_| git(top, &["rev-parse", base]).map(|s| s.trim().to_string()))?;
    let root_canon = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let top_canon = top.canonicalize().unwrap_or_else(|_| top.to_path_buf());
    let rel = root_canon.strip_prefix(&top_canon).unwrap_or(Path::new(""));
    let hippo_dir = rel
        .join(".hippocampus")
        .to_string_lossy()
        .replace('\\', "/");

    let diff = git(
        top,
        &[
            "diff",
            "--name-status",
            "--no-renames",
            "-z",
            &merge_base,
            head,
            "--",
            &hippo_dir,
        ],
    )?;
    let mut parts = diff.split('\0').filter(|s| !s.is_empty());
    let mut findings = Vec::new();
    while let (Some(status), Some(path)) = (parts.next(), parts.next()) {
        let old = || git(top, &["show", &format!("{merge_base}:{path}")]);
        let new = || git(top, &["show", &format!("{head}:{path}")]);
        let sub = path.strip_prefix(&format!("{hippo_dir}/")).unwrap_or(path);
        if sub.starts_with("memories/") && sub.ends_with(".md") {
            check_memory(&mut findings, path, status, old, new);
        } else if sub.starts_with("ledger/") && sub.ends_with(".jsonl") {
            check_ledger(&mut findings, path, status, old, new);
        } else if sub == "config.toml" {
            check_config(&mut findings, path, status, old, new);
        }
    }
    findings.sort_by(|a, b| b.severity.cmp(&a.severity).then(a.path.cmp(&b.path)));
    Ok(findings)
}

fn parse(text: Result<String>) -> Result<Memory> {
    Memory::parse_file(&text?)
}

fn describe(m: &Memory) -> String {
    format!(
        "{} {} {}: \"{}\"",
        m.meta.kind,
        m.meta.tier,
        m.meta.status,
        crate::render::one_line(&m.statement)
    )
}

/// A tier better than T2 needs a person: either a human source or a recorded approval.
fn unsupported_tier(m: &Memory) -> bool {
    m.meta.tier <= Tier::T1
        && !m
            .meta
            .sources
            .iter()
            .any(|s| matches!(s.kind, SourceType::Human | SourceType::User))
        && !m
            .meta
            .notes
            .iter()
            .any(|n| n.starts_with("approved by human:"))
}

fn rank(s: Status) -> u8 {
    match s {
        Status::Active => 3,
        Status::Pending => 2,
        Status::Quarantined => 1,
        Status::Retracted | Status::Superseded => 0,
    }
}

fn check_memory(
    out: &mut Vec<Finding>,
    path: &str,
    status: &str,
    old: impl Fn() -> Result<String>,
    new: impl Fn() -> Result<String>,
) {
    match status {
        "A" => match parse(new()) {
            Err(e) => out.push(review(path, format!("malformed memory file: {e:#}"))),
            Ok(m) => {
                if m.meta.kind.is_directive() && m.meta.status == Status::Active {
                    out.push(review(path, format!("adds an active {}", describe(&m))));
                } else if m.meta.tier <= Tier::T1 && m.meta.status == Status::Active {
                    out.push(review(
                        path,
                        format!("adds a memory claiming {}", describe(&m)),
                    ));
                } else {
                    out.push(note(path, format!("adds {}", describe(&m))));
                }
                let secrets = crate::secrets::detect(&m.content());
                if !secrets.is_empty() {
                    out.push(review(
                        path,
                        format!("possible secret in memory ({})", secrets.join(", ")),
                    ));
                }
                if unsupported_tier(&m) {
                    out.push(review(
                        path,
                        format!("tier {} is not supported by its sources", m.meta.tier),
                    ));
                }
            }
        },
        "M" => match (parse(old()), parse(new())) {
            (_, Err(e)) => out.push(review(path, format!("malformed memory file: {e:#}"))),
            (Err(_), Ok(m)) => out.push(review(
                path,
                format!("replaces an unreadable file with {}", describe(&m)),
            )),
            (Ok(a), Ok(b)) => {
                let mut why = Vec::new();
                if b.meta.tier < a.meta.tier {
                    why.push(format!("raises tier {} → {}", a.meta.tier, b.meta.tier));
                }
                if rank(b.meta.status) > rank(a.meta.status) {
                    why.push(format!(
                        "raises status {} → {}",
                        a.meta.status, b.meta.status
                    ));
                }
                if !a.meta.reviewed && b.meta.reviewed {
                    why.push("marks it reviewed".into());
                }
                if a.meta.kind != b.meta.kind
                    && (a.meta.kind.is_directive() || b.meta.kind.is_directive())
                {
                    why.push(format!("changes kind {} → {}", a.meta.kind, b.meta.kind));
                }
                let directive = a.meta.kind.is_directive() || b.meta.kind.is_directive();
                if directive && (a.content() != b.content() || a.meta.scope != b.meta.scope) {
                    why.push("changes a directive's text or scope".into());
                }
                if directive && a.meta.status == Status::Active && !b.meta.status.is_live() {
                    why.push(format!(
                        "disables an active {} ({})",
                        a.meta.kind, b.meta.status
                    ));
                }
                if a.meta.id != b.meta.id {
                    why.push("changes the memory id".into());
                }
                if why.is_empty() {
                    out.push(note(path, format!("changes {}", describe(&b))));
                } else {
                    out.push(review(
                        path,
                        format!("{}: {}", why.join("; "), describe(&b)),
                    ));
                }
            }
        },
        "D" => match parse(old()) {
            Ok(m) if m.meta.kind.is_directive() && m.meta.status == Status::Active => {
                out.push(review(path, format!("deletes an active {}", describe(&m))))
            }
            Ok(m) => out.push(note(path, format!("deletes {}", describe(&m)))),
            Err(_) => out.push(note(path, "deletes a malformed memory file")),
        },
        other => out.push(review(path, format!("unexpected change type {other}"))),
    }
}

fn check_ledger(
    out: &mut Vec<Finding>,
    path: &str,
    status: &str,
    old: impl Fn() -> Result<String>,
    new: impl Fn() -> Result<String>,
) {
    let writer = Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    if status == "D" {
        out.push(review(path, "deletes a ledger file"));
        return;
    }
    let Ok(new_text) = new() else {
        out.push(review(path, "ledger file unreadable"));
        return;
    };
    if status == "M"
        && let Ok(old_text) = old()
        && !new_text.starts_with(&old_text)
    {
        out.push(review(
            path,
            "rewrites ledger history (the ledger is append-only)",
        ));
    }
    match verify_text(&writer, &new_text) {
        Ok(r) if r.ok() => {}
        Ok(r) => out.push(review(
            path,
            format!("ledger chain broken: {}", r.problems.join("; ")),
        )),
        Err(e) => out.push(review(path, format!("ledger unreadable: {e:#}"))),
    }
}

fn check_config(
    out: &mut Vec<Finding>,
    path: &str,
    status: &str,
    old: impl Fn() -> Result<String>,
    new: impl Fn() -> Result<String>,
) {
    let load =
        |t: Result<String>| -> Option<Config> { t.ok().and_then(|t| toml::from_str(&t).ok()) };
    let (a, b) = (load(old()), load(new()));
    match (status, a, b) {
        (_, _, None) if status != "D" => out.push(review(path, "config.toml is not valid")),
        ("D", _, _) => out.push(review(path, "deletes config.toml")),
        (_, Some(a), Some(b)) => {
            if a.git_trust != b.git_trust {
                out.push(review(
                    path,
                    format!(
                        "changes git_trust {} → {}",
                        a.git_trust.as_str(),
                        b.git_trust.as_str()
                    ),
                ));
            }
            if a.taint != b.taint {
                out.push(review(path, "changes taint settings"));
            }
            if a.handoffs != b.handoffs || a.briefing != b.briefing {
                out.push(note(path, "changes briefing or handoff settings"));
            }
        }
        (_, None, Some(_)) => out.push(note(path, "adds config.toml")),
        _ => {}
    }
}

/// Print findings; in GitHub Actions also emit annotations. Returns whether
/// the check passes.
pub fn report(findings: &[Finding]) -> bool {
    let gha = std::env::var("GITHUB_ACTIONS").is_ok_and(|v| v == "true");
    let mut pass = true;
    for f in findings {
        let tag = match f.severity {
            Severity::Review => {
                pass = false;
                "REVIEW"
            }
            Severity::Note => "note",
        };
        println!("{tag:<6}  {}  {}", f.path, f.message);
        if gha {
            let level = if f.severity == Severity::Review {
                "error"
            } else {
                "notice"
            };
            println!(
                "::{level} file={}::hippocampus: {}",
                f.path,
                f.message.replace('\n', " ")
            );
        }
    }
    if findings.is_empty() {
        println!("No memory changes.");
    } else if !pass {
        println!(
            "\nThis change adds or alters what agents treat as binding. A person should read the memory files \
             above in the diff before merging."
        );
    }
    pass
}

pub fn ensure_git(root: &Path) -> Result<()> {
    if git(root, &["rev-parse", "--git-dir"]).is_err() {
        bail!("hippo ci needs a git repository");
    }
    Ok(())
}
