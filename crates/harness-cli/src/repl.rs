//! REPL command parsing.
//!
//! Lines beginning with `/` are slash commands; everything else is a prompt for
//! the agent. Parsing is split out here so it can be unit-tested without a live
//! terminal or model.

/// A parsed REPL input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Empty input (whitespace only) — ignored.
    Empty,
    /// Quit the REPL.
    Exit,
    /// Print help.
    Help,
    /// Check GitHub for a newer CLI release, install it, and restart into it.
    Update,
    /// Switch models: `/model` opens the interactive picker, `/model <id>`
    /// switches directly (an id not yet in the catalog is saved as a custom
    /// entry, so any model the endpoint serves can be typed in directly).
    Model(Option<String>),
    /// Export the current session transcript as JSONL (optional path).
    Export(Option<String>),
    /// Theme command: the whitespace-split args after `/theme` (empty = open picker).
    Theme(Vec<String>),
    /// Queue command: the raw text after `/queue` (e.g. `add fix the bug`), or
    /// `None` to list the queue. Kept raw so message text keeps its spaces.
    Queue(Option<String>),
    /// Code review: the raw text after `/code-review` (a base branch, or a
    /// subcommand like `steps`), or `None` to review uncommitted changes.
    CodeReview(Option<String>),
    /// Set (or, with `None`, show) the "Departing" location shown in the main
    /// menu banner. Kept raw so multi-word place names keep their spaces.
    Departing(Option<String>),
    /// Set (or, with `None`, show) the "Location" shown in the hero/opening
    /// screen. Kept raw so multi-word place names keep their spaces.
    Location(Option<String>),
    /// List the skills discovered for this workspace (global + project).
    Skills,
    /// List the convention files (AGENTS.md and friends) folded into the
    /// system prompt for this workspace, and what they cost.
    Context,
    Memories(Option<String>),
    Remember(Option<String>),
    /// Stream rules: the raw text after `/rules` (`add`, `on <name>`,
    /// `off <name>`, `rm <name>`, `test <name>`), or `None` to list them.
    Rules(Option<String>),
    /// Set the API key and provider endpoint: `/auth` walks a base-URL card
    /// pre-filled with the current endpoint (Enter accepts it; edit it to move
    /// to another Oxen server or any OpenAI-compatible provider) then a masked
    /// key box; `/auth <key>`, `/auth host <host-or-url>`, and
    /// `/auth <host-or-url> <key>` set them directly.
    Auth(Option<String>),
    /// Show or switch context compression: `/compression` opens a picker;
    /// `/compression off|audit|on` switches directly.
    Compression(Option<String>),
    /// Show or switch the permission mode: `/permissions` prints the rules in
    /// force and opens a picker; `/permissions relaxed|cautious|yolo`
    /// switches directly.
    Permissions(Option<String>),
    /// Plan mode: `/plan` (or `/plan on`) holds the tree read-only while the
    /// model researches and writes a plan; `/plan approve [path]` executes it,
    /// `/plan show [path]` prints it, `/plan off` drops it.
    Plan(Option<String>),
    /// Show all-time input/output tokens and estimated spend by model.
    Usage(Option<String>),
    /// `/combo …`: pick, build or leave a named set of stage models.
    Combo(Option<String>),
    /// The agents hub: `/agents` lists this chat's subagent lanes, running
    /// and finished; `/agents read <n|id>` prints one's full reply;
    /// `/agents show <n|id>` prints its whole transcript.
    Agents(Option<String>),
    /// Background shell tasks: `/tasks` lists them; `/tasks kill <n|id>`
    /// stops one.
    Tasks(Option<String>),
    /// The project's generated images and videos: `/gallery` opens a picker
    /// over them (open one, or stage it as a reference chip); `/gallery
    /// open <n>` / `/gallery use <n>` skip the picker.
    Gallery(Option<String>),
    /// The Oxen repository this project's assets go to on the hub:
    /// `/repository` shows it and opens a namespace → repository picker;
    /// `/repository ns/name` checks and switches; `/repository clear` drops
    /// the project's choice.
    Repository(Option<String>),
    /// Pick up an earlier trail in this workspace: `/resume` opens a picker
    /// over the recent sessions, `/resume <id-prefix>` jumps straight to one.
    Resume(Option<String>),
    /// `/fork` — continue on a copy of this session.
    Fork,
    /// `/rewind [n] [files]` — fork the session at just before message `n`,
    /// optionally restoring the workspace's files; `/rewind undo` reverses
    /// the file restore.
    Rewind(Option<String>),
    /// Open the agent-started dev server in the browser (live preview).
    Preview,
    /// Re-drive the last turn against the existing transcript — for a turn
    /// that died (provider error, no internet), possibly after `/model`
    /// switched to a working endpoint. No user message is re-appended.
    Retry,
    /// A prompt to send to the agent.
    Prompt(String),
}

/// How a command's *argument* completes in the composer.
pub(crate) enum ArgCompleter {
    /// No argument completion.
    None,
    /// A fixed set of `(choice, description)` values, offered as a picker.
    Static(&'static [(&'static str, &'static str)]),
    /// The model catalog (cloud + installed local), offered as a picker.
    Models,
    /// Saved combos alongside the commands that manage them.
    Combos(&'static [(&'static str, &'static str)]),
}

/// One slash command: its canonical name, aliases, the description shown by
/// completion, how to build its [`Command`], and how its argument completes.
///
/// This registry is the single source of truth — [`parse_command`] and the
/// composer's completion list both derive from it, so a new command is one row
/// here (plus its `Command` variant and `handle_line` dispatch arm).
pub(crate) struct SlashSpec {
    pub(crate) name: &'static str,
    pub(crate) aliases: &'static [&'static str],
    pub(crate) description: &'static str,
    pub(crate) build: fn(Option<String>) -> Command,
    pub(crate) completer: ArgCompleter,
}

impl SlashSpec {
    pub(crate) fn matches(&self, cmd: &str) -> bool {
        self.name == cmd || self.aliases.contains(&cmd)
    }
}

/// Split whitespace-separated theme args (`/theme use Midnight`).
fn theme_args(rest: Option<String>) -> Command {
    Command::Theme(
        rest.map(|r| r.split_whitespace().map(str::to_string).collect())
            .unwrap_or_default(),
    )
}

/// Every slash command, in the order the completion list shows them.
pub(crate) const SLASH_COMMANDS: &[SlashSpec] = &[
    SlashSpec {
        name: "/model",
        aliases: &[],
        description: "pick a model or combo · /combo to manage combos",
        build: Command::Model,
        completer: ArgCompleter::Models,
    },
    SlashSpec {
        name: "/theme",
        aliases: &["/themes"],
        description: "change the theme",
        build: theme_args,
        completer: ArgCompleter::None,
    },
    SlashSpec {
        name: "/queue",
        aliases: &[],
        description: "manage the message queue",
        build: Command::Queue,
        completer: ArgCompleter::None,
    },
    SlashSpec {
        name: "/code-review",
        aliases: &["/review"],
        description: "review your changes (find → verify → report)",
        build: Command::CodeReview,
        completer: ArgCompleter::None,
    },
    SlashSpec {
        name: "/export",
        aliases: &[],
        description: "export the transcript",
        build: Command::Export,
        completer: ArgCompleter::None,
    },
    SlashSpec {
        name: "/skills",
        aliases: &["/skill"],
        description: "list the skills on hand",
        build: |_| Command::Skills,
        completer: ArgCompleter::None,
    },
    SlashSpec {
        name: "/memories",
        aliases: &["/memory"],
        description: "review or import · claude | codex | undo | auto | manual | assisted | off",
        build: Command::Memories,
        completer: ArgCompleter::None,
    },
    SlashSpec {
        name: "/remember",
        aliases: &[],
        description: "save a project note locally · --personal for all projects",
        build: Command::Remember,
        completer: ArgCompleter::None,
    },
    SlashSpec {
        name: "/context",
        aliases: &["/conventions"],
        description: "show the project conventions in the prompt",
        build: |_| Command::Context,
        completer: ArgCompleter::None,
    },
    SlashSpec {
        name: "/rules",
        aliases: &["/rule"],
        description: "corrections that fire while the model writes",
        build: Command::Rules,
        completer: ArgCompleter::Static(&[
            ("suggest", "rules worth having, explained"),
            ("add", "write a new rule, guided"),
            ("on", "turn a rule back on"),
            ("off", "stop a rule firing"),
            ("rm", "delete a rule"),
            ("test", "try a rule against sample text"),
        ]),
    },
    SlashSpec {
        name: "/resume",
        aliases: &["/trails"],
        description: "pick up an earlier trail in this project",
        build: Command::Resume,
        completer: ArgCompleter::None,
    },
    SlashSpec {
        name: "/fork",
        aliases: &[],
        description: "branch this trail into a new session (the original keeps everything)",
        build: |_| Command::Fork,
        completer: ArgCompleter::None,
    },
    SlashSpec {
        name: "/rewind",
        aliases: &["/back"],
        description: "go back to just before an earlier message, on a fork (`files` restores them too; `undo`)",
        build: Command::Rewind,
        completer: ArgCompleter::None,
    },
    SlashSpec {
        name: "/retry",
        aliases: &["/continue"],
        description: "re-drive a turn that died mid-stream",
        build: |_| Command::Retry,
        completer: ArgCompleter::None,
    },
    SlashSpec {
        name: "/location",
        aliases: &[],
        description: "set your location (banner + hero screen)",
        build: Command::Location,
        completer: ArgCompleter::None,
    },
    SlashSpec {
        name: "/departing",
        aliases: &[],
        description: "set your location (themed alias)",
        build: Command::Departing,
        completer: ArgCompleter::None,
    },
    SlashSpec {
        name: "/auth",
        aliases: &["/login"],
        description: "set your API key and provider host",
        build: Command::Auth,
        completer: ArgCompleter::None,
    },
    SlashSpec {
        name: "/compression",
        aliases: &["/compress"],
        description: "switch context compression (off/audit/on)",
        build: Command::Compression,
        completer: ArgCompleter::Static(&[
            ("off", "send every tool result untouched"),
            ("audit", "measure savings, change nothing"),
            ("on", "compress stale tool output"),
        ]),
    },
    SlashSpec {
        name: "/permissions",
        aliases: &["/permission", "/perms"],
        description: "when the agent asks first (relaxed/cautious/yolo)",
        build: Command::Permissions,
        completer: ArgCompleter::Static(&[
            ("relaxed", "only dangerous commands ask first"),
            ("cautious", "only read-only commands run unprompted"),
            (
                "yolo",
                "bypasses every prompt (circuit breakers still refuse)",
            ),
        ]),
    },
    SlashSpec {
        name: "/plan",
        aliases: &["/plans"],
        description: "read-only research mode, then approve the plan to run it",
        build: Command::Plan,
        completer: ArgCompleter::Static(&[
            ("on", "hold the tree read-only and research a plan"),
            ("off", "leave plan mode without approving anything"),
            ("approve", "execute the newest plan (or a given path)"),
            ("show", "print the newest plan (or a given path)"),
        ]),
    },
    SlashSpec {
        name: "/combo",
        aliases: &["/combos"],
        description: "pick or build a model combo for this chat and new chats",
        build: Command::Combo,
        completer: ArgCompleter::Combos(&[
            ("new", "create a combo · choose steps and a model for each"),
            ("steps", "choose steps or type /combo steps plan+implement"),
            ("show", "this chat's combo, stage by stage, with rates"),
            ("list", "every saved combo"),
            ("off", "back to one model"),
            ("stage", "move to a stage by hand: plan, implement, review, verify, fix"),
            ("smart", "on|off: plan only when needed"),
            ("auto", "on|off: run enabled steps without stopping for approval"),
            ("cap", "DOLLARS|off: stop an auto run at this spend"),
            ("rm", "delete a saved combo"),
        ]),
    },
    SlashSpec {
        name: "/usage",
        aliases: &[],
        description: "show tokens and spend · /usage session for this chat",
        build: Command::Usage,
        completer: ArgCompleter::Static(&[
            ("session", "this session and its subagents, by stage"),
            ("session model", "this session and its subagents, by model"),
            ("explain", "every model call of this chat, with rates and cost"),
            ("sessions", "compare all sessions"),
            ("model", "all-time spend by model"),
            ("stage", "all-time spend by combo stage"),
            ("combo", "all-time spend by combo"),
            ("day", "all-time spend by day"),
            ("kind", "all-time spend by call kind (turn, summary, …)"),
        ]),
    },
    SlashSpec {
        name: "/agents",
        aliases: &["/lanes"],
        description: "watch, steer, stop, or continue subagents; `help` shows controls",
        build: Command::Agents,
        completer: ArgCompleter::None,
    },
    SlashSpec {
        name: "/tasks",
        aliases: &[],
        description: "list background commands; `watch <n>` follows one, `kill <n>` stops it",
        build: Command::Tasks,
        completer: ArgCompleter::None,
    },
    SlashSpec {
        name: "/gallery",
        aliases: &["/media", "/generations"],
        description: "browse generated images & videos; open one or use it as a reference",
        build: Command::Gallery,
        completer: ArgCompleter::Static(&[
            ("open", "open a generation in its viewer"),
            ("use", "stage a generation as an [Image #N] reference chip"),
            ("desktop", "browse the gallery in the desktop app"),
        ]),
    },
    SlashSpec {
        name: "/repository",
        aliases: &["/repo"],
        description: "see or switch the Oxen repository this project's assets go to",
        build: Command::Repository,
        completer: ArgCompleter::Static(&[(
            "clear",
            "drop this project's choice and use the default",
        )]),
    },
    SlashSpec {
        name: "/preview",
        aliases: &["/browser"],
        description: "open the running app in your browser",
        build: |_| Command::Preview,
        completer: ArgCompleter::None,
    },
    SlashSpec {
        name: "/update",
        aliases: &["/upgrade", "/version"],
        description: "show the version; install a newer release and restart",
        build: |_| Command::Update,
        completer: ArgCompleter::None,
    },
    SlashSpec {
        name: "/help",
        aliases: &["/?"],
        description: "show help",
        build: |_| Command::Help,
        completer: ArgCompleter::None,
    },
    SlashSpec {
        name: "/exit",
        aliases: &["/quit", "/q"],
        description: "quit",
        build: |_| Command::Exit,
        completer: ArgCompleter::None,
    },
];

/// Parse a line of REPL input into a [`Command`].
pub fn parse_command(line: &str) -> Command {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Command::Empty;
    }
    if !trimmed.starts_with('/') {
        return Command::Prompt(trimmed.to_string());
    }

    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let cmd = parts.next().unwrap_or("");
    let rest = parts
        .next()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    match SLASH_COMMANDS.iter().find(|spec| spec.matches(cmd)) {
        Some(spec) => (spec.build)(rest),
        None => {
            // A custom command (a Markdown template) expands to its prompt.
            if let Some(prompt) =
                crate::custom_commands::expand(&cmd[1..], rest.as_deref().unwrap_or(""))
            {
                return Command::Prompt(prompt);
            }
            // Unknown slash command: treat the whole line as a prompt so users
            // can still send text that happens to start with a slash.
            Command::Prompt(trimmed.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn memory_commands_never_fall_through_to_the_model() {
        assert_eq!(
            parse_command("/remember use pnpm"),
            Command::Remember(Some("use pnpm".into()))
        );
        assert_eq!(
            parse_command("/memory claude"),
            Command::Memories(Some("claude".into()))
        );
        assert_eq!(
            parse_command("/memories undo"),
            Command::Memories(Some("undo".into()))
        );
    }

    #[test]
    fn a_custom_command_expands_to_its_prompt_and_unknown_ones_fall_through() {
        crate::custom_commands::install(vec![harness_runtime::commands::CustomCommand {
            name: "ship".into(),
            description: "ship it".into(),
            body: "Ship $ARGUMENTS now.".into(),
            source: harness_runtime::commands::CommandSource::Project,
            path: std::path::PathBuf::new(),
        }]);
        assert_eq!(
            parse_command("/ship the fix"),
            Command::Prompt("Ship the fix now.".into())
        );
        assert_eq!(
            parse_command("/frobnicate now"),
            Command::Prompt("/frobnicate now".into())
        );
        crate::custom_commands::install(Vec::new());
    }

    use super::*;

    #[test]
    fn blank_is_empty() {
        assert_eq!(parse_command("   "), Command::Empty);
    }

    #[test]
    fn plain_text_is_a_prompt() {
        assert_eq!(
            parse_command("fix the failing test"),
            Command::Prompt("fix the failing test".into())
        );
    }

    #[test]
    fn update_aliases() {
        assert_eq!(parse_command("/update"), Command::Update);
        assert_eq!(parse_command("/version"), Command::Update);
    }

    #[test]
    fn exit_aliases() {
        assert_eq!(parse_command("/exit"), Command::Exit);
        assert_eq!(parse_command("/quit"), Command::Exit);
        assert_eq!(parse_command("/q"), Command::Exit);
    }

    #[test]
    fn model_with_and_without_argument() {
        assert_eq!(parse_command("/model"), Command::Model(None));
        assert_eq!(
            parse_command("/model claude-sonnet-4-6"),
            Command::Model(Some("claude-sonnet-4-6".into()))
        );
    }

    #[test]
    fn usage_command() {
        assert_eq!(parse_command("/usage"), Command::Usage(None));
        assert_eq!(parse_command("/agents"), Command::Agents(None));
        assert_eq!(
            parse_command("/tasks kill 2"),
            Command::Tasks(Some("kill 2".into()))
        );
        assert_eq!(
            parse_command("/lanes read 2"),
            Command::Agents(Some("read 2".into()))
        );
    }

    #[test]
    fn repository_keeps_its_argument() {
        assert_eq!(parse_command("/repository"), Command::Repository(None));
        assert_eq!(
            parse_command("/repository ox/art"),
            Command::Repository(Some("ox/art".into()))
        );
        assert_eq!(
            parse_command("/repo clear"),
            Command::Repository(Some("clear".into()))
        );
        // `/media` stays the gallery.
        assert_eq!(parse_command("/media"), Command::Gallery(None));
    }

    #[test]
    fn export_with_optional_path() {
        assert_eq!(parse_command("/export"), Command::Export(None));
        assert_eq!(
            parse_command("/export out.jsonl"),
            Command::Export(Some("out.jsonl".into()))
        );
    }

    #[test]
    fn theme_command_splits_args() {
        assert_eq!(parse_command("/theme"), Command::Theme(vec![]));
        assert_eq!(
            parse_command("/theme use Midnight"),
            Command::Theme(vec!["use".into(), "Midnight".into()])
        );
        assert_eq!(
            parse_command("/theme new a cozy autumn vibe"),
            Command::Theme(vec![
                "new".into(),
                "a".into(),
                "cozy".into(),
                "autumn".into(),
                "vibe".into()
            ])
        );
    }

    #[test]
    fn queue_keeps_raw_remainder() {
        assert_eq!(parse_command("/queue"), Command::Queue(None));
        assert_eq!(
            parse_command("/queue add fix the bug"),
            Command::Queue(Some("add fix the bug".into()))
        );
        // `/q` stays an exit alias, not a queue command.
        assert_eq!(parse_command("/q"), Command::Exit);
    }

    #[test]
    fn code_review_aliases_and_remainder() {
        assert_eq!(parse_command("/code-review"), Command::CodeReview(None));
        assert_eq!(parse_command("/review"), Command::CodeReview(None));
        assert_eq!(
            parse_command("/code-review main"),
            Command::CodeReview(Some("main".into()))
        );
        assert_eq!(
            parse_command("/review steps"),
            Command::CodeReview(Some("steps".into()))
        );
    }

    #[test]
    fn departing_keeps_raw_remainder() {
        assert_eq!(parse_command("/departing"), Command::Departing(None));
        assert_eq!(
            parse_command("/departing Independence, Missouri"),
            Command::Departing(Some("Independence, Missouri".into()))
        );
    }

    #[test]
    fn location_keeps_raw_remainder() {
        assert_eq!(parse_command("/location"), Command::Location(None));
        assert_eq!(
            parse_command("/location Fort Laramie, Wyoming"),
            Command::Location(Some("Fort Laramie, Wyoming".into()))
        );
    }

    #[test]
    fn skills_aliases() {
        assert_eq!(parse_command("/skills"), Command::Skills);
        assert_eq!(parse_command("/rules"), Command::Rules(None));
        assert_eq!(parse_command("/rule"), Command::Rules(None));
        assert_eq!(
            parse_command("/rules on no-unwrap"),
            Command::Rules(Some("on no-unwrap".into()))
        );
        assert_eq!(parse_command("/skill"), Command::Skills);
    }

    #[test]
    fn auth_with_and_without_inline_key() {
        assert_eq!(parse_command("/auth"), Command::Auth(None));
        assert_eq!(parse_command("/login"), Command::Auth(None));
        assert_eq!(
            parse_command("/auth sk-abc123"),
            Command::Auth(Some("sk-abc123".into()))
        );
    }

    #[test]
    fn resume_with_and_without_an_id_prefix() {
        assert_eq!(parse_command("/resume"), Command::Resume(None));
        assert_eq!(parse_command("/trails"), Command::Resume(None));
        assert_eq!(parse_command("/fork"), Command::Fork);
        assert_eq!(parse_command("/back 3"), Command::Rewind(Some("3".into())));
        assert_eq!(
            parse_command("/resume 8f3c"),
            Command::Resume(Some("8f3c".into()))
        );
    }

    #[test]
    fn retry_aliases() {
        assert_eq!(parse_command("/retry"), Command::Retry);
        assert_eq!(parse_command("/continue"), Command::Retry);
    }

    #[test]
    fn plan_keeps_raw_remainder() {
        assert_eq!(parse_command("/plan"), Command::Plan(None));
        assert_eq!(parse_command("/plans"), Command::Plan(None));
        assert_eq!(
            parse_command("/plan approve .oxen-harness/plans/my plan.md"),
            Command::Plan(Some("approve .oxen-harness/plans/my plan.md".into()))
        );
    }

    #[test]
    fn compression_with_and_without_mode() {
        assert_eq!(parse_command("/compression"), Command::Compression(None));
        assert_eq!(
            parse_command("/compress audit"),
            Command::Compression(Some("audit".into()))
        );
    }

    #[test]
    fn unknown_slash_command_is_treated_as_prompt() {
        assert_eq!(
            parse_command("/frobnicate now"),
            Command::Prompt("/frobnicate now".into())
        );
    }

    #[test]
    fn registry_rows_are_well_formed_and_unambiguous() {
        use std::collections::HashSet;
        let mut seen = HashSet::new();
        for spec in SLASH_COMMANDS {
            // Every name/alias is slash-prefixed, unique, and actually parses
            // to its own command (never falls through to Prompt).
            for cmd in std::iter::once(&spec.name).chain(spec.aliases) {
                assert!(cmd.starts_with('/'), "`{cmd}` must start with /");
                assert!(seen.insert(*cmd), "`{cmd}` is claimed twice");
                assert!(
                    !matches!(parse_command(cmd), Command::Prompt(_)),
                    "`{cmd}` must parse as a command"
                );
            }
            assert!(
                !spec.description.is_empty(),
                "{} needs a description for the completion list",
                spec.name
            );
        }
    }
}
