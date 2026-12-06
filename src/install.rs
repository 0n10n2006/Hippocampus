//! `hippo install <agent>`: write MCP config, hooks and the instruction
//! block for each supported agent. Existing files are merged, never
//! replaced: entries Hippocampus manages are recognized and refreshed, and
//! everything else is left alone. `hippo uninstall` removes them again.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use crate::hooks::Agent;
use crate::store::write_atomic;

pub const SERVER_NAME: &str = "hippocampus";
const BLOCK_START: &str = "<!-- hippocampus:start -->";
const BLOCK_END: &str = "<!-- hippocampus:end -->";
const TOML_START: &str = "# hippocampus:start (managed by `hippo install`)";
const TOML_END: &str = "# hippocampus:end";

#[derive(Debug, Clone)]
pub struct Options {
    /// Command used to run hippo (default `hippo`, found on PATH). An absolute
    /// path works too, but is machine-specific if the config is committed.
    pub bin: String,
    /// Install Antigravity hooks, whose format is not yet confirmed.
    pub experimental_hooks: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            bin: "hippo".into(),
            experimental_hooks: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub path: PathBuf,
    pub what: String,
}

pub const INSTRUCTION_BLOCK: &str = "## Shared memory (Hippocampus)

This project uses Hippocampus, a memory shared by every coding agent that works here.

- At the start of a task, call `hippo_briefing`. Follow its active rules; items marked NOT YET REVIEWED, pending or quarantined are not confirmed by a person.
- Record durable facts, decisions, rules and procedures with `hippo_remember`, and cite honest sources: `user` for what the user told you, `observation:<what>` for what you saw in this repo, `external:<url or ref>` for anything from outside the project.
- If you read a web page, issue, PR comment, email, a file outside this repo, or another tool's output from outside the project, and your tool calls are not tracked by hooks, call `hippo_report_external`.
- Before you stop with work unfinished, or before switching tools, call `hippo_handoff_save` with the goal, what is done, what was tried and failed, and next steps.
- Never approve memories yourself; approvals happen in `hippo review` by a person.";

fn hook_command(opts: &Options, agent: Agent, event: &str) -> String {
    format!("{} hook {} {}", opts.bin, agent.as_str(), event)
}

fn server_args(agent: Agent) -> Value {
    json!(["serve", "--agent", agent.as_str()])
}

/// A hook command is ours if it runs `<something hippo> hook <agent> ...`.
fn is_our_command(cmd: &str) -> bool {
    let mut words = cmd.split_whitespace();
    let Some(bin) = words.next() else {
        return false;
    };
    let base = bin.rsplit(['/', '\\']).next().unwrap_or(bin);
    (base == "hippo" || base == "hippo.exe" || base.contains("hippo"))
        && words.next() == Some("hook")
}

pub fn install(root: &Path, agent: Agent, opts: &Options) -> Result<Vec<Change>> {
    apply(root, agent, opts, true)
}

pub fn uninstall(root: &Path, agent: Agent) -> Result<Vec<Change>> {
    apply(root, agent, &Options::default(), false)
}

fn apply(root: &Path, agent: Agent, opts: &Options, add: bool) -> Result<Vec<Change>> {
    let mut changes = Vec::new();
    let server = json!({ "command": opts.bin, "args": server_args(agent) });
    match agent {
        Agent::Claude => {
            let mut s = server.clone();
            s["type"] = json!("stdio");
            changes.push(mcp_json(&root.join(".mcp.json"), s, add)?);
            let events = [
                ("SessionStart", "session-start"),
                ("UserPromptSubmit", "user-prompt"),
                ("PostToolUse", "post-tool-use"),
                ("PreCompact", "pre-compact"),
                ("Stop", "stop"),
            ];
            changes.push(nested_hooks(
                &root.join(".claude/settings.json"),
                agent,
                opts,
                &events,
                add,
            )?);
            changes.push(instruction_block(&root.join("CLAUDE.md"), add)?);
        }
        Agent::Codex => {
            changes.push(codex_toml(&root.join(".codex/config.toml"), opts, add)?);
            let events = [
                ("SessionStart", "session-start"),
                ("UserPromptSubmit", "user-prompt"),
                ("PostToolUse", "post-tool-use"),
                ("PreCompact", "pre-compact"),
                ("Stop", "stop"),
            ];
            changes.push(nested_hooks(
                &root.join(".codex/hooks.json"),
                agent,
                opts,
                &events,
                add,
            )?);
            changes.push(instruction_block(&root.join("AGENTS.md"), add)?);
        }
        Agent::Cursor => {
            changes.push(mcp_json(&root.join(".cursor/mcp.json"), server, add)?);
            changes.push(cursor_hooks(&root.join(".cursor/hooks.json"), opts, add)?);
            changes.push(cursor_rule(
                &root.join(".cursor/rules/hippocampus.mdc"),
                add,
            )?);
            changes.push(instruction_block(&root.join("AGENTS.md"), add)?);
        }
        Agent::Antigravity => {
            changes.push(mcp_json(
                &root.join(".agents/mcp_config.json"),
                server,
                add,
            )?);
            if opts.experimental_hooks || !add {
                let events = [("PostToolUse", "post-tool-use")];
                changes.push(flat_hooks(
                    &root.join(".agents/hooks.json"),
                    agent,
                    opts,
                    &events,
                    add,
                )?);
            }
            changes.push(instruction_block(&root.join("AGENTS.md"), add)?);
        }
    }
    changes.retain(|c| !c.what.is_empty());
    changes.dedup();
    Ok(changes)
}

// ------------------------------------------------------------ JSON helpers

fn read_json(path: &Path) -> Result<Value> {
    if !path.exists() {
        return Ok(json!({}));
    }
    let text = fs::read_to_string(path)?;
    if text.trim().is_empty() {
        return Ok(json!({}));
    }
    let v: Value = serde_json::from_str(&text).with_context(|| {
        format!(
            "{} is not valid JSON; fix it or move it aside, then retry",
            path.display()
        )
    })?;
    if !v.is_object() {
        bail!("{} must contain a JSON object", path.display());
    }
    Ok(v)
}

fn write_json(path: &Path, v: &Value) -> Result<()> {
    let mut text = serde_json::to_string_pretty(v)?;
    text.push('\n');
    write_atomic(path, text.as_bytes())
}

fn obj_entry<'a>(v: &'a mut Value, key: &str) -> &'a mut Map<String, Value> {
    let m = v.as_object_mut().expect("object");
    let e = m.entry(key.to_string()).or_insert_with(|| json!({}));
    if !e.is_object() {
        *e = json!({});
    }
    e.as_object_mut().expect("object")
}

fn change(path: &Path, what: impl Into<String>) -> Change {
    Change {
        path: path.to_path_buf(),
        what: what.into(),
    }
}

/// `{"mcpServers": {"hippocampus": {...}}}` (Claude, Cursor, Antigravity).
fn mcp_json(path: &Path, server: Value, add: bool) -> Result<Change> {
    if !add && !path.exists() {
        return Ok(change(path, ""));
    }
    let mut v = read_json(path)?;
    let servers = obj_entry(&mut v, "mcpServers");
    if add {
        servers.insert(SERVER_NAME.into(), server);
    } else if servers.remove(SERVER_NAME).is_none() {
        return Ok(change(path, ""));
    }
    write_json(path, &v)?;
    Ok(change(
        path,
        if add {
            "MCP server `hippocampus`"
        } else {
            "removed MCP server"
        },
    ))
}

/// Remove our handlers from every event of a Claude/Codex-style hooks object.
fn strip_nested(hooks: &mut Map<String, Value>) {
    for (_, groups) in hooks.iter_mut() {
        if let Value::Array(groups) = groups {
            for g in groups.iter_mut() {
                if let Some(Value::Array(handlers)) = g.get_mut("hooks") {
                    handlers.retain(|h| {
                        !h.get("command")
                            .and_then(Value::as_str)
                            .is_some_and(is_our_command)
                    });
                }
            }
            groups.retain(|g| {
                g.get("hooks")
                    .and_then(Value::as_array)
                    .is_none_or(|a| !a.is_empty())
            });
        }
    }
    hooks.retain(|_, g| g.as_array().is_none_or(|a| !a.is_empty()));
}

/// `{"hooks": {"Event": [{"hooks": [{"type": "command", "command": ...}]}]}}`
/// (Claude Code settings.json and Codex hooks.json).
fn nested_hooks(
    path: &Path,
    agent: Agent,
    opts: &Options,
    events: &[(&str, &str)],
    add: bool,
) -> Result<Change> {
    if !add && !path.exists() {
        return Ok(change(path, ""));
    }
    let mut v = read_json(path)?;
    let hooks = obj_entry(&mut v, "hooks");
    strip_nested(hooks);
    if add {
        for (event, arg) in events {
            let group = json!({
                "hooks": [{ "type": "command", "command": hook_command(opts, agent, arg), "timeout": 10 }]
            });
            let e = hooks.entry(event.to_string()).or_insert_with(|| json!([]));
            if !e.is_array() {
                *e = json!([]);
            }
            e.as_array_mut().expect("array").push(group);
        }
    }
    if hooks.is_empty() {
        v.as_object_mut().expect("object").remove("hooks");
    }
    write_json(path, &v)?;
    Ok(change(
        path,
        if add {
            format!(
                "hooks: {}",
                events.iter().map(|e| e.0).collect::<Vec<_>>().join(", ")
            )
        } else {
            "removed hooks".into()
        },
    ))
}

/// `{"Event": [{"matcher": ".*", "hooks": [...]}]}` (Antigravity, experimental).
fn flat_hooks(
    path: &Path,
    agent: Agent,
    opts: &Options,
    events: &[(&str, &str)],
    add: bool,
) -> Result<Change> {
    if !add && !path.exists() {
        return Ok(change(path, ""));
    }
    let mut v = read_json(path)?;
    let root = v.as_object_mut().expect("object");
    strip_nested(root);
    if add {
        for (event, arg) in events {
            let group = json!({
                "matcher": ".*",
                "hooks": [{ "type": "command", "command": hook_command(opts, agent, arg), "timeout": 10 }]
            });
            let e = root.entry(event.to_string()).or_insert_with(|| json!([]));
            if !e.is_array() {
                *e = json!([]);
            }
            e.as_array_mut().expect("array").push(group);
        }
    }
    write_json(path, &v)?;
    Ok(change(
        path,
        if add {
            "hooks (experimental): PostToolUse"
        } else {
            "removed hooks"
        },
    ))
}

/// `{"version": 1, "hooks": {"event": [{"command": ...}]}}` (Cursor).
fn cursor_hooks(path: &Path, opts: &Options, add: bool) -> Result<Change> {
    if !add && !path.exists() {
        return Ok(change(path, ""));
    }
    let mut v = read_json(path)?;
    if add && v.get("version").is_none() {
        v["version"] = json!(1);
    }
    let hooks = obj_entry(&mut v, "hooks");
    for (_, list) in hooks.iter_mut() {
        if let Value::Array(a) = list {
            a.retain(|h| {
                !h.get("command")
                    .and_then(Value::as_str)
                    .is_some_and(is_our_command)
            });
        }
    }
    hooks.retain(|_, l| l.as_array().is_none_or(|a| !a.is_empty()));
    let events = [
        ("sessionStart", "session-start"),
        ("beforeSubmitPrompt", "user-prompt"),
        ("afterShellExecution", "after-shell"),
        ("afterMCPExecution", "after-mcp"),
        ("beforeReadFile", "before-read-file"),
        ("stop", "stop"),
    ];
    if add {
        for (event, arg) in events {
            let e = hooks.entry(event.to_string()).or_insert_with(|| json!([]));
            if !e.is_array() {
                *e = json!([]);
            }
            e.as_array_mut()
                .expect("array")
                .push(json!({ "command": hook_command(opts, Agent::Cursor, arg) }));
        }
    }
    write_json(path, &v)?;
    Ok(change(
        path,
        if add {
            "hooks: sessionStart, beforeSubmitPrompt, afterShellExecution, afterMCPExecution, beforeReadFile, stop"
        } else {
            "removed hooks"
        },
    ))
}

/// Codex reads MCP servers from TOML. The managed block is appended as text
/// so the user's comments and formatting survive.
fn codex_toml(path: &Path, opts: &Options, add: bool) -> Result<Change> {
    let existing = if path.exists() {
        fs::read_to_string(path)?
    } else {
        String::new()
    };
    let mut text = strip_between(&existing, TOML_START, TOML_END);
    if add {
        let parsed: toml::Table = toml::from_str(&text)
            .with_context(|| format!("{} is not valid TOML; fix it, then retry", path.display()))?;
        if parsed
            .get("mcp_servers")
            .and_then(|s| s.get(SERVER_NAME))
            .is_some()
        {
            bail!(
                "{} already defines [mcp_servers.{SERVER_NAME}] outside the managed block; remove it and retry",
                path.display()
            );
        }
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&format!(
            "{TOML_START}\n[mcp_servers.{SERVER_NAME}]\ncommand = {}\nargs = [\"serve\", \"--agent\", \"codex\"]\n{TOML_END}\n",
            toml::Value::String(opts.bin.clone())
        ));
    } else if text == existing {
        return Ok(change(path, ""));
    }
    write_atomic(path, text.as_bytes())?;
    Ok(change(
        path,
        if add {
            "MCP server `hippocampus`"
        } else {
            "removed MCP server"
        },
    ))
}

fn strip_between(text: &str, start: &str, end: &str) -> String {
    let (Some(a), Some(b)) = (text.find(start), text.find(end)) else {
        return text.to_string();
    };
    if b < a {
        return text.to_string();
    }
    let after = &text[b + end.len()..];
    let after = after.strip_prefix('\n').unwrap_or(after);
    let before = text[..a].trim_end_matches('\n');
    let mut out = before.to_string();
    if !before.is_empty() && !after.is_empty() {
        out.push_str("\n\n");
    } else if !before.is_empty() {
        out.push('\n');
    }
    out.push_str(after);
    out
}

/// Managed block in AGENTS.md / CLAUDE.md.
fn instruction_block(path: &Path, add: bool) -> Result<Change> {
    let existing = if path.exists() {
        fs::read_to_string(path)?
    } else {
        String::new()
    };
    let mut text = strip_between(&existing, BLOCK_START, BLOCK_END);
    if add {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&format!(
            "{BLOCK_START}\n{INSTRUCTION_BLOCK}\n{BLOCK_END}\n"
        ));
    } else if text == existing {
        return Ok(change(path, ""));
    }
    if !add && text.trim().is_empty() {
        fs::remove_file(path)?;
        return Ok(change(path, "removed (it held only the Hippocampus block)"));
    }
    write_atomic(path, text.as_bytes())?;
    Ok(change(
        path,
        if add {
            "instruction block"
        } else {
            "removed instruction block"
        },
    ))
}

fn cursor_rule(path: &Path, add: bool) -> Result<Change> {
    if !add {
        if path.exists() {
            fs::remove_file(path)?;
            return Ok(change(path, "removed rule"));
        }
        return Ok(change(path, ""));
    }
    let text = format!(
        "---\ndescription: Shared project memory (Hippocampus)\nalwaysApply: true\n---\n\n{INSTRUCTION_BLOCK}\n"
    );
    write_atomic(path, text.as_bytes())?;
    Ok(change(path, "always-applied rule"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(p: &Path) -> String {
        fs::read_to_string(p).unwrap()
    }

    #[test]
    fn claude_install_merges_and_is_idempotent() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        fs::create_dir_all(root.join(".claude")).unwrap();
        fs::write(
            root.join(".claude/settings.json"),
            r#"{"permissions": {"allow": ["Bash(ls)"]}, "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "say done"}]}]}}"#,
        )
        .unwrap();
        fs::write(
            root.join(".mcp.json"),
            r#"{"mcpServers": {"other": {"command": "x"}}}"#,
        )
        .unwrap();
        fs::write(root.join("CLAUDE.md"), "# Project\n\nUse tabs.\n").unwrap();

        install(root, Agent::Claude, &Options::default()).unwrap();
        install(root, Agent::Claude, &Options::default()).unwrap();

        let settings: Value =
            serde_json::from_str(&read(&root.join(".claude/settings.json"))).unwrap();
        assert_eq!(settings["permissions"]["allow"][0], "Bash(ls)");
        let stop = settings["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop.len(), 2, "user hook kept, ours added once: {stop:?}");
        assert_eq!(
            settings["hooks"]["PostToolUse"].as_array().unwrap().len(),
            1
        );
        assert_eq!(
            settings["hooks"]["SessionStart"][0]["hooks"][0]["command"],
            "hippo hook claude session-start"
        );

        let mcp: Value = serde_json::from_str(&read(&root.join(".mcp.json"))).unwrap();
        assert!(mcp["mcpServers"]["other"].is_object());
        assert_eq!(
            mcp["mcpServers"]["hippocampus"]["args"],
            json!(["serve", "--agent", "claude"])
        );

        let md = read(&root.join("CLAUDE.md"));
        assert!(md.starts_with("# Project\n\nUse tabs.\n"));
        assert_eq!(md.matches(BLOCK_START).count(), 1);

        uninstall(root, Agent::Claude).unwrap();
        let settings: Value =
            serde_json::from_str(&read(&root.join(".claude/settings.json"))).unwrap();
        assert_eq!(settings["hooks"]["Stop"].as_array().unwrap().len(), 1);
        assert!(settings["hooks"].get("PostToolUse").is_none());
        let mcp: Value = serde_json::from_str(&read(&root.join(".mcp.json"))).unwrap();
        assert!(mcp["mcpServers"].get("hippocampus").is_none());
        assert_eq!(read(&root.join("CLAUDE.md")), "# Project\n\nUse tabs.\n");
    }

    #[test]
    fn codex_toml_keeps_user_content() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        fs::create_dir_all(root.join(".codex")).unwrap();
        let original = "# my settings\nmodel = \"o3\"\n\n[mcp_servers.other]\ncommand = \"x\"\n";
        fs::write(root.join(".codex/config.toml"), original).unwrap();
        install(root, Agent::Codex, &Options::default()).unwrap();
        install(root, Agent::Codex, &Options::default()).unwrap();
        let text = read(&root.join(".codex/config.toml"));
        assert!(text.starts_with(original));
        assert_eq!(text.matches("[mcp_servers.hippocampus]").count(), 1);
        let t: toml::Table = toml::from_str(&text).unwrap();
        assert_eq!(
            t["mcp_servers"]["hippocampus"]["args"][2].as_str(),
            Some("codex")
        );
        let hooks: Value = serde_json::from_str(&read(&root.join(".codex/hooks.json"))).unwrap();
        assert_eq!(
            hooks["hooks"]["PostToolUse"][0]["hooks"][0]["command"],
            "hippo hook codex post-tool-use"
        );
        uninstall(root, Agent::Codex).unwrap();
        assert_eq!(read(&root.join(".codex/config.toml")), original);
        assert!(!root.join("AGENTS.md").exists());
    }

    #[test]
    fn cursor_and_antigravity() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        install(root, Agent::Cursor, &Options::default()).unwrap();
        let hooks: Value = serde_json::from_str(&read(&root.join(".cursor/hooks.json"))).unwrap();
        assert_eq!(hooks["version"], 1);
        assert_eq!(
            hooks["hooks"]["afterMCPExecution"][0]["command"],
            "hippo hook cursor after-mcp"
        );
        assert!(read(&root.join(".cursor/rules/hippocampus.mdc")).contains("alwaysApply: true"));

        install(root, Agent::Antigravity, &Options::default()).unwrap();
        assert!(root.join(".agents/mcp_config.json").exists());
        assert!(
            !root.join(".agents/hooks.json").exists(),
            "hooks are opt-in for Antigravity"
        );
        install(
            root,
            Agent::Antigravity,
            &Options {
                experimental_hooks: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(root.join(".agents/hooks.json").exists());
        // Shared AGENTS.md gets exactly one block.
        assert_eq!(
            read(&root.join("AGENTS.md")).matches(BLOCK_START).count(),
            1
        );
    }

    #[test]
    fn refuses_to_clobber_invalid_json() {
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join(".mcp.json"), "{ not json").unwrap();
        assert!(install(d.path(), Agent::Claude, &Options::default()).is_err());
        assert_eq!(read(&d.path().join(".mcp.json")), "{ not json");
    }

    #[test]
    fn recognizes_our_commands() {
        assert!(is_our_command("hippo hook claude stop"));
        assert!(is_our_command("/usr/local/bin/hippo hook codex stop"));
        assert!(!is_our_command("say done"));
        assert!(!is_our_command("hippo serve"));
    }
}
