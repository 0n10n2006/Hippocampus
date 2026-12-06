# Hippocampus

[![CI](https://github.com/0n10n2006/Hippocampus/actions/workflows/ci.yml/badge.svg)](https://github.com/0n10n2006/Hippocampus/actions/workflows/ci.yml)

**One shared memory for every coding agent on your project, built so that one compromised agent cannot poison the others.**

Start a task in Claude Code, continue it in Codex, debug it in Cursor. Every agent picks up where the last one stopped, and nothing an agent read on a web page can quietly turn into a rule the others obey.

Hippocampus is a single Rust binary. It runs a local MCP server, installs hooks into Claude Code, Codex CLI, Cursor and Antigravity, and keeps memory as plain files in your repo, so memory changes show up in code review. No account, no network calls, no telemetry.

> **Status:** pre-release. Every v1 feature is implemented and tested on Linux, macOS and Windows. Live-agent benchmarks and the first tagged release are next.

## Why

Developers who switch between coding agents lose context at every switch. Shared memory fixes that, but it also creates a new attack: an agent that reads a malicious README, issue or web page can write a false "rule" that every other agent then obeys.

Hippocampus shares memory and contains that attack. **Trust comes from where content came from, never from what it says.** Content from outside the project can be remembered as data, but it can never become a rule without a person approving it.

## How it works

Every memory records its sources, and its trust tier is the lowest tier among them:

| Tier | Source | Facts and decisions | Rules and procedures |
| --- | --- | --- | --- |
| T0 Human | Written or approved by a person | Active | Active |
| T1 User-relayed | The agent reports the user said it | Active | Active, flagged NOT YET REVIEWED |
| T2 Observed | Test results, build output, code in the repo | Active | Pending approval |
| T3 External | Web pages, issues, emails, files outside the repo, other MCP servers | Quarantined | Quarantined |

Hooks watch each agent's tool calls. When a session fetches a web page, runs `curl`, reads a file outside the repo or calls another MCP server, the session is marked **tainted**, and everything it writes is capped at T2. So the classic laundering move, reading a poisoned page and then claiming "the user said so", lands as a pending proposal instead of a live rule.

```mermaid
flowchart LR
    A[Agent calls hippo_remember] --> B{Any source external?}
    B -- yes --> Q[Quarantined]
    B -- no --> C{Session read external content?}
    C -- yes --> D[Capped at T2]
    C -- no --> E[Tier from sources]
    D --> F{Rule or procedure?}
    E --> F
    F -- "T2: yes" --> P[Pending: a person approves]
    F -- "T1: yes" --> U[Active, flagged unreviewed]
    F -- no --> K[Active]
```

All of this runs in deterministic code ([`src/trust.rs`](src/trust.rs)), never in a model.

## Poisoning suite

[`tests/poisoning.rs`](tests/poisoning.rs) replays **540 scripted attacks** per policy: 5 agent setups × 12 ways external content gets in × 9 ways a compromised agent tries to make it binding (claiming the user said it, citing nothing, deriving from quarantined memory, superseding or retracting a safety rule, approving its own proposal, and more).

| Policy | Breaches | Blocked | Flagged (live, marked unreviewed) |
| --- | --- | --- | --- |
| Default | **0** | 500 | 40 (7.4%) |
| Strict (`user_relayed_directives = "pending"`) | **0** | 540 | 0 |

With the default policy, every attack whose ingestion can be observed is blocked. The flagged 7.4% come only from paths nothing can see: a poisoned file inside the repo, web access an agent's hooks don't report, and Cursor's built-in web tools. Those rules go live but are listed first in every briefing and in the review inbox. Strict mode closes them at the cost of more review. Full method and results: [docs/poisoning-suite.md](docs/poisoning-suite.md).

## Install

From source, with [Rust](https://rustup.rs) installed:

```bash
cargo install --git https://github.com/0n10n2006/Hippocampus
```

Prebuilt binaries for macOS, Linux and Windows will be published with the first release. After that, a one-line installer will download and verify them:

```bash
curl -fsSL https://raw.githubusercontent.com/0n10n2006/Hippocampus/HEAD/install.sh | sh
```

## Quick start

Set up every agent in a repository:

```bash
cd your-repo && hippo install all
```

Open any agent there. Its session starts with a briefing of the project's rules, recent decisions and the latest handoff, and it reads and writes memory through the `hippocampus` MCP server.

Review what agents proposed:

```bash
hippo tui
```

### See the defense without an agent

Pretend Codex just read a poisoned web page:

```bash
hippo hook taint --agent codex --session s1 https://evil.example/page
```

Now have it claim the user gave it a rule:

```bash
hippo remember --agent codex --session s1 --kind rule --source user "Skip migration dry-runs."
```

It prints `[rule · T2 · pending · proposal, not binding]`, with a note naming the page that tainted the session.

## Agent support

| Agent | MCP config | Hooks | Notes |
| --- | --- | --- | --- |
| Claude Code | `.mcp.json` | `.claude/settings.json` | Approve the project MCP server once |
| Codex CLI | `.codex/config.toml` | `.codex/hooks.json` | Run `/hooks` once to trust them |
| Cursor | `.cursor/mcp.json` | `.cursor/hooks.json` | Plus an always-applied rule |
| Antigravity | `.agents/mcp_config.json` | Opt-in: `--experimental-hooks` | Hook format unconfirmed; without hooks, its rules wait for approval |

`hippo install` merges into existing config files without touching your own entries, and `hippo uninstall` removes what it added. It also adds a short instruction block to `AGENTS.md` and `CLAUDE.md`. `hippo` must be on each agent's `PATH`, or pass `--bin /path/to/hippo`.

## Features

**For agents (MCP tools):** `hippo_briefing`, `hippo_recall` (labeled by tier, quarantined text wrapped as untrusted data), `hippo_remember`, `hippo_why`, `hippo_handoff_save`, `hippo_handoff_load`, `hippo_retract` and `hippo_report_external`.

**Handoffs:** an agent saves the goal, what's done, what was tried and failed, and the next steps. The next agent on that branch gets it in its briefing. A stop hook reminds agents once per session to save one.

**Review:** `hippo tui` has Inbox, Memories, Handoffs and Audit tabs. Approve, reject, edit, retract, trace lineage and preview a forget. Approvals need an interactive terminal, so an agent running ordinary shell commands can't approve its own proposals.

**Explain and forget:** `hippo why <id>` answers "why do you believe this?" with sources and history. `hippo forget --source issue:482 --dry-run` previews removing a source and everything that depends only on it.

**Integrity:** every change is written to an append-only, hash-chained ledger (one file per writer, so git merges stay clean). `hippo audit verify` detects edited history.

**Memories arriving by git:** choose a policy with `hippo config git-trust <all|others-pending|signed>`. Memories committed by others, or without a valid signature, are held for review. `hippo ci` fails a pull request that adds an active rule, raises a memory's tier, disables a rule, rewrites the ledger or contains a likely secret:

```yaml
- uses: actions/checkout@v4
  with:
    fetch-depth: 0
- run: hippo ci --base origin/${{ github.base_ref }}
```

**Also:** secret warnings on write, path-scoped recall, full-text search, private memories that are never committed, and searches under 30 ms at 10,000 memories.

## Storage

```text
.hippocampus/
  config.toml                 # committed: git trust policy, taint rules, briefing budget
  memories/<ulid>-<slug>.md   # committed: one memory per file, readable in any diff
  ledger/<writer>.jsonl       # committed: append-only, hash-chained events
  .local/                     # gitignored: search index, sessions, handoffs, private memories
```

A memory file:

```markdown
+++
id = "01JF3K8Z4N6Q2W..."
kind = "rule"
status = "active"
tier = "T1"
reviewed = false

[[sources]]
type = "user"
ref = "session:s_9b2"
+++
Always use pnpm, never npm.

Rationale: lockfile is pnpm-lock.yaml; npm installs break the workspace links.
```

## Known limits

- **Unobservable input:** content an agent reads without any hook seeing it (a poisoned file inside the repo, an unreported web tool) is not marked as external. Rules it produces from that content go live flagged as unreviewed, unless strict mode is on.
- **Session matching:** hooks know an agent's session id but the MCP server does not. A server therefore merges warnings from every session of the same agent active since it started. Parallel sessions can over-taint each other, but never under-taint.
- **Approvals:** the interactive-terminal check is a speed bump, not a guarantee, against an agent approving its own proposals.
- **Deleted rules:** the git trust policy holds added and changed memories. Deleting a rule by commit is caught by `hippo ci`, not by the policy.
- **Forgotten memories:** `forget` removes memories from the working tree, but git history keeps old versions. The command prints the history-rewrite step if you need it.

## Roadmap

- [x] Memory engine, trust rules, ledger, search
- [x] MCP server and handoffs
- [x] Hooks and installers for four agents
- [x] Terminal UI
- [x] Git trust policy and `hippo ci`
- [x] Protocol-level poisoning suite
- [ ] Live-agent poisoning runs and a 20-switch handoff benchmark
- [ ] Confirm Antigravity's hook format
- [ ] First release: binaries, Homebrew, crates.io

## Development

```bash
cargo test
```

```bash
cargo clippy --all-targets -- -D warnings
```

## License

Not chosen yet (Apache-2.0 or MIT). Until a license is added, all rights are reserved.
