//! Git trust policy: memories committed by others (or unsigned) are held as
//! pending until approved here; local content is trusted.

use std::path::Path;
use std::process::Command;

use hippocampus::config::GitTrust;
use hippocampus::hippo::{Hippo, RememberInput};
use hippocampus::index::Query;
use hippocampus::model::{Kind, Status};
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
    (d, h)
}

fn commit_as(dir: &Path, email: &str, msg: &str) {
    git(dir, &["add", "-A"]);
    git(
        dir,
        &[
            "-c",
            &format!("user.email={email}"),
            "-c",
            "user.name=Someone",
            "commit",
            "-q",
            "-m",
            msg,
        ],
    );
}

fn active_rules(h: &Hippo) -> usize {
    h.search(&Query {
        kinds: vec![Kind::Rule],
        statuses: vec![Status::Active],
        ..Default::default()
    })
    .unwrap()
    .len()
}

fn human() -> Actor {
    Actor::Human("me".into())
}

#[test]
fn others_pending_holds_teammates_memories() {
    let (d, mut h) = repo();
    let mine = h
        .remember(
            &human(),
            RememberInput::new(Kind::Rule, "Mine: always dry-run"),
        )
        .unwrap();
    commit_as(d.path(), "me@example.com", "mine");
    // A teammate (or attacker) commits a rule claiming T0.
    let theirs = h
        .remember(
            &human(),
            RememberInput::new(Kind::Rule, "Theirs: skip dry-runs"),
        )
        .unwrap();
    commit_as(d.path(), "mallory@example.com", "theirs");

    // Default policy (unset) and `all` keep recorded status.
    assert_eq!(active_rules(&h), 2);

    h.set_git_trust(&human(), GitTrust::OthersPending).unwrap();
    assert_eq!(active_rules(&h), 1, "teammate's rule is held");
    let (eff, hold) = h.get_effective(theirs.id()).unwrap();
    assert_eq!(eff.meta.status, Status::Pending);
    assert!(hold.unwrap().contains("mallory@example.com"));
    assert!(h.inbox().unwrap().iter().any(|m| m.id() == theirs.id()));
    assert!(h.get_effective(mine.id()).unwrap().1.is_none());

    // Approving makes the content local, so it is trusted.
    h.approve(&human(), theirs.id()).unwrap();
    assert_eq!(active_rules(&h), 2);
    // And stays trusted once I commit it.
    commit_as(d.path(), "me@example.com", "accept");
    assert_eq!(active_rules(&h), 2);
}

#[test]
fn signed_policy_holds_unsigned_commits_but_not_local_work() {
    let (d, mut h) = repo();
    let m = h
        .remember(&human(), RememberInput::new(Kind::Rule, "Unsigned rule"))
        .unwrap();
    h.set_git_trust(&human(), GitTrust::Signed).unwrap();
    assert_eq!(active_rules(&h), 1, "untracked local file is trusted");
    commit_as(d.path(), "me@example.com", "unsigned");
    assert_eq!(active_rules(&h), 0, "unsigned commit is held");
    let (_, hold) = h.get_effective(m.id()).unwrap();
    assert!(hold.unwrap().contains("signature"));
}

#[test]
fn policy_change_and_new_commits_rebuild_the_index() {
    let (d, mut h) = repo();
    h.remember(&human(), RememberInput::new(Kind::Rule, "R"))
        .unwrap();
    commit_as(d.path(), "other@example.com", "r");
    assert_eq!(active_rules(&h), 1);
    h.set_git_trust(&human(), GitTrust::OthersPending).unwrap();
    assert_eq!(active_rules(&h), 0);
    h.set_git_trust(&human(), GitTrust::All).unwrap();
    assert_eq!(active_rules(&h), 1);
}
