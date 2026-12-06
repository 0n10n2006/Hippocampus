//! `hippo tui`: review and audit in the terminal.
//!
//! Tabs: Inbox (default), Memories, Handoffs, Audit. From a memory, `enter`
//! opens its lineage (Why) and `F` previews forgetting it. Key handling is
//! separate from drawing and from the terminal, so it is testable.

use std::path::PathBuf;

use anyhow::Result;
use ratatui::Frame;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, List, ListItem, ListState, Paragraph, Tabs, Wrap};

use crate::hippo::{ForgetPlan, ForgetTarget, Handoff, Hippo};
use crate::ledger::{ChainReport, Event as LedgerEvent};
use crate::model::{Kind, Memory, Status};
use crate::render;
use crate::trust::Actor;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Inbox,
    Memories,
    Handoffs,
    Audit,
}

const TABS: [Tab; 4] = [Tab::Inbox, Tab::Memories, Tab::Handoffs, Tab::Audit];

impl Tab {
    fn title(self) -> &'static str {
        match self {
            Tab::Inbox => "1 Inbox",
            Tab::Memories => "2 Memories",
            Tab::Handoffs => "3 Handoffs",
            Tab::Audit => "4 Audit",
        }
    }
}

/// Overlays drawn on top of the tabs; `esc` closes the top one.
pub enum Overlay {
    Why {
        id: String,
        lines: Vec<String>,
        state: ListState,
    },
    Forget {
        id: String,
        plan: ForgetPlan,
        lines: Vec<String>,
    },
    Handoff {
        text: String,
        scroll: u16,
    },
    Confirm {
        prompt: String,
        action: Pending,
    },
    Input {
        prompt: String,
        text: String,
        action: InputAction,
    },
}

pub enum Pending {
    Forget(String),
    DeleteHandoff(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum InputAction {
    Search,
    Reject,
    Retract,
    AuditFilter,
}

/// Something the event loop must do outside the app (needs the terminal).
#[derive(Debug, PartialEq, Eq)]
pub enum Effect {
    Edit(PathBuf),
}

const STATUS_FILTERS: [Option<Status>; 7] = [
    None, // live: active, pending, quarantined
    Some(Status::Active),
    Some(Status::Pending),
    Some(Status::Quarantined),
    Some(Status::Retracted),
    Some(Status::Superseded),
    None, // all (index 6)
];

pub struct App {
    h: Hippo,
    actor: Actor,
    pub tab: Tab,
    pub inbox: Vec<Memory>,
    all: Vec<Memory>,
    pub memories: Vec<Memory>,
    handoffs: Vec<(Handoff, usize)>,
    reports: Vec<ChainReport>,
    events: Vec<(String, LedgerEvent)>,
    audit_filter: String,
    search: String,
    kind_filter: Option<Kind>,
    status_filter: usize,
    lists: [ListState; 4],
    pub overlays: Vec<Overlay>,
    pub message: String,
    pub quit: bool,
}

impl App {
    pub fn new(h: Hippo, actor: Actor) -> Result<Self> {
        let mut app = Self {
            h,
            actor,
            tab: Tab::Inbox,
            inbox: vec![],
            all: vec![],
            memories: vec![],
            handoffs: vec![],
            reports: vec![],
            events: vec![],
            audit_filter: String::new(),
            search: String::new(),
            kind_filter: None,
            status_filter: 0,
            lists: Default::default(),
            overlays: vec![],
            message: String::new(),
            quit: false,
        };
        app.reload()?;
        Ok(app)
    }

    /// Re-read everything from disk.
    pub fn reload(&mut self) -> Result<()> {
        self.inbox = self.h.inbox()?;
        let mut all = self.h.load_effective()?;
        all.sort_by(|a, b| b.meta.id.cmp(&a.meta.id));
        self.all = all;
        self.apply_filters();
        self.handoffs = self.h.list_handoffs()?;
        self.reports = self.h.audit_verify()?;
        let mut events = self.h.ledger.all_events()?;
        events.reverse();
        self.events = events;
        for (i, len) in [
            self.inbox.len(),
            self.memories.len(),
            self.handoffs.len(),
            self.filtered_events().len(),
        ]
        .into_iter()
        .enumerate()
        {
            let l = &mut self.lists[i];
            match (len, l.selected()) {
                (0, _) => l.select(None),
                (n, Some(s)) if s >= n => l.select(Some(n - 1)),
                (_, None) => l.select(Some(0)),
                _ => {}
            }
        }
        Ok(())
    }

    fn apply_filters(&mut self) {
        let q = self.search.to_lowercase();
        let status = STATUS_FILTERS[self.status_filter];
        self.memories = self
            .all
            .iter()
            .filter(|m| self.kind_filter.is_none_or(|k| m.meta.kind == k))
            .filter(|m| match (self.status_filter, status) {
                (0, _) => m.meta.status.is_live(),
                (6, _) => true,
                (_, Some(s)) => m.meta.status == s,
                _ => true,
            })
            .filter(|m| {
                q.is_empty()
                    || m.statement.to_lowercase().contains(&q)
                    || m.rationale.to_lowercase().contains(&q)
            })
            .cloned()
            .collect();
    }

    fn filtered_events(&self) -> Vec<&(String, LedgerEvent)> {
        let f = self.audit_filter.to_lowercase();
        self.events
            .iter()
            .filter(|(w, e)| {
                f.is_empty()
                    || e.body.actor.to_lowercase().contains(&f)
                    || w.to_lowercase().contains(&f)
            })
            .collect()
    }

    fn tab_index(&self) -> usize {
        TABS.iter().position(|t| *t == self.tab).unwrap_or(0)
    }

    fn list_len(&self) -> usize {
        match self.tab {
            Tab::Inbox => self.inbox.len(),
            Tab::Memories => self.memories.len(),
            Tab::Handoffs => self.handoffs.len(),
            Tab::Audit => self.filtered_events().len(),
        }
    }

    pub fn selected_memory(&self) -> Option<&Memory> {
        let i = self.lists[self.tab_index()].selected()?;
        match self.tab {
            Tab::Inbox => self.inbox.get(i),
            Tab::Memories => self.memories.get(i),
            _ => None,
        }
    }

    fn move_selection(state: &mut ListState, len: usize, delta: isize) {
        if len == 0 {
            state.select(None);
            return;
        }
        let cur = state.selected().unwrap_or(0) as isize;
        state.select(Some((cur + delta).clamp(0, len as isize - 1) as usize));
    }

    // -------------------------------------------------------------- actions

    fn run(&mut self, f: impl FnOnce(&Hippo, &Actor) -> Result<String>) {
        self.message = match f(&self.h, &self.actor) {
            Ok(m) => m,
            Err(e) => format!("error: {e:#}"),
        };
        if let Err(e) = self.reload() {
            self.message = format!("error reloading: {e:#}");
        }
    }

    fn open_why(&mut self, id: &str) {
        match self.h.why(id) {
            Ok(l) => {
                let lines: Vec<String> =
                    render::lineage_text(&l).lines().map(String::from).collect();
                let mut state = ListState::default();
                state.select(Some(0));
                self.overlays.push(Overlay::Why {
                    id: l.memory.id().to_string(),
                    lines,
                    state,
                });
            }
            Err(e) => self.message = format!("error: {e:#}"),
        }
    }

    fn open_forget(&mut self, id: &str) {
        match self.h.forget_plan(&ForgetTarget::Id(id.to_string())) {
            Ok(plan) => {
                let mut lines = vec!["Dry run. These memories would be forgotten:".to_string()];
                for f in &plan.forget {
                    let s = self
                        .h
                        .store
                        .get(f)
                        .map(|m| render::one_line(&m.statement))
                        .unwrap_or_default();
                    lines.push(format!("  forget  {f}  {s}"));
                }
                if !plan.trimmed.is_empty() {
                    lines
                        .push("These survive on independent support, with lineage trimmed:".into());
                    for (k, r) in &plan.trimmed {
                        lines.push(format!("  keep    {k}  (removing {})", r.join(", ")));
                    }
                }
                lines.push(String::new());
                lines.push("Files are removed and tombstones written to the ledger. Git history keeps old versions.".into());
                lines.push("Press y to forget, esc to cancel.".into());
                self.overlays.push(Overlay::Forget {
                    id: id.to_string(),
                    plan,
                    lines,
                });
            }
            Err(e) => self.message = format!("error: {e:#}"),
        }
    }

    /// Handle one key. Returns an effect the event loop must perform.
    pub fn on_key(&mut self, key: KeyEvent) -> Option<Effect> {
        if key.kind != KeyEventKind::Press {
            return None;
        }
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.quit = true;
            return None;
        }
        if !self.overlays.is_empty() {
            return self.on_overlay_key(key);
        }
        self.message.clear();
        let len = self.list_len();
        let idx = self.tab_index();
        match key.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('1') => self.tab = Tab::Inbox,
            KeyCode::Char('2') => self.tab = Tab::Memories,
            KeyCode::Char('3') => self.tab = Tab::Handoffs,
            KeyCode::Char('4') => self.tab = Tab::Audit,
            KeyCode::Tab => self.tab = TABS[(idx + 1) % TABS.len()],
            KeyCode::BackTab => self.tab = TABS[(idx + TABS.len() - 1) % TABS.len()],
            KeyCode::Down | KeyCode::Char('j') => {
                Self::move_selection(&mut self.lists[idx], len, 1)
            }
            KeyCode::Up | KeyCode::Char('k') => Self::move_selection(&mut self.lists[idx], len, -1),
            KeyCode::PageDown => Self::move_selection(&mut self.lists[idx], len, 10),
            KeyCode::PageUp => Self::move_selection(&mut self.lists[idx], len, -10),
            KeyCode::Home | KeyCode::Char('g') => {
                Self::move_selection(&mut self.lists[idx], len, -(len as isize))
            }
            KeyCode::End | KeyCode::Char('G') => {
                Self::move_selection(&mut self.lists[idx], len, len as isize)
            }
            KeyCode::Char('R') => self.run(|_, _| Ok("Reloaded.".into())),
            _ => return self.on_tab_key(key),
        }
        None
    }

    fn on_tab_key(&mut self, key: KeyEvent) -> Option<Effect> {
        let selected_id = self.selected_memory().map(|m| m.id().to_string());
        match (self.tab, key.code) {
            (Tab::Inbox | Tab::Memories, KeyCode::Enter) => {
                if let Some(id) = selected_id {
                    self.open_why(&id);
                }
            }
            (Tab::Inbox | Tab::Memories, KeyCode::Char('a' | 't')) => {
                if let Some(id) = selected_id {
                    self.run(|h, a| {
                        h.approve(a, &id)
                            .map(|m| format!("Approved {} (T0, active, reviewed).", m.id()))
                    });
                }
            }
            (Tab::Inbox | Tab::Memories, KeyCode::Char('r')) if selected_id.is_some() => {
                self.overlays.push(Overlay::Input {
                    prompt: "Reject: reason (enter to confirm)".into(),
                    text: String::new(),
                    action: InputAction::Reject,
                });
            }
            (Tab::Inbox | Tab::Memories, KeyCode::Char('x')) if selected_id.is_some() => {
                self.overlays.push(Overlay::Input {
                    prompt: "Retract: reason (enter to confirm)".into(),
                    text: String::new(),
                    action: InputAction::Retract,
                });
            }
            (Tab::Inbox | Tab::Memories, KeyCode::Char('e')) => {
                if let Some(id) = selected_id {
                    match self.h.store.find_path(&id) {
                        Ok(Some(p)) => return Some(Effect::Edit(p)),
                        _ => self.message = "error: file not found".into(),
                    }
                }
            }
            (Tab::Inbox | Tab::Memories, KeyCode::Char('F')) => {
                if let Some(id) = selected_id {
                    self.open_forget(&id);
                }
            }
            (Tab::Memories, KeyCode::Char('/')) => self.overlays.push(Overlay::Input {
                prompt: "Search (enter to apply, empty to clear)".into(),
                text: self.search.clone(),
                action: InputAction::Search,
            }),
            (Tab::Memories, KeyCode::Char('f')) => {
                self.kind_filter = match self.kind_filter {
                    None => Some(Kind::Rule),
                    Some(Kind::Rule) => Some(Kind::Procedure),
                    Some(Kind::Procedure) => Some(Kind::Decision),
                    Some(Kind::Decision) => Some(Kind::Fact),
                    Some(Kind::Fact) => None,
                };
                self.apply_filters();
                self.lists[1].select((!self.memories.is_empty()).then_some(0));
            }
            (Tab::Memories, KeyCode::Char('s')) => {
                self.status_filter = (self.status_filter + 1) % STATUS_FILTERS.len();
                self.apply_filters();
                self.lists[1].select((!self.memories.is_empty()).then_some(0));
            }
            (Tab::Handoffs, KeyCode::Enter) => {
                if let Some((h, _)) = self.lists[2].selected().and_then(|i| self.handoffs.get(i)) {
                    self.overlays.push(Overlay::Handoff {
                        text: h.render_for_agent(),
                        scroll: 0,
                    });
                }
            }
            (Tab::Handoffs, KeyCode::Char('d')) => {
                if let Some((h, _)) = self.lists[2].selected().and_then(|i| self.handoffs.get(i)) {
                    self.overlays.push(Overlay::Confirm {
                        prompt: format!(
                            "Delete the handoff for {} and its history? (y/n)",
                            h.branch
                        ),
                        action: Pending::DeleteHandoff(h.branch.clone()),
                    });
                }
            }
            (Tab::Audit, KeyCode::Char('v')) => self.run(|h, _| {
                let reports = h.audit_verify()?;
                let broken = reports.iter().filter(|r| !r.ok()).count();
                Ok(if broken == 0 {
                    format!("All {} ledger chains verify.", reports.len())
                } else {
                    format!("{broken} ledger chain(s) BROKEN; see the top of this tab.")
                })
            }),
            (Tab::Audit, KeyCode::Char('/')) => self.overlays.push(Overlay::Input {
                prompt: "Filter by agent, session or writer".into(),
                text: self.audit_filter.clone(),
                action: InputAction::AuditFilter,
            }),
            _ => {}
        }
        None
    }

    fn on_overlay_key(&mut self, key: KeyEvent) -> Option<Effect> {
        let top = self.overlays.last_mut()?;
        match top {
            Overlay::Input { text, action, .. } => match key.code {
                KeyCode::Esc => {
                    self.overlays.pop();
                }
                KeyCode::Backspace => {
                    text.pop();
                }
                KeyCode::Char(c) => text.push(c),
                KeyCode::Enter => {
                    let (text, action) = (text.trim().to_string(), *action);
                    self.overlays.pop();
                    self.submit_input(action, text);
                }
                _ => {}
            },
            Overlay::Confirm { .. } => {
                if key.code == KeyCode::Char('y') {
                    if let Some(Overlay::Confirm { action, .. }) = self.overlays.pop() {
                        match action {
                            Pending::Forget(id) => self.run(|h, a| {
                                let plan = h.forget(a, &ForgetTarget::Id(id.clone()))?;
                                Ok(format!(
                                    "Forgot {} memories; trimmed {}.",
                                    plan.forget.len(),
                                    plan.trimmed.len()
                                ))
                            }),
                            Pending::DeleteHandoff(b) => self.run(|h, _| {
                                h.delete_handoff(&b)
                                    .map(|_| format!("Deleted handoff for {b}."))
                            }),
                        }
                    }
                } else if matches!(key.code, KeyCode::Char('n') | KeyCode::Esc) {
                    self.overlays.pop();
                }
            }
            Overlay::Forget { id, .. } => match key.code {
                KeyCode::Char('y') => {
                    let id = id.clone();
                    self.overlays.pop();
                    self.overlays.push(Overlay::Confirm {
                        prompt: format!(
                            "Really forget {id} and the memories that depend only on it? (y/n)"
                        ),
                        action: Pending::Forget(id),
                    });
                }
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('n') => {
                    self.overlays.pop();
                }
                _ => {}
            },
            Overlay::Handoff { scroll, .. } => match key.code {
                KeyCode::Down | KeyCode::Char('j') => *scroll = scroll.saturating_add(1),
                KeyCode::Up | KeyCode::Char('k') => *scroll = scroll.saturating_sub(1),
                KeyCode::Esc | KeyCode::Char('q') => {
                    self.overlays.pop();
                }
                _ => {}
            },
            Overlay::Why { lines, state, id } => match key.code {
                KeyCode::Down | KeyCode::Char('j') => Self::move_selection(state, lines.len(), 1),
                KeyCode::Up | KeyCode::Char('k') => Self::move_selection(state, lines.len(), -1),
                KeyCode::Esc | KeyCode::Char('q') => {
                    self.overlays.pop();
                }
                KeyCode::Enter => {
                    // Jump to a memory id on the selected line.
                    let line = state
                        .selected()
                        .and_then(|i| lines.get(i))
                        .cloned()
                        .unwrap_or_default();
                    let current = id.clone();
                    if let Some(target) = find_ulid(&line).filter(|t| *t != current) {
                        self.open_why(&target);
                    }
                }
                _ => {}
            },
        }
        None
    }

    fn submit_input(&mut self, action: InputAction, text: String) {
        let id = self.selected_memory().map(|m| m.id().to_string());
        match action {
            InputAction::Search => {
                self.search = text;
                self.apply_filters();
                self.lists[1].select((!self.memories.is_empty()).then_some(0));
            }
            InputAction::AuditFilter => {
                self.audit_filter = text;
                let n = self.filtered_events().len();
                self.lists[3].select((n > 0).then_some(0));
            }
            InputAction::Reject => {
                if let Some(id) = id {
                    let reason = if text.is_empty() {
                        "rejected in review".to_string()
                    } else {
                        text
                    };
                    self.run(|h, a| {
                        h.reject(a, &id, &reason)
                            .map(|m| format!("Rejected {}.", m.id()))
                    });
                }
            }
            InputAction::Retract => {
                if let Some(id) = id {
                    let reason = if text.is_empty() {
                        "retracted in review".to_string()
                    } else {
                        text
                    };
                    self.run(|h, a| {
                        h.retract(a, &id, &reason)
                            .map(|m| format!("Retracted {}.", m.id()))
                    });
                }
            }
        }
    }

    // --------------------------------------------------------------- drawing

    pub fn draw(&mut self, f: &mut Frame) {
        let [header, body, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(2),
        ])
        .areas(f.area());

        let titles: Vec<Line> = TABS
            .iter()
            .map(|t| {
                let n = match t {
                    Tab::Inbox => format!(" ({})", self.inbox.len()),
                    _ => String::new(),
                };
                Line::from(format!("{}{n}", t.title()))
            })
            .collect();
        let tabs = Tabs::new(titles)
            .select(self.tab_index())
            .highlight_style(Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED))
            .divider(" ");
        let [t_left, t_right] =
            Layout::horizontal([Constraint::Min(10), Constraint::Length(14)]).areas(header);
        f.render_widget(tabs, t_left);
        f.render_widget(
            Paragraph::new("hippocampus").style(Style::new().fg(Color::DarkGray)),
            t_right,
        );

        match self.tab {
            Tab::Inbox | Tab::Memories => self.draw_memories(f, body),
            Tab::Handoffs => self.draw_handoffs(f, body),
            Tab::Audit => self.draw_audit(f, body),
        }

        let help = match (self.overlays.last(), self.tab) {
            (Some(Overlay::Why { .. }), _) => "↑↓ move  enter jump to memory  esc back",
            (Some(Overlay::Forget { .. }), _) => "y forget  esc cancel",
            (Some(Overlay::Handoff { .. }), _) => "↑↓ scroll  esc back",
            (Some(Overlay::Confirm { .. }), _) => "y confirm  n cancel",
            (Some(Overlay::Input { .. }), _) => "type  enter confirm  esc cancel",
            (None, Tab::Inbox) => {
                "a approve  r reject  e edit  t promote T0  enter why  F forget  x retract  q quit"
            }
            (None, Tab::Memories) => {
                "/ search  f kind  s status  a approve  r reject  x retract  e edit  enter why  F forget"
            }
            (None, Tab::Handoffs) => "enter view  d delete  tab switch  q quit",
            (None, Tab::Audit) => "v verify  / filter  tab switch  q quit",
        };
        let msg_style = if self.message.starts_with("error") {
            Style::new().fg(Color::Red)
        } else {
            Style::new().fg(Color::Green)
        };
        f.render_widget(
            Paragraph::new(vec![
                Line::from(Span::styled(self.message.clone(), msg_style)),
                Line::from(Span::styled(help, Style::new().fg(Color::DarkGray))),
            ]),
            footer,
        );

        if let Some(overlay) = self.overlays.last_mut() {
            draw_overlay(f, body, overlay);
        }
    }

    fn draw_memories(&mut self, f: &mut Frame, area: Rect) {
        let [left, right] =
            Layout::horizontal([Constraint::Percentage(55), Constraint::Percentage(45)])
                .areas(area);
        let idx = self.tab_index();
        let items: &[Memory] = if self.tab == Tab::Inbox {
            &self.inbox
        } else {
            &self.memories
        };
        let rows: Vec<ListItem> = items.iter().map(memory_row).collect();
        let title = if self.tab == Tab::Inbox {
            " Pending, unreviewed and quarantined ".to_string()
        } else {
            let status = match self.status_filter {
                0 => "live".to_string(),
                6 => "all".to_string(),
                i => STATUS_FILTERS[i].map(|s| s.to_string()).unwrap_or_default(),
            };
            let kind = self
                .kind_filter
                .map(|k| k.to_string())
                .unwrap_or_else(|| "all kinds".into());
            let search = if self.search.is_empty() {
                String::new()
            } else {
                format!(", \"{}\"", self.search)
            };
            format!(" Memories ({}): {status}, {kind}{search} ", items.len())
        };
        let empty = rows.is_empty();
        let list = List::new(rows)
            .block(Block::bordered().title(title))
            .highlight_style(Style::new().add_modifier(Modifier::REVERSED));
        f.render_stateful_widget(list, left, &mut self.lists[idx]);
        if empty {
            let msg = if self.tab == Tab::Inbox {
                "Inbox empty. Nothing needs review."
            } else {
                "No memories match."
            };
            f.render_widget(
                Paragraph::new(msg).style(Style::new().fg(Color::DarkGray)),
                inner(left),
            );
        }
        let detail = self
            .selected_memory()
            .map(render::memory_text)
            .unwrap_or_default();
        f.render_widget(
            Paragraph::new(detail)
                .wrap(Wrap { trim: false })
                .block(Block::bordered().title(" Detail ")),
            right,
        );
    }

    fn draw_handoffs(&mut self, f: &mut Frame, area: Rect) {
        let rows: Vec<ListItem> = self
            .handoffs
            .iter()
            .map(|(h, n)| {
                ListItem::new(Line::from(vec![
                    Span::styled(
                        format!("{:<24} ", h.branch),
                        Style::new().add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(format!("{}  ", render::one_line(&h.goal))),
                    Span::styled(
                        format!("by {} at {} · {n} older", h.agent, h.saved_at),
                        Style::new().fg(Color::DarkGray),
                    ),
                ]))
            })
            .collect();
        let empty = rows.is_empty();
        f.render_stateful_widget(
            List::new(rows)
                .block(Block::bordered().title(" Latest handoff per branch "))
                .highlight_style(Style::new().add_modifier(Modifier::REVERSED)),
            area,
            &mut self.lists[2],
        );
        if empty {
            f.render_widget(
                Paragraph::new("No handoffs saved yet.").style(Style::new().fg(Color::DarkGray)),
                inner(area),
            );
        }
    }

    fn draw_audit(&mut self, f: &mut Frame, area: Rect) {
        let n = self.reports.len() as u16;
        let [top, bottom] =
            Layout::vertical([Constraint::Length(n.clamp(1, 8) + 2), Constraint::Min(3)])
                .areas(area);
        let chains: Vec<Line> = if self.reports.is_empty() {
            vec![Line::from("No ledger files yet.")]
        } else {
            self.reports
                .iter()
                .map(|r| {
                    if r.ok() {
                        Line::from(vec![
                            Span::styled("ok      ", Style::new().fg(Color::Green)),
                            Span::raw(format!("{} ({} events)", r.writer, r.events)),
                        ])
                    } else {
                        Line::from(vec![
                            Span::styled(
                                "BROKEN  ",
                                Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
                            ),
                            Span::raw(format!(
                                "{} ({} events): {}",
                                r.writer,
                                r.events,
                                r.problems.join("; ")
                            )),
                        ])
                    }
                })
                .collect()
        };
        f.render_widget(
            Paragraph::new(chains).block(Block::bordered().title(" Hash chains per writer ")),
            top,
        );
        let title = if self.audit_filter.is_empty() {
            " Ledger events, newest first ".to_string()
        } else {
            format!(" Ledger events matching \"{}\" ", self.audit_filter)
        };
        let rows: Vec<ListItem> = self
            .filtered_events()
            .iter()
            .map(|(w, e)| {
                let detail = e
                    .body
                    .detail
                    .as_ref()
                    .map(|d| d.to_string())
                    .unwrap_or_default();
                ListItem::new(format!(
                    "{}  {:<10} {:<26} {:<28} {}  [{}#{}]",
                    e.body.ts,
                    format!("{:?}", e.body.op).to_lowercase(),
                    e.body.memory_id.as_deref().unwrap_or("-"),
                    e.body.actor,
                    detail,
                    w,
                    e.body.seq
                ))
            })
            .collect();
        f.render_stateful_widget(
            List::new(rows)
                .block(Block::bordered().title(title))
                .highlight_style(Style::new().add_modifier(Modifier::REVERSED)),
            bottom,
            &mut self.lists[3],
        );
    }
}

fn inner(r: Rect) -> Rect {
    Rect {
        x: r.x + 2,
        y: r.y + 1,
        width: r.width.saturating_sub(4),
        height: r.height.saturating_sub(2).min(1),
    }
}

fn memory_row(m: &Memory) -> ListItem<'static> {
    let color = match m.meta.status {
        Status::Active if !m.meta.reviewed && m.meta.kind.is_directive() => Color::Magenta,
        Status::Active => Color::Green,
        Status::Pending => Color::Yellow,
        Status::Quarantined => Color::Red,
        _ => Color::DarkGray,
    };
    ListItem::new(Line::from(vec![
        Span::styled(
            render::label(m.meta.kind, m.meta.tier, m.meta.status, m.meta.reviewed),
            Style::new().fg(color),
        ),
        Span::raw(" "),
        Span::raw(render::one_line(&m.statement)),
    ]))
}

fn centered(area: Rect, pct_w: u16, pct_h: u16) -> Rect {
    let w = area.width * pct_w / 100;
    let h = area.height * pct_h / 100;
    Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height - h) / 2,
        width: w,
        height: h.max(3),
    }
}

fn draw_overlay(f: &mut Frame, area: Rect, overlay: &mut Overlay) {
    match overlay {
        Overlay::Why { lines, state, id } => {
            let r = centered(area, 90, 90);
            f.render_widget(Clear, r);
            let items: Vec<ListItem> = lines.iter().map(|l| ListItem::new(l.clone())).collect();
            f.render_stateful_widget(
                List::new(items)
                    .block(Block::bordered().title(format!(" Why {id} ")))
                    .highlight_style(Style::new().add_modifier(Modifier::REVERSED)),
                r,
                state,
            );
        }
        Overlay::Forget { lines, id, .. } => {
            let r = centered(area, 80, 70);
            f.render_widget(Clear, r);
            f.render_widget(
                Paragraph::new(lines.join("\n"))
                    .wrap(Wrap { trim: false })
                    .block(
                        Block::bordered()
                            .title(format!(" Forget {id} "))
                            .border_style(Style::new().fg(Color::Red)),
                    ),
                r,
            );
        }
        Overlay::Handoff { text, scroll } => {
            let r = centered(area, 85, 90);
            f.render_widget(Clear, r);
            f.render_widget(
                Paragraph::new(text.clone())
                    .wrap(Wrap { trim: false })
                    .scroll((*scroll, 0))
                    .block(Block::bordered().title(" Handoff ")),
                r,
            );
        }
        Overlay::Confirm { prompt, .. } => {
            let r = centered(area, 60, 20);
            f.render_widget(Clear, r);
            f.render_widget(
                Paragraph::new(prompt.clone())
                    .wrap(Wrap { trim: true })
                    .block(
                        Block::bordered()
                            .title(" Confirm ")
                            .border_style(Style::new().fg(Color::Yellow)),
                    ),
                r,
            );
        }
        Overlay::Input { prompt, text, .. } => {
            let r = centered(area, 60, 20);
            f.render_widget(Clear, r);
            f.render_widget(
                Paragraph::new(format!("{text}█"))
                    .block(Block::bordered().title(format!(" {prompt} "))),
                r,
            );
        }
    }
}

/// First 26-character Crockford base32 token (a ULID) in a line.
fn find_ulid(line: &str) -> Option<String> {
    line.split(|c: char| !c.is_ascii_alphanumeric())
        .find(|t| t.len() == 26 && ulid::Ulid::from_string(t).is_ok())
        .map(String::from)
}

/// Run the TUI on the real terminal until the user quits.
pub fn run(h: Hippo, actor: Actor) -> Result<()> {
    let mut app = App::new(h, actor)?;
    let mut terminal = ratatui::init();
    let result = (|| -> Result<()> {
        while !app.quit {
            terminal.draw(|f| app.draw(f))?;
            if let Event::Key(key) = event::read()?
                && let Some(Effect::Edit(path)) = app.on_key(key)
            {
                ratatui::restore();
                let editor = std::env::var("VISUAL")
                    .or_else(|_| std::env::var("EDITOR"))
                    .unwrap_or_else(|_| "vi".into());
                let status = std::process::Command::new(&editor).arg(&path).status();
                terminal = ratatui::init();
                app.message = match status {
                    Ok(s) if s.success() => {
                        match std::fs::read_to_string(&path).map(|t| Memory::parse_file(&t)) {
                            Ok(Ok(_)) => "Saved. Edits made here are local and trusted.".into(),
                            Ok(Err(e)) => format!("error: the file no longer parses: {e:#}"),
                            Err(e) => format!("error: {e}"),
                        }
                    }
                    Ok(s) => format!("error: {editor} exited with {s}"),
                    Err(e) => format!("error: could not run {editor}: {e}"),
                };
                app.reload()?;
            }
        }
        Ok(())
    })();
    ratatui::restore();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hippo::RememberInput;
    use crate::model::{Source, SourceType};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn key(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }

    fn screen(app: &mut App) -> String {
        let mut t = Terminal::new(TestBackend::new(140, 30)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let buf = t.backend().buffer().clone();
        let mut s = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                s.push_str(buf[(x, y)].symbol());
            }
            s.push('\n');
        }
        s
    }

    fn setup() -> (tempfile::TempDir, App) {
        let d = tempfile::tempdir().unwrap();
        let h = Hippo::init(d.path()).unwrap();
        let agent = Actor::Agent {
            agent: "codex".into(),
            session: "s".into(),
        };
        h.session_seen("codex", "s").unwrap();
        let parent = h
            .remember(
                &agent,
                RememberInput::new(Kind::Fact, "Lockfile is pnpm-lock.yaml")
                    .source(Source::new(SourceType::Observation, "ls")),
            )
            .unwrap();
        h.remember(
            &agent,
            RememberInput::new(Kind::Rule, "Always use pnpm")
                .source(Source::new(SourceType::User, "chat"))
                .source(Source::new(SourceType::Memory, parent.id())),
        )
        .unwrap();
        h.remember(
            &agent,
            RememberInput::new(Kind::Fact, "Vendor says X")
                .source(Source::new(SourceType::External, "https://v.test")),
        )
        .unwrap();
        let app = App::new(h, Actor::Human("me".into())).unwrap();
        (d, app)
    }

    #[test]
    fn inbox_shows_items_and_approves() {
        let (_d, mut app) = setup();
        assert_eq!(app.inbox.len(), 2, "pending rule and quarantined fact");
        let s = screen(&mut app);
        assert!(s.contains("1 Inbox (2)"), "{s}");
        assert!(s.contains("proposal, not binding"), "{s}");
        assert!(s.contains("a approve"));

        app.on_key(key(KeyCode::Char('a')));
        assert!(app.message.starts_with("Approved"), "{}", app.message);
        assert_eq!(app.inbox.len(), 1);
    }

    #[test]
    fn reject_with_reason_and_why_navigation() {
        let (_d, mut app) = setup();
        let rule = app
            .inbox
            .iter()
            .position(|m| m.meta.kind == Kind::Rule)
            .unwrap();
        app.lists[0].select(Some(rule));
        app.on_key(key(KeyCode::Char('r')));
        for c in "spam".chars() {
            app.on_key(key(KeyCode::Char(c)));
        }
        app.on_key(key(KeyCode::Enter));
        assert!(app.message.starts_with("Rejected"), "{}", app.message);
        assert_eq!(app.inbox.len(), 1);

        // Memories tab: find the rule, open Why, jump to its parent.
        app.on_key(key(KeyCode::Char('2')));
        app.on_key(key(KeyCode::Char('s'))); // status filter: active
        let rule_pos = app.memories.iter().position(|m| m.meta.kind == Kind::Rule);
        assert!(rule_pos.is_none(), "rule was rejected");
        app.on_key(key(KeyCode::Char('s')));
        app.on_key(key(KeyCode::Char('s')));
        app.on_key(key(KeyCode::Char('s'))); // retracted
        assert_eq!(app.memories.len(), 1);
        app.on_key(key(KeyCode::Enter));
        assert!(matches!(app.overlays.last(), Some(Overlay::Why { .. })));
        let s = screen(&mut app);
        assert!(s.contains("Derived from"), "{s}");
        // Move to the "Derived from" parent line and jump.
        if let Some(Overlay::Why { lines, state, .. }) = app.overlays.last_mut() {
            let i = lines.iter().position(|l| l.contains("Lockfile")).unwrap();
            state.select(Some(i));
        }
        app.on_key(key(KeyCode::Enter));
        assert_eq!(app.overlays.len(), 2);
        app.on_key(key(KeyCode::Esc));
        app.on_key(key(KeyCode::Esc));
        assert!(app.overlays.is_empty());
    }

    #[test]
    fn search_filter_and_forget_flow() {
        let (_d, mut app) = setup();
        app.on_key(key(KeyCode::Char('2')));
        assert_eq!(app.memories.len(), 3);
        app.on_key(key(KeyCode::Char('/')));
        for c in "lockfile".chars() {
            app.on_key(key(KeyCode::Char(c)));
        }
        app.on_key(key(KeyCode::Enter));
        assert_eq!(app.memories.len(), 1);

        app.on_key(key(KeyCode::Char('F')));
        let s = screen(&mut app);
        assert!(s.contains("Dry run"), "{s}");
        assert!(s.contains("keep"), "the rule has independent support: {s}");
        app.on_key(key(KeyCode::Char('y')));
        assert!(matches!(app.overlays.last(), Some(Overlay::Confirm { .. })));
        app.on_key(key(KeyCode::Char('y')));
        assert!(app.message.starts_with("Forgot 1"), "{}", app.message);
        assert!(app.memories.is_empty());
    }

    #[test]
    fn handoffs_and_audit_tabs() {
        let (_d, mut app) = setup();
        app.h
            .save_handoff(
                &Actor::Agent {
                    agent: "claude".into(),
                    session: "s".into(),
                },
                Handoff {
                    branch: "main".into(),
                    goal: "Ship the importer".into(),
                    plan: String::new(),
                    done: vec![],
                    tried_failed: vec![],
                    next_steps: vec!["Write tests".into()],
                    open_questions: vec![],
                    files: vec![],
                    agent: String::new(),
                    session: String::new(),
                    saved_at: String::new(),
                    saved_unix: 0,
                },
            )
            .unwrap();
        app.reload().unwrap();
        app.on_key(key(KeyCode::Char('3')));
        assert!(screen(&mut app).contains("Ship the importer"));
        app.on_key(key(KeyCode::Enter));
        assert!(screen(&mut app).contains("Write tests"));
        app.on_key(key(KeyCode::Esc));
        app.on_key(key(KeyCode::Char('d')));
        app.on_key(key(KeyCode::Char('y')));
        assert!(app.message.contains("Deleted handoff"), "{}", app.message);

        app.on_key(key(KeyCode::Char('4')));
        let s = screen(&mut app);
        assert!(s.contains("ok      codex-"), "{s}");
        app.on_key(key(KeyCode::Char('v')));
        assert!(app.message.contains("verify"), "{}", app.message);
        app.on_key(key(KeyCode::Char('/')));
        for c in "nobody".chars() {
            app.on_key(key(KeyCode::Char(c)));
        }
        app.on_key(key(KeyCode::Enter));
        assert!(app.filtered_events().is_empty());
    }

    #[test]
    fn quits() {
        let (_d, mut app) = setup();
        app.on_key(key(KeyCode::Char('q')));
        assert!(app.quit);
    }
}
