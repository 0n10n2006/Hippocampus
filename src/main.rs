use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::process::{Command, ExitCode};

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};

use hippocampus::config::GitTrust;
use hippocampus::hippo::{Hippo, Lineage};
use hippocampus::index::Query;
use hippocampus::model::{Kind, Memory, Source, Status, Tier, Visibility};
use hippocampus::render;
use hippocampus::{Actor, ForgetTarget, RememberInput};

#[derive(Parser)]
#[command(
    name = "hippo",
    version,
    about = "Shared, poison-resistant memory for coding agents"
)]
struct Cli {
    /// Project directory (default: search upward from the current directory).
    #[arg(long, short = 'C', global = true)]
    dir: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create .hippocampus/, its config, .gitignore and the git pre-push hook.
    Init,
    /// Write a memory. Written by you, it is T0 (needs an interactive terminal).
    Remember(RememberArgs),
    /// List memories.
    List(Filters),
    /// Full-text search.
    Search {
        query: Vec<String>,
        /// Only memories whose scope covers this repo-relative path.
        #[arg(long)]
        path: Option<String>,
        #[command(flatten)]
        filters: Filters,
    },
    /// Print one memory.
    Show { id: String },
    /// Explain a memory: sources, lineage, reviews and ledger events.
    Why { id: String },
    /// Terminal UI: inbox, memories, lineage, handoffs, audit, forget.
    Tui,
    /// Pending, unreviewed and quarantined memories.
    Inbox,
    /// Walk the inbox and approve or reject each item (interactive).
    Review,
    /// Approve a memory: it becomes active, reviewed and T0 (interactive).
    Approve { id: String },
    /// Reject a memory (interactive).
    Reject {
        id: String,
        #[arg(long, default_value = "rejected in review")]
        reason: String,
    },
    /// Withdraw a memory.
    Retract {
        id: String,
        #[arg(long)]
        reason: String,
    },
    /// Forget a memory, everything citing a source, or everything with a tag.
    Forget {
        id: Option<String>,
        #[arg(long, conflicts_with_all = ["id", "tag"])]
        source: Option<String>,
        #[arg(long, conflicts_with_all = ["id", "source"])]
        tag: Option<String>,
        /// Show what would be forgotten without changing anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Print the briefing an agent receives at session start.
    Briefing {
        #[arg(long)]
        branch: Option<String>,
        #[arg(long)]
        budget: Option<usize>,
    },
    /// Show the latest handoff for a branch.
    Handoff {
        #[arg(long)]
        branch: Option<String>,
    },
    /// Ledger integrity.
    Audit {
        #[command(subcommand)]
        cmd: AuditCmd,
    },
    /// Project settings.
    Config {
        #[command(subcommand)]
        cmd: ConfigCmd,
    },
    /// Rebuild the local search index from the memory files.
    Reindex,
    /// Upgrade memory files to the current file format.
    Migrate {
        /// Only report; exit non-zero if any file needs migrating.
        #[arg(long)]
        check: bool,
    },
    /// Review gate for pull requests: exit non-zero when a diff adds or changes
    /// directives, raises a memory's tier or status, or rewrites the ledger.
    Ci {
        /// Base to compare against (default: origin/HEAD, else HEAD~1).
        #[arg(long)]
        base: Option<String>,
        #[arg(long, default_value = "HEAD")]
        head: String,
    },
    /// Run the MCP server over stdio (launched by agents).
    Serve {
        /// Which agent launched this server (claude, codex, cursor, antigravity).
        #[arg(long, default_value = "unknown")]
        agent: String,
    },
    /// Configure agents: MCP server, hooks and instructions.
    Install {
        /// claude, codex, cursor, antigravity or all.
        #[arg(required = true)]
        agents: Vec<String>,
        /// Command agents use to run hippo.
        #[arg(long, default_value = "hippo")]
        bin: String,
        /// Also install hooks whose format is not yet confirmed (Antigravity).
        #[arg(long)]
        experimental_hooks: bool,
    },
    /// Remove what `hippo install` added.
    Uninstall {
        #[arg(required = true)]
        agents: Vec<String>,
    },
    /// Hook entry points, called by agents (`hippo hook <agent> <event>`) and git.
    Hook {
        #[command(subcommand)]
        cmd: HookCmd,
    },
}

#[derive(Subcommand)]
enum AuditCmd {
    /// Check every writer's hash chain.
    Verify,
    /// List ledger events, newest first.
    Log {
        /// Only events whose actor contains this (agent name or human:<name>).
        #[arg(long)]
        agent: Option<String>,
        /// Only events from this session id.
        #[arg(long)]
        session: Option<String>,
        /// Only this memory (id prefix).
        #[arg(long)]
        memory: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
}

#[derive(Subcommand)]
enum ConfigCmd {
    /// How memories arriving through git are trusted.
    GitTrust { policy: GitTrust },
    /// Print the config.
    Show,
}

#[derive(Subcommand)]
enum HookCmd {
    /// git pre-push: block the first push of .hippocampus/ until a git trust policy is chosen.
    PrePush,
    /// Self-report external input for a session (fallback for agents without hooks).
    Taint {
        #[arg(long)]
        agent: String,
        #[arg(long)]
        session: String,
        reference: String,
    },
    /// `hippo hook <agent> <event>`, with the agent's JSON payload on stdin.
    #[command(external_subcommand)]
    Agent(Vec<String>),
}

#[derive(Args)]
struct RememberArgs {
    #[arg(long, short)]
    kind: Kind,
    /// Source as type:ref (user, observation:<ref>, tool:<ref>, external:<ref>, memory:<id>). Repeatable.
    #[arg(long = "source", short = 's')]
    sources: Vec<String>,
    #[arg(long, short, default_value = "")]
    rationale: String,
    #[arg(long = "tag")]
    tags: Vec<String>,
    #[arg(long = "scope")]
    scope: Vec<String>,
    #[arg(long)]
    supersedes: Vec<String>,
    /// Keep it in .local/private (never committed).
    #[arg(long)]
    private: bool,
    /// Write as this agent instead of as a person (for scripts and testing).
    #[arg(long)]
    agent: Option<String>,
    /// Agent session id (with --agent).
    #[arg(long, requires = "agent")]
    session: Option<String>,
    statement: Vec<String>,
}

#[derive(Args, Default)]
struct Filters {
    #[arg(long)]
    kind: Vec<Kind>,
    #[arg(long)]
    status: Vec<Status>,
    /// Least-trusted tier to include (e.g. T1 shows T0 and T1).
    #[arg(long)]
    tier: Option<Tier>,
    #[arg(long)]
    agent: Option<String>,
    #[arg(long, default_value_t = 50)]
    limit: usize,
    /// Include retracted and superseded memories.
    #[arg(long)]
    all: bool,
}

impl Filters {
    fn query(&self, text: Option<String>) -> Query {
        let statuses = if self.status.is_empty() && !self.all {
            vec![Status::Active, Status::Pending, Status::Quarantined]
        } else {
            self.status.clone()
        };
        Query {
            text,
            kinds: self.kind.clone(),
            statuses,
            max_tier: self.tier,
            agent: self.agent.clone(),
            limit: self.limit,
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn open(dir: &Option<PathBuf>) -> Result<Hippo> {
    match dir {
        Some(d) => Hippo::discover(d),
        None => Hippo::discover(&std::env::current_dir()?),
    }
}

fn run(cli: Cli) -> Result<ExitCode> {
    match cli.cmd {
        Cmd::Init => {
            let root = match &cli.dir {
                Some(d) => d.clone(),
                None => git_toplevel().unwrap_or(std::env::current_dir()?),
            };
            let h = Hippo::init(&root)?;
            println!("Initialized {}", h.dir.display());
            match install_pre_push(&root) {
                Ok(Some(p)) => println!("Installed git pre-push hook at {}", p.display()),
                Ok(None) => {}
                Err(e) => eprintln!("note: git pre-push hook not installed: {e:#}"),
            }
            println!(
                "Next: `hippo install <claude|codex|cursor|antigravity|all>` (coming in the next milestone)."
            );
        }
        Cmd::Remember(a) => {
            let h = open(&cli.dir)?;
            let actor = match &a.agent {
                Some(agent) => Actor::Agent {
                    agent: agent.clone(),
                    session: a.session.clone().unwrap_or_else(|| "cli".into()),
                },
                None => {
                    require_tty("writing a T0 memory")?;
                    human()
                }
            };
            let statement = a.statement.join(" ");
            let mut input = RememberInput::new(a.kind, statement);
            input.rationale = a.rationale;
            input.tags = a.tags;
            input.scope = a.scope;
            input.supersedes = a.supersedes;
            input.visibility = if a.private {
                Visibility::Private
            } else {
                Visibility::Shared
            };
            for s in &a.sources {
                input.sources.push(Source::parse(s)?);
            }
            let m = h.remember(&actor, input)?;
            println!(
                "{} {}",
                m.id(),
                render::label(m.meta.kind, m.meta.tier, m.meta.status, m.meta.reviewed)
            );
            for n in &m.meta.notes {
                println!("  note: {n}");
            }
        }
        Cmd::List(f) => {
            let h = open(&cli.dir)?;
            let idx = h.index()?;
            print_hits(&idx.search(&f.query(None))?);
            for e in idx.errors()? {
                eprintln!(
                    "warning: skipped malformed memory file {}: {}",
                    e.path.display(),
                    e.error
                );
            }
        }
        Cmd::Search {
            query,
            path,
            filters,
        } => {
            let h = open(&cli.dir)?;
            let mut hits = h.search(&filters.query(Some(query.join(" "))))?;
            if let Some(p) = &path {
                hits.retain(|hit| {
                    h.store
                        .get(&hit.id)
                        .is_ok_and(|m| hippocampus::scope::applies(&m.meta.scope, p))
                });
            }
            print_hits(&hits);
        }
        Cmd::Show { id } => {
            let h = open(&cli.dir)?;
            print!("{}", h.get(&id)?.to_file_string()?);
        }
        Cmd::Why { id } => {
            let h = open(&cli.dir)?;
            print_lineage(&h.why(&id)?);
        }
        Cmd::Inbox => {
            let h = open(&cli.dir)?;
            let items = h.inbox()?;
            if items.is_empty() {
                println!("Inbox empty.");
            }
            for m in items {
                print_memory_line(&m);
            }
        }
        Cmd::Tui => {
            require_tty("the review UI")?;
            let h = open(&cli.dir)?;
            hippocampus::tui::run(h, human())?;
        }
        Cmd::Review => {
            require_tty("reviewing memories")?;
            let h = open(&cli.dir)?;
            review(&h)?;
        }
        Cmd::Approve { id } => {
            require_tty("approving a memory")?;
            let h = open(&cli.dir)?;
            let m = h.get(&id)?;
            print_memory_full(&m);
            if confirm("Approve as T0, active and reviewed?")? {
                let m = h.approve(&human(), m.id())?;
                println!("Approved {}", m.id());
            }
        }
        Cmd::Reject { id, reason } => {
            require_tty("rejecting a memory")?;
            let h = open(&cli.dir)?;
            let m = h.reject(&human(), &id, &reason)?;
            println!("Rejected {}", m.id());
        }
        Cmd::Retract { id, reason } => {
            require_tty("retracting as a person")?;
            let h = open(&cli.dir)?;
            let m = h.retract(&human(), &id, &reason)?;
            println!("Retracted {}", m.id());
        }
        Cmd::Forget {
            id,
            source,
            tag,
            dry_run,
        } => {
            let h = open(&cli.dir)?;
            let target = match (id, source, tag) {
                (Some(id), _, _) => ForgetTarget::Id(id),
                (_, Some(s), _) => ForgetTarget::Source(s),
                (_, _, Some(t)) => ForgetTarget::Tag(t),
                _ => bail!("give a memory id, --source <ref> or --tag <tag>"),
            };
            let plan = h.forget_plan(&target)?;
            for id in &plan.forget {
                let m = h.store.get(id)?;
                println!("forget  {} {}", id, render::one_line(&m.statement));
            }
            for (id, removed) in &plan.trimmed {
                println!(
                    "keep    {} (independent support; removing {})",
                    id,
                    removed.join(", ")
                );
            }
            if dry_run {
                println!("Dry run: nothing changed.");
                return Ok(ExitCode::SUCCESS);
            }
            require_tty("forgetting memories")?;
            if !confirm(&format!(
                "Forget {} and trim {}?",
                plan.forget.len(),
                plan.trimmed.len()
            ))? {
                return Ok(ExitCode::SUCCESS);
            }
            h.forget(&human(), &target)?;
            println!(
                "Done. Files removed from the working tree; tombstone hashes written to the ledger."
            );
            println!(
                "Git history still holds earlier versions. To purge them, rewrite history, for example:"
            );
            for id in &plan.forget {
                println!(
                    "  git filter-repo --path-glob '.hippocampus/memories/{id}*' --invert-paths"
                );
            }
        }
        Cmd::Briefing { branch, budget } => {
            let h = open(&cli.dir)?;
            print!("{}", render::briefing(&h, branch.as_deref(), budget)?.text);
        }
        Cmd::Handoff { branch } => {
            let h = open(&cli.dir)?;
            match h.load_handoff(branch.as_deref())? {
                Some(hd) => print!("{}", hd.render_for_agent()),
                None => println!("No handoff saved for this branch."),
            }
        }
        Cmd::Audit {
            cmd:
                AuditCmd::Log {
                    agent,
                    session,
                    memory,
                    limit,
                },
        } => {
            let h = open(&cli.dir)?;
            let memory = memory.map(|m| m.to_ascii_uppercase());
            let mut events = h.ledger.all_events()?;
            events.reverse();
            let mut shown = 0;
            for (writer, e) in events {
                let actor = &e.body.actor;
                if agent.as_ref().is_some_and(|a| !actor.contains(a.as_str()))
                    || session
                        .as_ref()
                        .is_some_and(|s| !actor.ends_with(&format!(":{s}")))
                    || memory.as_ref().is_some_and(|m| {
                        !e.body
                            .memory_id
                            .as_deref()
                            .unwrap_or("")
                            .starts_with(m.as_str())
                    })
                {
                    continue;
                }
                let detail = e
                    .body
                    .detail
                    .as_ref()
                    .map(|d| d.to_string())
                    .unwrap_or_default();
                println!(
                    "{}  {:<10} {:<26} {:<28} {} [{}#{}]",
                    e.body.ts,
                    format!("{:?}", e.body.op).to_lowercase(),
                    e.body.memory_id.as_deref().unwrap_or("-"),
                    actor,
                    detail,
                    writer,
                    e.body.seq
                );
                shown += 1;
                if shown >= limit {
                    break;
                }
            }
            if shown == 0 {
                println!("No matching events.");
            }
        }
        Cmd::Audit {
            cmd: AuditCmd::Verify,
        } => {
            let h = open(&cli.dir)?;
            let reports = h.audit_verify()?;
            let mut ok = true;
            for r in &reports {
                if r.ok() {
                    println!("ok      {} ({} events)", r.writer, r.events);
                } else {
                    ok = false;
                    println!("BROKEN  {} ({} events)", r.writer, r.events);
                    for p in &r.problems {
                        println!("        {p}");
                    }
                }
            }
            if reports.is_empty() {
                println!("No ledger files yet.");
            }
            if !ok {
                return Ok(ExitCode::FAILURE);
            }
        }
        Cmd::Config { cmd } => {
            let mut h = open(&cli.dir)?;
            match cmd {
                ConfigCmd::GitTrust { policy } => {
                    if policy == GitTrust::Unset {
                        bail!("choose all, others-pending or signed");
                    }
                    h.set_git_trust(&human(), policy)?;
                    println!("git_trust = {}", policy.as_str());
                }
                ConfigCmd::Show => print!("{}", toml::to_string_pretty(&h.config)?),
            }
        }
        Cmd::Serve { agent } => {
            let cwd = std::env::current_dir()?;
            let root = match &cli.dir {
                Some(d) => d.clone(),
                None => Hippo::discover(&cwd).map(|h| h.root).unwrap_or(cwd),
            };
            let mut server = hippocampus::mcp::Server::new(root, &agent);
            let stdin = std::io::stdin();
            server.run(stdin.lock(), std::io::stdout().lock())?;
        }
        Cmd::Install {
            agents,
            bin,
            experimental_hooks,
        } => {
            let root = project_root(&cli.dir)?;
            if Hippo::discover(&root).is_err() {
                Hippo::init(&root)?;
                println!("Initialized {}", root.join(".hippocampus").display());
                if let Ok(Some(p)) = install_pre_push(&root) {
                    println!("Installed git pre-push hook at {}", p.display());
                }
            }
            let opts = hippocampus::install::Options {
                bin,
                experimental_hooks,
            };
            for agent in parse_agents(&agents)? {
                println!("{}:", agent.as_str());
                for c in hippocampus::install::install(&root, agent, &opts)? {
                    println!(
                        "  {}  {}",
                        c.path.strip_prefix(&root).unwrap_or(&c.path).display(),
                        c.what
                    );
                }
                match agent {
                    hippocampus::hooks::Agent::Codex => {
                        println!("  note: open Codex and run /hooks once to trust the new hooks.")
                    }
                    hippocampus::hooks::Agent::Claude => {
                        println!("  note: Claude Code asks once to approve the project MCP server.")
                    }
                    hippocampus::hooks::Agent::Antigravity if !opts.experimental_hooks => println!(
                        "  note: no hooks installed (format unconfirmed); directives from Antigravity wait for approval. \
                         Use --experimental-hooks to try them."
                    ),
                    _ => {}
                }
            }
        }
        Cmd::Uninstall { agents } => {
            let root = project_root(&cli.dir)?;
            for agent in parse_agents(&agents)? {
                println!("{}:", agent.as_str());
                for c in hippocampus::install::uninstall(&root, agent)? {
                    println!(
                        "  {}  {}",
                        c.path.strip_prefix(&root).unwrap_or(&c.path).display(),
                        c.what
                    );
                }
            }
        }
        Cmd::Ci { base, head } => {
            let root = project_root(&cli.dir)?;
            hippocampus::ci::ensure_git(&root)?;
            let base = base.unwrap_or_else(|| hippocampus::ci::default_base(&root));
            println!("Comparing .hippocampus/ between {base} and {head}\n");
            let findings = hippocampus::ci::check(&root, &base, &head)?;
            if !hippocampus::ci::report(&findings) {
                return Ok(ExitCode::FAILURE);
            }
        }
        Cmd::Migrate { check } => {
            let h = open(&cli.dir)?;
            let report = h.migrate(check)?;
            for (path, from) in &report.upgraded {
                println!(
                    "{} format {from} → {}",
                    path.display(),
                    hippocampus::model::FORMAT_VERSION
                );
            }
            for e in &report.errors {
                println!("skipped {}: {}", e.path.display(), e.error);
            }
            println!(
                "{} memory files; {} {}; current format is {}.",
                report.total,
                report.upgraded.len(),
                if check { "need migrating" } else { "migrated" },
                hippocampus::model::FORMAT_VERSION
            );
            if check && !report.upgraded.is_empty() {
                return Ok(ExitCode::FAILURE);
            }
        }
        Cmd::Reindex => {
            let h = open(&cli.dir)?;
            let errors = h.reindex()?;
            let n = h.store.paths()?.len();
            println!("Indexed {} memory files.", n - errors.len());
            for e in errors {
                println!("skipped {}: {}", e.path.display(), e.error);
            }
        }
        Cmd::Hook { cmd } => match cmd {
            HookCmd::PrePush => return pre_push(&cli.dir),
            HookCmd::Agent(args) => return Ok(agent_hook(&args)),
            HookCmd::Taint {
                agent,
                session,
                reference,
            } => {
                let h = open(&cli.dir)?;
                h.taint(&agent, &session, &reference, "self-report", false)?;
                println!("Session {session} marked as having read external content.");
            }
        },
    }
    Ok(ExitCode::SUCCESS)
}

// ------------------------------------------------------------------ helpers

fn project_root(dir: &Option<PathBuf>) -> Result<PathBuf> {
    if let Some(d) = dir {
        return Ok(d.clone());
    }
    let cwd = std::env::current_dir()?;
    Ok(Hippo::discover(&cwd)
        .map(|h| h.root)
        .ok()
        .or_else(git_toplevel)
        .unwrap_or(cwd))
}

fn parse_agents(names: &[String]) -> Result<Vec<hippocampus::hooks::Agent>> {
    let mut out = Vec::new();
    for n in names {
        if n == "all" {
            out.extend(hippocampus::hooks::Agent::ALL);
        } else {
            out.push(n.parse()?);
        }
    }
    out.dedup();
    Ok(out)
}

/// Agent hooks never fail the agent: errors go to stderr, exit code is 0.
fn agent_hook(args: &[String]) -> ExitCode {
    use std::io::Read;
    let (Some(agent), Some(event)) = (args.first(), args.get(1)) else {
        eprintln!("usage: hippo hook <agent> <event>");
        return ExitCode::SUCCESS;
    };
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);
    let cwd = std::env::current_dir().unwrap_or_default();
    let result = agent
        .parse::<hippocampus::hooks::Agent>()
        .and_then(|a| Ok((a, event.parse::<hippocampus::hooks::Event>()?)))
        .and_then(|(a, e)| hippocampus::hooks::run(a, e, &input, &cwd).map(|o| (e, o)));
    match result {
        Ok((_, out)) => {
            if !out.stdout.is_empty() {
                println!("{}", out.stdout);
            }
        }
        Err(e) => {
            eprintln!("hippocampus hook: {e:#}");
            if event.to_ascii_lowercase().contains("readfile") {
                println!("{}", serde_json::json!({ "permission": "allow" }));
            }
        }
    }
    ExitCode::SUCCESS
}

fn human() -> Actor {
    let name = Command::new("git")
        .args(["config", "user.name"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("USER").ok())
        .or_else(|| std::env::var("USERNAME").ok())
        .unwrap_or_else(|| "unknown".into());
    Actor::Human(name)
}

/// Approvals need a person at an interactive terminal. This stops an agent
/// running ordinary shell commands from approving its own proposals; it is a
/// speed bump, not a guarantee.
fn require_tty(what: &str) -> Result<()> {
    if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        Ok(())
    } else {
        bail!("{what} requires an interactive terminal")
    }
}

fn confirm(prompt: &str) -> Result<bool> {
    print!("{prompt} [y/N] ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(matches!(line.trim(), "y" | "Y" | "yes"))
}

fn print_hits(hits: &[hippocampus::index::Hit]) {
    if hits.is_empty() {
        println!("No memories.");
    }
    for h in hits {
        println!(
            "{}  {:<52} {}",
            h.id,
            render::label(h.kind, h.tier, h.status, h.reviewed),
            render::one_line(&h.statement)
        );
    }
}

fn print_memory_line(m: &Memory) {
    println!(
        "{}  {:<52} {}",
        m.id(),
        render::label(m.meta.kind, m.meta.tier, m.meta.status, m.meta.reviewed),
        render::one_line(&m.statement)
    );
}

fn print_memory_full(m: &Memory) {
    print!("{}", render::memory_text(m));
}

fn print_lineage(l: &Lineage) {
    print!("{}", render::lineage_text(l));
}

fn review(h: &Hippo) -> Result<()> {
    let items = h.inbox()?;
    if items.is_empty() {
        println!("Inbox empty.");
        return Ok(());
    }
    let actor = human();
    let stdin = std::io::stdin();
    for (i, m) in items.iter().enumerate() {
        println!("\n({}/{})", i + 1, items.len());
        print_memory_full(m);
        loop {
            print!("[a]pprove  [r]eject  [s]kip  [q]uit > ");
            std::io::stdout().flush()?;
            let mut line = String::new();
            if stdin.lock().read_line(&mut line)? == 0 {
                return Ok(());
            }
            match line.trim() {
                "a" => {
                    h.approve(&actor, m.id())?;
                    println!("approved");
                }
                "r" => {
                    print!("reason (optional) > ");
                    std::io::stdout().flush()?;
                    let mut reason = String::new();
                    stdin.lock().read_line(&mut reason)?;
                    let reason = if reason.trim().is_empty() {
                        "rejected in review"
                    } else {
                        reason.trim()
                    };
                    h.reject(&actor, m.id(), reason)?;
                    println!("rejected");
                }
                "s" | "" => {}
                "q" => return Ok(()),
                _ => continue,
            }
            break;
        }
    }
    Ok(())
}

fn git_toplevel() -> Option<PathBuf> {
    let out = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()))
}

const PRE_PUSH_MARKER: &str = "# hippocampus-managed";

fn install_pre_push(root: &std::path::Path) -> Result<Option<PathBuf>> {
    let out = Command::new("git")
        .current_dir(root)
        .args(["rev-parse", "--git-path", "hooks"])
        .output();
    let Ok(out) = out else { return Ok(None) };
    if !out.status.success() {
        return Ok(None);
    }
    let hooks = root.join(String::from_utf8_lossy(&out.stdout).trim());
    std::fs::create_dir_all(&hooks)?;
    let path = hooks.join("pre-push");
    if path.exists() {
        let existing = std::fs::read_to_string(&path).unwrap_or_default();
        if existing.contains(PRE_PUSH_MARKER) {
            return Ok(Some(path));
        }
        bail!(
            "{} already exists; add `hippo hook pre-push || exit 1` to it",
            path.display()
        );
    }
    let script = format!(
        "#!/bin/sh\n{PRE_PUSH_MARKER}\n# Blocks the first push of .hippocampus/ until a git trust policy is chosen.\n\
         command -v hippo >/dev/null 2>&1 || exit 0\nexec hippo hook pre-push\n"
    );
    std::fs::write(&path, script)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(Some(path))
}

fn pre_push(dir: &Option<PathBuf>) -> Result<ExitCode> {
    let Ok(h) = open(dir) else {
        return Ok(ExitCode::SUCCESS);
    };
    if h.config.git_trust != GitTrust::Unset {
        return Ok(ExitCode::SUCCESS);
    }
    let tracked = Command::new("git")
        .current_dir(&h.root)
        .args([
            "ls-files",
            "--",
            ".hippocampus/memories",
            ".hippocampus/ledger",
        ])
        .output()
        .context("running git ls-files")?;
    let has_memory = String::from_utf8_lossy(&tracked.stdout)
        .lines()
        .any(|l| !l.ends_with(".gitkeep"));
    if !has_memory {
        return Ok(ExitCode::SUCCESS);
    }
    eprintln!(
        "hippocampus: choose how memories that arrive through git are trusted before the first push:\n\
         \n  hippo config git-trust all              keep every memory's recorded tier\
         \n  hippo config git-trust others-pending   hold memories committed by others for review\
         \n  hippo config git-trust signed           trust only memories from signed commits\n"
    );
    Ok(ExitCode::FAILURE)
}
