//! The alternate screen holds an uncommitted review. Only an explicit
//! confirmation in a second view can save, forget, or contact the model.
use super::{onboarding::Choice, safe};
use crate::picker::wrap_step;
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use harness_agent::{Agent, MemoryAdvice, ReviewNote};
use harness_store::{
    memories::{Inbox, Note},
    HistoryStore,
};
use std::collections::HashMap;
use std::path::Path;
mod screen;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq)]
enum View {
    New,
    All,
    Saved,
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Browse,
    Review,
    Consent,
    Forget,
    Save,
}

#[derive(PartialEq, Debug)]
enum Action {
    None,
    Exit,
    Back,
    Toggle,
    ToggleVisible,
    Review,
    Edit,
    Forget,
    Commit,
    Analyze,
    Apply,
}

struct Picker {
    view: View,
    mode: Mode,
    query: String,
    searching: bool,
    cursor: usize,
    scroll: usize,
    diff: bool,
    selected: Vec<String>,
    drafts: HashMap<String, String>,
    message: String,
    advice: HashMap<String, (MemoryAdvice, Option<String>)>,
}

impl Picker {
    fn new(view: View) -> Self {
        Self {
            view,
            mode: Mode::Browse,
            query: String::new(),
            searching: false,
            cursor: 0,
            scroll: 0,
            diff: false,
            selected: Vec::new(),
            drafts: HashMap::new(),
            message: String::new(),
            advice: HashMap::new(),
        }
    }

    fn body<'a>(&'a self, n: &'a Note) -> &'a str {
        self.drafts.get(&n.revision).unwrap_or(&n.body)
    }

    fn rows<'a>(&self, inbox: &'a Inbox) -> Vec<&'a Note> {
        if matches!(self.mode, Mode::Review | Mode::Consent) {
            return inbox
                .available
                .iter()
                .filter(|n| self.selected.contains(&n.revision))
                .collect();
        }
        let notes = if self.view == View::Saved {
            &inbox.saved
        } else {
            &inbox.available
        };
        let query = self.query.to_lowercase();
        notes
            .iter()
            .filter(|n| {
                (self.view != View::New || !n.dismissed)
                    && (query.is_empty()
                        || [n.title.as_str(), &n.source, self.body(n)]
                            .iter()
                            .any(|s| s.to_lowercase().contains(&query)))
            })
            .collect()
    }

    fn reset(&mut self, mode: Mode) {
        self.mode = mode;
        self.cursor = 0;
        self.scroll = 0;
        self.diff = false;
    }

    fn press(&mut self, key: KeyCode) -> Action {
        use KeyCode::*;
        self.message.clear();
        if self.searching {
            match key {
                Char(c) if !c.is_control() => self.query.push(c),
                Backspace => {
                    self.query.pop();
                }
                Esc => {
                    self.query.clear();
                    self.searching = false;
                }
                Enter => self.searching = false,
                _ => {}
            }
            self.reset(Mode::Browse);
            return Action::None;
        }
        let browsing = self.mode == Mode::Browse;
        let can_choose = browsing || self.mode == Mode::Review;
        match key {
            Esc if !browsing => Action::Back,
            Esc if !self.query.is_empty() => {
                self.query.clear();
                self.reset(Mode::Browse);
                Action::None
            }
            Esc => Action::Exit,
            Char('/') if browsing => {
                self.searching = true;
                Action::None
            }
            Tab if browsing => {
                self.view = match self.view {
                    View::New => View::All,
                    View::All => View::Saved,
                    View::Saved => View::New,
                };
                self.query.clear();
                self.reset(Mode::Browse);
                Action::None
            }
            Char('*') if browsing && self.view != View::Saved => Action::ToggleVisible,
            Char(' ') if can_choose && self.view != View::Saved => Action::Toggle,
            Char('e') if can_choose => Action::Edit,
            Char('d') if can_choose => {
                self.diff = !self.diff;
                self.scroll = 0;
                Action::None
            }
            Char('f') if browsing && self.view == View::Saved => Action::Forget,
            Enter if browsing && self.view != View::Saved => Action::Review,
            Char('a') if self.mode == Mode::Review => Action::Analyze,
            Char('m') if self.mode == Mode::Review => Action::Apply,
            Char('y') if self.mode == Mode::Consent => Action::Analyze,
            Char('y') if !browsing => Action::Commit,
            _ => Action::None,
        }
    }

    fn toggle_visible(&mut self, visible: &[&str]) {
        if visible
            .iter()
            .all(|&id| self.selected.iter().any(|key| key == id))
        {
            self.selected.retain(|id| !visible.contains(&id.as_str()));
        } else {
            for &id in visible {
                if !self.selected.iter().any(|key| key == id) {
                    self.selected.push(id.into());
                }
            }
        }
        self.advice.clear();
    }

    fn toggle(&mut self, n: &Note) {
        if self.selected.contains(&n.revision) {
            self.selected.retain(|id| id != &n.revision);
            if self.selected.is_empty() {
                self.reset(Mode::Browse);
            }
        } else {
            self.selected.push(n.revision.clone());
        }
        self.advice.clear();
    }

    fn apply(&mut self, n: &Note) {
        let Some((suggestion, other)) = self.advice.remove(&n.revision) else {
            return;
        };
        if let Some(body) = suggestion.replacement {
            self.drafts.insert(n.revision.clone(), body);
            if suggestion.kind == "duplicate" {
                self.selected.retain(|id| Some(id) != other.as_ref());
            }
            // Another suggestion may depend on either side of the merge.
            self.advice.retain(|id, (_, related)| {
                id != &n.revision
                    && Some(id) != other.as_ref()
                    && related.as_ref() != Some(&n.revision)
                    && (other.is_none() || related != &other)
            });
            self.message = "Draft updated. Check the text before importing.".into();
            self.diff = false;
            self.scroll = 0;
        }
    }

    async fn analyze(&mut self, agent: &Agent, rows: &[&Note]) {
        let notes: Vec<_> = rows
            .iter()
            .map(|n| ReviewNote {
                title: n.title.clone(),
                body: self.body(n).into(),
            })
            .collect();
        self.reset(Mode::Review);
        self.advice.clear();
        match agent
            .advise_memories(&agent.memory_destination(), &notes)
            .await
        {
            Err(e) => self.message = e,
            Ok(items) => {
                self.message =
                    format!("{} suggestions · review each before importing", items.len());
                for a in items {
                    let related = a
                        .related
                        .and_then(|i| rows.get(i - 1))
                        .map(|n| n.revision.clone());
                    if let Some(n) = rows.get(a.note - 1) {
                        self.advice.insert(n.revision.clone(), (a, related));
                    }
                }
            }
        }
    }
}

pub(super) async fn run(
    store: &HistoryStore,
    root: &Path,
    inbox: &Inbox,
    agent: Option<&Agent>,
    choice: Option<Choice>,
) -> Result<()> {
    let mut terminal = screen::Terminal::enter()?;
    let mut picker = Picker::new(if choice.is_some() {
        View::All
    } else if inbox.available.iter().any(|n| !n.dismissed) {
        View::New
    } else if !inbox.saved.is_empty() {
        View::Saved
    } else {
        View::All
    });
    if choice == Some(Choice::Sync) {
        picker.selected = inbox.sync_revisions();
        picker.reset(Mode::Review);
    }
    let used = agent.map(Agent::memory_revisions).unwrap_or_default();
    let destination = agent.map(Agent::memory_destination);
    let project = root.display().to_string();
    let outcome = loop {
        let rows = picker.rows(inbox);
        picker.cursor = picker.cursor.min(rows.len().saturating_sub(1));
        let current = rows.get(picker.cursor).copied();
        let page = screen::draw(&mut picker, &rows, &used, &project, destination.as_deref())?;
        let key = match event::read()? {
            Event::Key(key) => key,
            Event::Paste(text) if picker.searching => {
                picker
                    .query
                    .extend(text.chars().filter(|c| !c.is_control()));
                picker.reset(Mode::Browse);
                continue;
            }
            _ => continue,
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            break None;
        }
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            continue;
        }
        match key.code {
            KeyCode::Up | KeyCode::Down if !matches!(picker.mode, Mode::Save | Mode::Forget) => {
                picker.cursor = wrap_step(
                    picker.cursor,
                    if key.code == KeyCode::Down { 1 } else { -1 },
                    rows.len(),
                );
                picker.scroll = 0;
                picker.diff = false;
                picker.searching = false;
                picker.message.clear();
                continue;
            }
            KeyCode::PageDown | KeyCode::Right => {
                picker.scroll = picker.scroll.saturating_add(page);
                continue;
            }
            KeyCode::PageUp | KeyCode::Left => {
                picker.scroll = picker.scroll.saturating_sub(page);
                continue;
            }
            _ => {}
        }
        match picker.press(key.code) {
            Action::Exit => break None,
            Action::Back => {
                if picker.mode == Mode::Consent {
                    picker.reset(Mode::Review);
                } else if matches!(picker.mode, Mode::Save | Mode::Forget) {
                    if let Some(n) = current {
                        picker.drafts.remove(&n.revision);
                    }
                    picker.mode = Mode::Browse;
                } else {
                    picker.reset(Mode::Browse);
                }
            }
            Action::ToggleVisible => {
                let visible: Vec<_> = rows.iter().map(|n| n.revision.as_str()).collect();
                picker.toggle_visible(&visible);
            }
            Action::Toggle => {
                if let Some(n) = current {
                    picker.toggle(n);
                }
            }
            Action::Review => {
                if picker.selected.is_empty() {
                    picker.message = "Choose a note with Space first.".into();
                } else {
                    picker.reset(Mode::Review);
                }
            }
            Action::Edit | Action::Forget
                if picker.view == View::Saved && !picker.selected.is_empty() =>
            {
                picker.message =
                    "Review or clear selected imports before changing saved copies.".into();
            }
            Action::Forget => {
                if current.is_some() {
                    picker.diff = false;
                    picker.mode = Mode::Forget;
                    picker.scroll = 0;
                }
            }
            Action::Edit => {
                if let Some(n) = current {
                    terminal.restore()?;
                    let edited = crate::repl_loop::external_edit(picker.body(n));
                    terminal = screen::Terminal::enter()?;
                    match edited {
                        Ok(body) if body.trim().is_empty() => {
                            picker.message = "Empty edit discarded.".into()
                        }
                        Ok(body) if body != picker.body(n) => {
                            picker.drafts.insert(n.revision.clone(), body);
                            picker.advice.clear();
                            picker.scroll = 0;
                            picker.diff = false;
                            if picker.view == View::Saved {
                                picker.mode = Mode::Save;
                            } else if !picker.selected.contains(&n.revision) {
                                picker.toggle(n);
                            }
                        }
                        Ok(_) => {}
                        Err(e) => picker.message = format!("Editor failed ({e})"),
                    }
                }
            }
            Action::Analyze => match agent {
                None => picker.message = "Open /memories in a chat to use its model.".into(),
                Some(_) if picker.mode == Mode::Review => {
                    if rows.len() > 12 {
                        picker.message = "Choose up to 12 notes for model review.".into();
                    } else {
                        picker.reset(Mode::Consent)
                    }
                }
                Some(agent) => {
                    screen::row(
                        &mut std::io::stdout(),
                        0,
                        60,
                        "Reviewing selected copies…",
                        true,
                    )?;
                    std::io::Write::flush(&mut std::io::stdout())?;
                    picker.analyze(agent, &rows).await;
                }
            },
            Action::Apply => {
                if let Some(n) = current {
                    picker.apply(n);
                }
            }
            Action::Commit => match picker.mode {
                Mode::Review if !picker.selected.is_empty() => {
                    picker.drafts.retain(|id, _| picker.selected.contains(id));
                    store.review_copies(
                        root,
                        &picker.selected,
                        &inbox.pending(),
                        &[],
                        &picker.drafts,
                    )?;
                    break Some(format!(
                        "Imported {}. Review saved copies with /memories.",
                        picker.selected.len()
                    ));
                }
                Mode::Forget => {
                    if let Some(n) = current {
                        store.review_memories(root, &[], &[], std::slice::from_ref(&n.revision))?;
                        break Some("Forgot the copy. Source unchanged.".into());
                    }
                }
                Mode::Save => {
                    if let Some(n) = current {
                        picker.drafts.retain(|id, _| id == &n.revision);
                        store.review_copies(root, &[], &[], &[], &picker.drafts)?;
                        break Some("Saved the edited copy. Source unchanged.".into());
                    }
                }
                _ => {}
            },
            Action::None => {}
        }
    };
    terminal.restore()?;
    if let Some(message) = outcome {
        println!("{message}");
    }
    Ok(())
}
