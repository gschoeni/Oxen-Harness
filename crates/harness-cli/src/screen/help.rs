//! Everything that can be pressed, clicked, or typed, in one place.

use crate::repl::SLASH_COMMANDS;
use crate::theme::Ui;
use crate::width::str_width;

type Keys = &'static [(&'static str, &'static str)];

const FINDING_HELP: Keys = &[
    ("?", "this page, with nothing typed"),
    ("F1", "this page, from anywhere"),
    ("/help", "this page, as a command"),
    (
        "click ? help",
        "this page, on the line above where you type",
    ),
];

const GETTING_AROUND: Keys = &[
    (
        "wheel, PgUp, PgDn",
        "scroll, even while a reply is written or a question waits",
    ),
    ("Shift+↑ Shift+↓", "scroll by one line"),
    ("Ctrl+P Ctrl+N", "go to your previous or next message"),
    ("click the top line", "go to the message it shows"),
    ("click ↓ new messages", "go to the end"),
    ("Ctrl+Home Ctrl+End", "go to the start or the end"),
    (
        "Ctrl+F",
        "find text, in folded steps too; ↑ ↓ move between matches",
    ),
    (
        "Ctrl+O",
        "show more or less: the conversation, its steps, everything",
    ),
    ("click a web link", "open it in your browser"),
    ("click a step", "open or fold it; on an agent, go into it"),
    ("drag", "copy on release; hold at an edge to keep scrolling"),
    ("double, triple click", "copy a word, or a line"),
    (
        "Ctrl+T",
        "show it in the terminal itself, to select, copy, and find there",
    ),
    ("click a paste", "turn it back into text you can edit"),
];

const WALKING: Keys = &[
    (
        "Tab",
        "with nothing typed, move the keys into the conversation",
    ),
    ("↑ ↓", "move by one step"),
    ("[ ]", "move by one of your messages"),
    ("Enter", "open or fold it, or go into an agent"),
    ("1 2 3", "the conversation, its steps, everything"),
    ("/ then n N", "find text, then the next or previous match"),
    ("r", "show a message as it was stored"),
    ("y", "copy it"),
    ("Esc", "back to writing"),
];

pub(crate) const WRITING: Keys = &[
    ("Enter", "send; during a turn, steer it"),
    ("Enter Enter", "during a turn, interrupt and send now"),
    (
        "Ctrl+Q",
        "queue for after this turn; Alt+↑ pulls the last one back",
    ),
    ("Ctrl+J", "new line"),
    ("Ctrl+G", "edit the draft in $EDITOR"),
    ("Ctrl+V", "paste, pictures too"),
    ("@path", "mention a file; Tab completes it"),
    ("/… Tab", "complete a command or what it takes"),
    (
        "Esc",
        "stop the turn; twice when idle, go back to an earlier message",
    ),
    (
        "Ctrl+C",
        "clear the draft, then ask to leave; again leaves, d labels the run as training data",
    ),
];

pub(super) fn lines(ui: &Ui, session: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut section = |title: &str, rows: Vec<(String, String)>| {
        out.push(String::new());
        out.push(format!("  {}", ui.title(title)));
        let wide = rows.iter().map(|(key, _)| str_width(key)).max();
        for (key, what) in rows {
            let gap = " ".repeat(wide.unwrap_or(0) - str_width(&key) + 3);
            out.push(format!("    {}{gap}{}", ui.accent(&key), ui.cream(&what)));
        }
    };
    let keys = |keys: Keys| {
        let row = |(key, what): &(&str, &str)| (key.to_string(), what.to_string());
        keys.iter().map(row).collect()
    };
    section("Getting here", keys(FINDING_HELP));
    section("Getting around", keys(GETTING_AROUND));
    section("Walking the conversation", keys(WALKING));
    section("Writing", keys(WRITING));
    let commands = SLASH_COMMANDS.iter().map(|command| {
        let mut name = command.name.to_string();
        for alias in command.aliases {
            name.push_str(&format!(" {alias}"));
        }
        (name, command.description.to_string())
    });
    section("Commands", commands.collect());
    let mut here = vec![
        ("version".to_string(), env!("CARGO_PKG_VERSION").to_string()),
        ("session".to_string(), session.to_string()),
        (
            "reopen it".to_string(),
            format!("oxen-harness --resume {session}"),
        ),
    ];
    if let Ok(dir) = harness_config::paths::base_dir() {
        here.push(("saved in".to_string(), dir.display().to_string()));
    }
    section("This session", here);
    out
}
