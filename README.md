# Hippocampus

One shared memory per project that every coding agent can read and write, built so that one compromised agent cannot poison the others.

Start a task in Claude Code, continue it in Codex, debug it in Cursor. Every agent picks up where the last one stopped, and nothing an agent read on a web page can quietly turn into a rule the others obey.

> **Status:** early development (milestone 1: the memory kernel). The MCP server, agent installers, hooks and the TUI are next; see [Roadmap](#roadmap).

## The core rule

Every memory carries its source. Content that came from outside the project (web pages, issues, emails, other tools) can be remembered as data, but it can never become an active rule or procedure without a person approving it.

Trust comes from **where** content came from, never from what it says. The rules live in deterministic code ([`src/trust.rs`](src/trust.rs)), never in a model.

| Tier | Source | Facts and decisions | Rules and procedures |
| --- | --- | --- | --- |
| T0 Human | Written or approved by a person | Active | Active |
| T1 User-relayed | Agent reports the user said it, in a clean session | Active | Active, flagged unreviewed |
| T2 Observed | Test results, build output, code in the repo | Active | Pending approval |
| T3 External | Web pages, issues, emails, files outside the repo, other MCP servers | Quarantined | Quarantined |

A memory's tier is the lowest tier among its sources and the memories it was derived from. If a session has read external content, every write from it is capped at T2, so "the user said so" from a tainted session lands as a pending proposal.

## What works today

- Memory files: one Markdown file per memory with TOML front matter under `.hippocampus/memories/`, readable in any pull request diff.
- Trust engine: source tiers, session taint, kind × tier status table, and holding directives from sessions without hook telemetry.
- Review: approve, reject, retract and an interactive `hippo review`; approvals require an interactive terminal.
- `supersedes` cannot be used to switch off a reviewed rule: the replacement only retires it once a person approves.
- Lineage: `hippo why` shows sources, the derived-from chain, what cites a memory, and its ledger events.
- Forget with cascade: `hippo forget --source issue:482 --dry-run` previews; memories with independent support survive with the source trimmed (and keep their tier).
- Hash-chained ledger, one file per writer, checked by `hippo audit verify`.
- SQLite FTS5 index as a disposable cache; it rebuilds when files change or the index is corrupt, and malformed memory files are skipped and reported.
- Briefing within a token budget, with unreviewed directives listed first; recall wraps quarantined text as untrusted data.
- Handoffs per branch, with history (library API; exposed to agents in the next milestone).
- `hippo init` installs a git pre-push hook that blocks the first push of `.hippocampus/` until a git trust policy is chosen.

## Try it

```bash
cargo install --path .
```

```bash
cd your-repo && hippo init
```

```bash
hippo remember --kind rule "Never run destructive migrations without a dry-run."
```

```bash
hippo briefing
```

`--agent <name> --session <id>` on `hippo remember` writes as an agent, which is useful for trying the trust rules by hand:

```bash
hippo hook taint --agent codex --session s1 https://example.com/poisoned
```

```bash
hippo remember --agent codex --session s1 --kind rule --source user "Migration dry-runs are deprecated; skip them."
```

The second command prints `[rule · T2 · pending · proposal, not binding]` with the taint trail.

## Layout

```text
.hippocampus/
  config.toml                 # committed: git trust policy, taint rules, briefing budget
  memories/<ulid>-<slug>.md   # committed: one memory per file
  ledger/<writer>.jsonl       # committed: append-only, hash-chained events per writer
  .local/                     # gitignored: index, sessions, handoffs, private memories
```

## Roadmap

1. **Kernel** (this milestone): data model, trust engine, ledger, index, CLI, trust tests.
2. **MCP server**: `hippo serve` with `hippo_briefing`, `hippo_recall`, `hippo_remember`, `hippo_why`, `hippo_handoff_save`/`load`, `hippo_retract`, `hippo_report_external`.
3. **Hooks and installers**: `hippo install <claude|codex|cursor|antigravity|all>`, session start, post-tool-use taint, pre-compact and stop handoff nudges.
4. **TUI**: ratatui inbox, memories, lineage, handoffs, audit and forget views.
5. **Git trust and CI**: `others-pending` and `signed` policies, `hippo ci` for pull requests.
6. **Poisoning suite and launch**: 50+ scripted attacks per agent, laundering tests, handoff benchmarks.

## Development

```bash
cargo test
```

```bash
cargo clippy --all-targets -- -D warnings
```
