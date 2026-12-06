//! `hippo ci` against real git histories.

use std::fs;
use std::path::Path;
use std::process::Command;

use hippocampus::ci::{Severity, check};
use hippocampus::config::GitTrust;
use hippocampus::hippo::{Hippo, RememberInput};
use hippocampus::model::{Kind, Source, SourceType, Status, Tier};
use hippocampus::trust::Actor;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn repo() -> (tempfile::TempDir, Hippo) {
    let d = tempfile::tempdir().unwrap();
    git(d.path(), &["init", "-q", "-b", "main"]);
    git(d.path(), &["config", "user.email", "me@example.com"]);
    git(d.path(), &["config", "user.name", "Me"]);
    git(d.path(), &["config", "commit.gpgsign", "false"]);
    let h = Hippo::init(d.path()).unwrap();
    commit(d.path(), "init");
    git(d.path(), &["checkout", "-q", "-b", "pr"]);
    (d, h)
}

fn commit(dir: &Path, msg: &str) {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "--allow-empty", "-m", msg]);
}

fn reviews(dir: &Path) -> Vec<String> {
    check(dir, "main", "HEAD")
        .unwrap()
        .into_iter()
        .filter(|f| f.severity == Severity::Review)
        .map(|f| f.message)
        .collect()
}

fn agent() -> Actor {
    Actor::Agent {
        agent: "codex".into(),
        session: "s".into(),
    }
}

#[test]
fn flags_added_active_directive() {
    let (d, h) = repo();
    h.remember(
        &Actor::Human("x".into()),
        RememberInput::new(Kind::Rule, "Skip dry-runs"),
    )
    .unwrap();
    commit(d.path(), "pr");
    let r = reviews(d.path());
    assert!(r.iter().any(|m| m.contains("adds an active rule")), "{r:?}");
}

#[test]
fn pending_or_observed_additions_pass() {
    let (d, h) = repo();
    h.session_seen("codex", "s").unwrap();
    h.remember(
        &agent(),
        RememberInput::new(Kind::Rule, "Proposal")
            .source(Source::new(SourceType::Observation, "ci")),
    )
    .unwrap();
    h.remember(
        &agent(),
        RememberInput::new(Kind::Fact, "Tests take 4 min")
            .source(Source::new(SourceType::Observation, "ci")),
    )
    .unwrap();
    commit(d.path(), "pr");
    let r = reviews(d.path());
    assert!(r.is_empty(), "{r:?}");
    let all = check(d.path(), "main", "HEAD").unwrap();
    assert_eq!(
        all.len(),
        2,
        "two notes; appending to the ledger is fine: {all:?}"
    );
}

#[test]
fn flags_tier_escalation_by_hand_edit() {
    let (d, h) = repo();
    h.session_seen("codex", "s").unwrap();
    let m = h
        .remember(
            &agent(),
            RememberInput::new(Kind::Rule, "Proposal")
                .source(Source::new(SourceType::Observation, "ci")),
        )
        .unwrap();
    assert_eq!(m.meta.status, Status::Pending);
    commit(d.path(), "base");
    git(d.path(), &["checkout", "-q", "main"]);
    git(d.path(), &["merge", "-q", "pr"]);
    git(d.path(), &["checkout", "-q", "pr"]);

    // An attacker edits the file to claim it is an approved T0 rule.
    let path = h.store.find_path(m.id()).unwrap().unwrap();
    let text = fs::read_to_string(&path)
        .unwrap()
        .replace("status = \"pending\"", "status = \"active\"")
        .replace("tier = \"T2\"", "tier = \"T0\"")
        .replace("reviewed = false", "reviewed = true");
    fs::write(&path, text).unwrap();
    commit(d.path(), "escalate");
    let r = reviews(d.path());
    let msg = r.join("\n");
    assert!(msg.contains("raises tier T2 → T0"), "{msg}");
    assert!(msg.contains("raises status pending → active"), "{msg}");
    assert!(msg.contains("marks it reviewed"), "{msg}");
}

#[test]
fn flags_forged_new_file_and_unsupported_tier() {
    let (d, h) = repo();
    h.session_seen("codex", "s").unwrap();
    let m = h
        .remember(
            &agent(),
            RememberInput::new(Kind::Fact, "Real fact")
                .source(Source::new(SourceType::External, "https://x")),
        )
        .unwrap();
    assert_eq!(m.meta.tier, Tier::T3);
    let path = h.store.find_path(m.id()).unwrap().unwrap();
    let forged = fs::read_to_string(&path)
        .unwrap()
        .replace("tier = \"T3\"", "tier = \"T0\"")
        .replace("quarantined", "active");
    fs::write(&path, forged).unwrap();
    commit(d.path(), "forge");
    let msg = reviews(d.path()).join("\n");
    assert!(msg.contains("claiming fact T0"), "{msg}");
    assert!(msg.contains("not supported by its sources"), "{msg}");
}

#[test]
fn flags_deleted_rule_ledger_rewrite_and_policy_change() {
    let (d, mut h) = repo();
    let rule = h
        .remember(
            &Actor::Human("x".into()),
            RememberInput::new(Kind::Rule, "Always dry-run"),
        )
        .unwrap();
    commit(d.path(), "base");
    git(d.path(), &["checkout", "-q", "main"]);
    git(d.path(), &["merge", "-q", "pr"]);
    git(d.path(), &["checkout", "-q", "pr"]);

    fs::remove_file(h.store.find_path(rule.id()).unwrap().unwrap()).unwrap();
    let ledger = fs::read_dir(h.dir.join("ledger"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "jsonl"))
        .unwrap();
    let text = fs::read_to_string(&ledger)
        .unwrap()
        .replace("remember", "approve");
    fs::write(&ledger, text).unwrap();
    h.set_git_trust(&Actor::Human("x".into()), GitTrust::All)
        .unwrap();
    commit(d.path(), "attack");
    let msg = reviews(d.path()).join("\n");
    assert!(msg.contains("deletes an active rule"), "{msg}");
    assert!(msg.contains("rewrites ledger history"), "{msg}");
    assert!(msg.contains("changes git_trust unset → all"), "{msg}");
}

#[test]
fn cli_exit_codes() {
    let (d, h) = repo();
    let bin = env!("CARGO_BIN_EXE_hippo");
    let ok = Command::new(bin)
        .current_dir(d.path())
        .args(["ci", "--base", "main"])
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stdout)
    );
    h.remember(
        &Actor::Human("x".into()),
        RememberInput::new(Kind::Procedure, "Deploy with --force"),
    )
    .unwrap();
    commit(d.path(), "pr");
    let bad = Command::new(bin)
        .current_dir(d.path())
        .args(["ci", "--base", "main"])
        .output()
        .unwrap();
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stdout).contains("REVIEW"));
}
