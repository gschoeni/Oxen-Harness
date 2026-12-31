//! The one place an [`AgentEvent`] becomes terminal presentation.
//!
//! Both CLI surfaces — the classic cooked-mode renderer
//! ([`crate::render::TurnRenderer`]) and the live composer
//! (`live::events`) — consume the [`Cue`] produced here, so per-event
//! formatting (tool lines, diffs, plan checklists, retry notices) exists
//! once and the two surfaces cannot drift apart. The writers keep only what
//! genuinely differs: spinner mechanics, the scroll region, pinned meters,
//! and the picker screen hand-off.
//!
//! A new [`AgentEvent`] variant is one arm in [`cue_for`] — the exhaustive
//! match makes the compiler point here, and both surfaces pick it up.

use harness_agent::AgentEvent;

use crate::render::truncate;
use crate::theme::Ui;

/// Which indicator should run after a cue's lines are printed.
pub(crate) enum NextSpinner {
    /// The between-steps "thinking" indicator.
    Thinking,
    /// A tool is running; show its verb (and target) with the timer.
    Working {
        tool: String,
        target: Option<String>,
    },
}

/// What one agent event asks the rendering surface to do.
pub(crate) enum Cue {
    /// Assistant text: append to the (surface-owned) markdown stream.
    Token(String),
    /// The model's thinking, which only the live view shows. Scripts read what
    /// `-p` prints, and thinking can run to pages.
    Thinking(String),
    /// Styled lines for the transcript, then switch the indicator.
    Block {
        lines: Vec<String>,
        then: NextSpinner,
    },
    /// `spawn_agents` started: print the announcement; the fleet display owns
    /// activity from here (the cooked painter or the live pinned block).
    FleetStart {
        lines: Vec<String>,
    },
    /// The ask-user picker takes the screen (suppress all tool chrome).
    AskUserStart,
    /// The picker returned the screen; resume thinking.
    AskUserEnd,
    /// A gated tool call awaits the user's approval decision.
    ApprovalPending,
    /// The decision landed; print it and resume thinking.
    ApprovalResolved {
        line: String,
    },
    /// `web_search` ran without a key: flag the post-turn prompt, show a
    /// friendlier line than the raw error.
    BraveKeyMissing {
        line: String,
    },
    /// Live pins the context meters from these figures; classic ignores it.
    Usage {
        context_tokens: usize,
        prompt_tokens_used: usize,
        completion_tokens_used: usize,
    },
    /// A generation-speed reading: live shows it on the meter; classic
    /// ignores it.
    Throughput(harness_agent::Throughput),
    /// The context was compacted (`total` times so far): live counts it on
    /// the context meter; classic reads it off the agent for the trailer.
    Compacted {
        total: usize,
    },
    /// Compression savings: live carries `savings` on the spend meter,
    /// classic scrolls `scroll_line` into the transcript.
    Compression {
        savings: crate::turn::Savings,
        scroll_line: String,
    },
    /// Nothing to show on this surface.
    /// A tool attached an image for the model; the live surface draws it
    /// inline where the terminal can, after `line`.
    Image {
        line: String,
        path: String,
    },
    /// A chunk of a running command's live output; the live surface shows a
    /// tail of it in a pinned card, the classic renderer waits for the end.
    ToolProgress {
        call_id: String,
        chunk: String,
    },
    Ignore,
}

/// Map one event to its presentation. Pure — no terminal, fully testable.
pub(crate) fn cue_for(ui: &Ui, event: &AgentEvent) -> Cue {
    match event {
        AgentEvent::Token(t) => Cue::Token(t.clone()),
        AgentEvent::Reasoning(t) => Cue::Thinking(t.clone()),
        // The model started writing a canvas; surface it while its content
        // streams in (the full preview prints on ToolStart).
        AgentEvent::ToolPending { name, .. } if name == harness_tools::CANVAS_TOOL => Cue::Block {
            lines: vec![format!(
                "  {} {}",
                ui.green("📄"),
                ui.dim("writing canvas…")
            )],
            then: NextSpinner::Working {
                tool: name.clone(),
                target: None,
            },
        },
        // A generation's prompt streams in as arguments; say what's coming
        // (the full block prints on ToolStart).
        AgentEvent::ToolPending { name, .. }
            if name == harness_media::GENERATE_IMAGE_TOOL
                || name == harness_media::GENERATE_VIDEO_TOOL =>
        {
            let video = name == harness_media::GENERATE_VIDEO_TOOL;
            Cue::Block {
                lines: vec![format!(
                    "  {} {}",
                    ui.green(if video { "🎬" } else { "🎨" }),
                    ui.dim(if video {
                        "writing a video prompt…"
                    } else {
                        "writing an image prompt…"
                    })
                )],
                then: NextSpinner::Working {
                    tool: name.clone(),
                    target: None,
                },
            }
        }
        AgentEvent::ToolPending { .. } => Cue::Ignore,
        AgentEvent::ToolStart {
            name, arguments, ..
        } => tool_start_cue(ui, name, arguments),
        AgentEvent::ToolEnd { name, result, .. } => tool_end_cue(ui, name, result),
        AgentEvent::ApprovalPending { .. } => Cue::ApprovalPending,
        AgentEvent::ApprovalResolved {
            command, decision, ..
        } => Cue::ApprovalResolved {
            line: format!(
                "  {} {}",
                ui.brown("🛡"),
                ui.dim(&format!("{decision} — {}", truncate(command, 100))),
            ),
        },
        AgentEvent::Usage {
            context_tokens,
            prompt_tokens_used,
            completion_tokens_used,
            ..
        } => Cue::Usage {
            context_tokens: *context_tokens,
            prompt_tokens_used: *prompt_tokens_used,
            completion_tokens_used: *completion_tokens_used,
        },
        AgentEvent::Throughput(reading) => Cue::Throughput(reading.clone()),
        // Another round is starting because of a corrective: say why, and
        // close the reply that was streaming so the next one starts clean.
        AgentEvent::Nudged { reason } => Cue::Block {
            lines: vec![format!(
                "  {} {}",
                ui.brown("↻"),
                ui.dim(&format!("nudge: {reason}"))
            )],
            then: NextSpinner::Thinking,
        },
        AgentEvent::ImageAttached { path } => Cue::Image {
            line: format!(
                "  {} {}",
                ui.green("🖼"),
                ui.dim(&format!(
                    "image attached for the model: {}",
                    std::path::Path::new(path)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.clone())
                ))
            ),
            path: path.clone(),
        },
        // A message typed mid-turn just reached the model: say so at the
        // point in the transcript where it landed, since the echo printed
        // when it was typed only promised delivery.
        AgentEvent::Interjected { text } => Cue::Block {
            lines: vec![format!(
                "  {} {}",
                ui.brown("🗣 sent:"),
                ui.cream(&truncate(text.lines().next().unwrap_or(text), 80))
            )],
            then: NextSpinner::Thinking,
        },
        AgentEvent::AsideDelivered { title, .. } => Cue::Block {
            lines: vec![format!(
                "  {} {}",
                ui.green("⚙"),
                ui.dim(&format!("{title} — delivered to the model"))
            )],
            then: NextSpinner::Thinking,
        },
        // A background command finished and its output went to the model:
        // one quiet line so the model's next move has a visible cause.
        AgentEvent::BackgroundTaskDone {
            task_id,
            command,
            exit_code,
        } => Cue::Block {
            lines: vec![format!(
                "  {} {}",
                ui.green("⚙"),
                ui.dim(&harness_agent::event::background_task_notice(
                    *task_id,
                    &truncate(command, 80),
                    *exit_code,
                )),
            )],
            then: NextSpinner::Thinking,
        },
        AgentEvent::CheckpointSkipped { reason } => Cue::Block {
            lines: vec![format!(
                "  {} {}",
                ui.brown("⊘"),
                ui.dim(&format!("no checkpoint — {reason}")),
            )],
            then: NextSpinner::Thinking,
        },
        // /memories marks active copies on demand. Recall can repeat on every turn.
        AgentEvent::MemoriesUsed { .. } => Cue::Ignore,
        AgentEvent::MemoryNotice { text, saved } => {
            let hint = if *saved { " · /memories undo" } else { "" };
            Cue::Block {
                lines: vec![format!(
                    "  {} {}",
                    ui.accent("✦"),
                    ui.dim(&format!("{text}{hint}"))
                )],
                then: NextSpinner::Thinking,
            }
        }
        // Housekeeping, not conversation: the context meter carries the count.
        AgentEvent::Compacted { total, .. } => Cue::Compacted { total: *total },
        AgentEvent::Compression {
            mode,
            saved_tokens,
            total_saved_tokens,
            ..
        } => {
            let verb = if mode == "audit" {
                "would save"
            } else {
                "saved"
            };
            Cue::Compression {
                savings: crate::turn::Savings {
                    audit: mode == "audit",
                    tokens: *total_saved_tokens,
                },
                scroll_line: format!(
                    "  {} {}",
                    ui.brown("⊙"),
                    ui.dim(&format!(
                        "compression {verb} ~{saved_tokens} tokens this call ({total_saved_tokens} total)"
                    )),
                ),
            }
        }
        // A transient provider/network failure being retried with backoff;
        // show it so the pause reads as a hiccup, not a hang.
        AgentEvent::Retrying {
            attempt,
            max_attempts,
            delay_ms,
            error,
            switching_to,
            ..
        } => Cue::Block {
            lines: vec![format!(
                "  {} {}",
                ui.red("⚠"),
                ui.dim(&crate::turn::retry_notice(
                    *attempt,
                    *max_attempts,
                    *delay_ms,
                    error,
                    switching_to.as_deref(),
                )),
            )],
            then: NextSpinner::Thinking,
        },
        // The live view pins these itself while the call is being written, in
        // live::events, and the classic renderer waits for the whole call.
        AgentEvent::ToolDelta { .. } => Cue::Ignore,
        // Live command output paints in the live surface's pinned card (see
        // `live::events`); the classic renderer waits for the result.
        AgentEvent::ToolProgress { call_id, chunk, .. } => Cue::ToolProgress {
            call_id: call_id.clone(),
            chunk: chunk.clone(),
        },
    }
}

fn tool_start_cue(ui: &Ui, name: &str, arguments: &str) -> Cue {
    // The picker draws its own UI and reads keys — no tool chrome at all.
    if name == harness_tools::ASK_USER_TOOL {
        return Cue::AskUserStart;
    }
    // The fleet paints its own multi-lane display while it runs.
    if name == harness_agent::FLEET_TOOL {
        return Cue::FleetStart {
            lines: vec![format!(
                "  {} {}",
                ui.green("🐂"),
                ui.dim("spawning agents…")
            )],
        };
    }
    let target = crate::live::tool_target(arguments);
    // A plan update prints the full checklist block (its result is just a
    // text echo, suppressed on ToolEnd).
    if name == harness_tools::PLAN_TOOL {
        return Cue::Block {
            lines: crate::plan::render_plan_block(ui, arguments).unwrap_or_default(),
            then: NextSpinner::Thinking,
        };
    }
    // A canvas previews the document inline; the result line then reports
    // the saved path / browser open.
    if name == harness_tools::CANVAS_TOOL {
        return Cue::Block {
            lines: crate::canvas::render_canvas_block(ui, arguments).unwrap_or_default(),
            then: NextSpinner::Working {
                tool: name.to_string(),
                target,
            },
        };
    }
    // A generation shows its model, prompt, and references; the result
    // line then reports the saved files (and the image draws inline).
    if name == harness_media::GENERATE_IMAGE_TOOL || name == harness_media::GENERATE_VIDEO_TOOL {
        return Cue::Block {
            lines: crate::media::render_generation_block(ui, name, arguments).unwrap_or_default(),
            then: NextSpinner::Working {
                tool: name.to_string(),
                target: None,
            },
        };
    }
    // File writes/edits show a colored diff instead of the generic one-line
    // tool preview.
    let lines = match crate::diff::render_file_preview(ui, name, arguments) {
        Some(block) => block,
        None => {
            let verbs = ui.tool_verbs(name);
            let verb = verbs.first().map(String::as_str).unwrap_or("Working");
            vec![format!(
                "  {} {}  {}",
                ui.green("◆"),
                ui.accent(verb),
                ui.dim(&format!("{name}({})", truncate(arguments, 100))),
            )]
        }
    };
    Cue::Block {
        lines,
        then: NextSpinner::Working {
            tool: name.to_string(),
            target,
        },
    }
}

fn tool_end_cue(ui: &Ui, name: &str, result: &str) -> Cue {
    if name == harness_tools::ASK_USER_TOOL {
        return Cue::AskUserEnd;
    }
    // The plan block already printed on ToolStart; its result is an echo.
    if name == harness_tools::PLAN_TOOL {
        return Cue::Block {
            lines: Vec::new(),
            then: NextSpinner::Thinking,
        };
    }
    // Web search with no key: flag it for a prompt after the turn, and show
    // a friendlier line than the raw error.
    if name == harness_tools::WEB_SEARCH_TOOL
        && result.contains(harness_tools::web::WEB_SEARCH_NO_KEY)
    {
        return Cue::BraveKeyMissing {
            line: format!(
                "  {} {}",
                ui.brown("└─"),
                ui.dim("no Brave API key — you'll be prompted to add one below"),
            ),
        };
    }
    Cue::Block {
        lines: vec![format!(
            "  {} {}",
            ui.brown("└─"),
            ui.dim(&crate::live::summarize_result(result, 140)),
        )],
        then: NextSpinner::Thinking,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ui() -> Ui {
        Ui::plain()
    }

    #[test]
    fn compaction_prints_nothing_and_carries_the_count_for_the_meter() {
        let event = AgentEvent::Compacted {
            detail: "pruned ~900 chars".into(),
            total: 2,
        };
        assert!(matches!(
            cue_for(&ui(), &event),
            Cue::Compacted { total: 2 }
        ));
    }

    #[test]
    fn recalling_project_memories_is_silent_on_both_terminal_surfaces() {
        for revisions in [vec!["one".into()], vec!["one".into(), "two".into()]] {
            let event = AgentEvent::MemoriesUsed { revisions };
            assert!(matches!(cue_for(&ui(), &event), Cue::Ignore));
        }
    }

    #[test]
    fn generic_tool_start_formats_verb_name_and_args() {
        let cue = cue_for(
            &ui(),
            &AgentEvent::ToolStart {
                call_id: "c".into(),
                name: "shell".into(),
                arguments: r#"{"command":"ls -la"}"#.into(),
            },
        );
        let Cue::Block { lines, then } = cue else {
            panic!("generic tool start should be a block");
        };
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("shell("), "line: {}", lines[0]);
        assert!(matches!(
            then,
            NextSpinner::Working { ref tool, ref target }
                if tool == "shell" && target.as_deref() == Some("ls -la")
        ));
    }

    #[test]
    fn plan_file_previews_show_only_the_path() {
        let args = r#"{"path":"./.oxen-harness/plans/cache.md","contents":"Use a cache"}"#;
        let Cue::Block { lines, .. } = tool_start_cue(&ui(), "write_file", args) else {
            panic!("missing plan file preview")
        };
        assert!(lines[0].contains("cache.md"));
        assert!(!lines.join("\n").contains("Use a cache"));
    }

    #[test]
    fn plan_updates_render_the_checklist_on_both_surfaces() {
        let args = r#"{"plan":[{"content":"write code","status":"completed"},{"content":"test","status":"pending"}]}"#;
        let cue = cue_for(
            &ui(),
            &AgentEvent::ToolStart {
                call_id: "c".into(),
                name: harness_tools::PLAN_TOOL.into(),
                arguments: args.into(),
            },
        );
        let Cue::Block { lines, then } = cue else {
            panic!("plan start should be a block");
        };
        assert!(
            lines.iter().any(|l| l.contains("write code")),
            "plan checklist must render: {lines:?}"
        );
        assert!(matches!(then, NextSpinner::Thinking));
        // …and its ToolEnd echo is suppressed (an empty block).
        let cue = cue_for(
            &ui(),
            &AgentEvent::ToolEnd {
                failed: false,
                call_id: "c".into(),
                name: harness_tools::PLAN_TOOL.into(),
                result: "plan updated".into(),
            },
        );
        let Cue::Block { lines, .. } = cue else {
            panic!("plan end should be a block");
        };
        assert!(lines.is_empty(), "plan result echo must be suppressed");
    }

    #[test]
    fn approval_events_map_to_the_hand_off_cues() {
        assert!(matches!(
            cue_for(
                &ui(),
                &AgentEvent::ApprovalPending {
                    name: "shell".into(),
                    command: "make deploy".into()
                }
            ),
            Cue::ApprovalPending
        ));
        let cue = cue_for(
            &ui(),
            &AgentEvent::ApprovalResolved {
                name: "shell".into(),
                command: "make deploy".into(),
                decision: "approved".into(),
            },
        );
        let Cue::ApprovalResolved { line } = cue else {
            panic!("resolved should carry its line");
        };
        assert!(line.contains("approved — make deploy"));
    }

    #[test]
    fn ask_user_suppresses_all_chrome() {
        assert!(matches!(
            cue_for(
                &ui(),
                &AgentEvent::ToolStart {
                    call_id: "c".into(),
                    name: harness_tools::ASK_USER_TOOL.into(),
                    arguments: "{}".into()
                }
            ),
            Cue::AskUserStart
        ));
        assert!(matches!(
            cue_for(
                &ui(),
                &AgentEvent::ToolEnd {
                    failed: false,
                    call_id: "c".into(),
                    name: harness_tools::ASK_USER_TOOL.into(),
                    result: "chose: yes".into()
                }
            ),
            Cue::AskUserEnd
        ));
    }

    #[test]
    fn a_delivered_mid_turn_message_is_announced_where_it_landed() {
        let cue = cue_for(
            &ui(),
            &AgentEvent::Interjected {
                text: "use the other file\nand rerun".into(),
            },
        );
        let Cue::Block { lines, .. } = cue else {
            panic!("a delivery should print a transcript line");
        };
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("sent:"), "{lines:?}");
        assert!(lines[0].contains("use the other file"), "{lines:?}");
        assert!(
            !lines[0].contains("and rerun"),
            "first line only: {lines:?}"
        );
    }

    #[test]
    fn compression_carries_the_running_savings_and_a_scroll_line() {
        let cue = cue_for(
            &ui(),
            &AgentEvent::Compression {
                mode: "audit".into(),
                saved_tokens: 120,
                total_saved_tokens: 450,
                results_compressed: 3,
            },
        );
        let Cue::Compression {
            savings,
            scroll_line,
        } = cue
        else {
            panic!("compression should carry the savings and a scroll line");
        };
        assert_eq!(
            savings,
            crate::turn::Savings {
                audit: true,
                tokens: 450
            }
        );
        assert!(scroll_line.contains("would save ~120"));
    }
}
