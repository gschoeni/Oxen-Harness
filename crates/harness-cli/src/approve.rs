//! Terminal approver for the permission gate.
//!
//! Bridges [`harness_permissions::CommandApprover`] to the interactive
//! [`crate::picker`], exactly the way [`crate::ask`] bridges the question
//! tool: the blocking picker runs on a `spawn_blocking` thread, a non-TTY
//! session returns `None` (the gate then declines rather than hanging), and
//! typing free text into the picker denies with the user's words sent to the
//! model — "no, because…" costs one line.

use std::io::IsTerminal;

use async_trait::async_trait;
use harness_permissions::{ApprovalDecision, ApprovalKind, ApprovalRequest, CommandApprover};

use crate::picker::{self, Choice};
use crate::theme::Ui;

const RUN_ONCE: &str = "Run once";
const ALLOW_SESSION: &str = "Allow for this session";
const ALLOW_PROJECT: &str = "Allow for this project";
const MOVE_TO_TRASH: &str = "Move to trash instead";
const ALLOW_ALL: &str = "Dangerously allow everything";
const DENY: &str = "Deny";

/// Asks for command approval through the terminal picker.
pub struct CliApprover {
    ui: Ui,
}

impl CliApprover {
    pub fn new(ui: Ui) -> Self {
        Self { ui }
    }
}

#[async_trait]
impl CommandApprover for CliApprover {
    async fn approve(&self, request: &ApprovalRequest) -> Result<Option<ApprovalDecision>, String> {
        if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
            return Ok(None);
        }
        let ui = self.ui.clone();
        let request = request.clone();
        let _waiting = crate::presence::waiting(&waiting_for(&request), pending(&request));
        tokio::task::spawn_blocking(move || prompt(&ui, &request))
            .await
            .map_err(|e| format!("approval prompt panicked: {e}"))?
    }
}

/// The choices an approval offers, in the order the picker shows them:
/// `(label, description, role)`. The role is what the status file calls the
/// choice, so a program answering for the person never matches a label.
fn choices(request: &ApprovalRequest) -> Vec<(&'static str, String, &'static str)> {
    let mut choices = vec![
        (
            RUN_ONCE,
            "Execute this one time; ask again next time".to_string(),
            "allow_once",
        ),
        (
            ALLOW_SESSION,
            format!("Don't ask again this session for {}", request.grant_label),
            "allow_session",
        ),
    ];
    if request.offer_project_grant {
        choices.push((
            ALLOW_PROJECT,
            format!(
                "Don't ask again in this project for {} (saved to .oxen-harness/permissions.json)",
                request.grant_label
            ),
            "allow_project",
        ));
    }
    if request.offer_trash {
        choices.push((
            MOVE_TO_TRASH,
            "Relocate the files into ~/.oxen-harness/trash (kept 7 days) instead of deleting"
                .to_string(),
            "trash",
        ));
    }
    choices.push((
        ALLOW_ALL,
        "Switch this session to yolo mode — bypasses every prompt from here on \
         (hard limits like `rm -rf /` still refuse). /permissions switches back."
            .to_string(),
        "allow_all",
    ));
    choices.push((
        DENY,
        "Don't run it — or type your own reason to send back to the model".to_string(),
        "deny",
    ));
    choices
}

/// The approval as the status file describes it, for a program to answer.
fn pending(request: &ApprovalRequest) -> crate::presence::Pending {
    let choices = choices(request);
    crate::presence::Pending::approval(
        &waiting_for(request),
        &request.tool,
        &request.command,
        choices
            .iter()
            .map(|(label, description, role)| (*label, description.as_str(), *role)),
    )
}

fn prompt(ui: &Ui, request: &ApprovalRequest) -> Result<Option<ApprovalDecision>, String> {
    let question = question_text(request);
    let options: Vec<Choice> = choices(request)
        .into_iter()
        .map(|(label, description, _)| Choice::new(label, description))
        .collect();

    let selected = picker::select(ui, "approval", &question, &options, false)
        .map_err(|e| format!("terminal error: {e}"))?;
    let Some(selected) = selected else {
        // Esc / Ctrl-C on the prompt: the safe reading is "no".
        return Ok(Some(ApprovalDecision::Deny));
    };
    let answer = selected.into_iter().next().unwrap_or_default();
    Ok(Some(match answer.as_str() {
        RUN_ONCE => ApprovalDecision::AllowOnce,
        ALLOW_SESSION => ApprovalDecision::AllowSession,
        ALLOW_PROJECT => ApprovalDecision::AllowProject,
        MOVE_TO_TRASH => ApprovalDecision::MoveToTrash,
        ALLOW_ALL => ApprovalDecision::AllowAllBypass,
        DENY => ApprovalDecision::Deny,
        // Anything else is the free-text row: a denial in the user's words.
        other => ApprovalDecision::DenyWithMessage(other.to_string()),
    }))
}

/// What the session is stopped on, in a few words for its status file:
/// "approve shell: git push origin main".
fn waiting_for(request: &ApprovalRequest) -> String {
    let what = match request.kind {
        ApprovalKind::Shell => "shell",
        ApprovalKind::FileEdit => "write",
        ApprovalKind::TaskKill => "kill",
        ApprovalKind::McpTool => "tool",
    };
    let subject = request.command.lines().next().unwrap_or_default().trim();
    format!("approve {what}: {subject}")
}

/// The prompt body: what wants to run, and why it was flagged.
fn question_text(request: &ApprovalRequest) -> String {
    let action = match request.kind {
        ApprovalKind::Shell => "The agent wants to run:",
        ApprovalKind::FileEdit => "The agent wants to write:",
        ApprovalKind::TaskKill => "The agent wants to kill a background task:",
        ApprovalKind::McpTool => "The agent wants to use an MCP server's tool:",
    };
    let mut text = format!("{action}\n\n{}\n", command_block(&request.command));
    if !request.reasons.is_empty() {
        text.push_str(&format!("\nFlagged: {}.", request.reasons.join("; ")));
    }
    text.push_str("\nAllow it?");
    text
}

/// Rows of the command shown in the prompt before the block is cut short.
/// The picker redraws its card by counting rows, so a card taller than the
/// terminal would smear on every keypress; a heredoc'd script longer than
/// this shows its head and says how much follows.
const MAX_COMMAND_LINES: usize = 40;

/// The command as an indented block: every line (not just the first) sits
/// four columns in, and an overlong script is cut with a note so the card
/// stays shorter than the screen.
fn command_block(command: &str) -> String {
    let lines: Vec<&str> = command.trim_end().lines().collect();
    let shown = lines.len().min(MAX_COMMAND_LINES);
    let mut block: Vec<String> = lines[..shown]
        .iter()
        .map(|l| format!("    {}", l.trim_end()))
        .collect();
    if lines.len() > shown {
        block.push(format!("    … (+{} more lines)", lines.len() - shown));
    }
    block.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_permissions::Risk;

    fn request(kind: ApprovalKind) -> ApprovalRequest {
        ApprovalRequest {
            call_id: None,
            kind,
            tool: "run_shell".into(),
            command: "rm -rf ./build".into(),
            risk: Risk::Dangerous,
            reasons: vec!["deletes files (rm)".into()],
            grant_label: "this exact command".into(),
            offer_project_grant: true,
            offer_trash: true,
        }
    }

    #[test]
    fn the_status_file_offers_the_picker_s_choices_in_its_order() {
        let roles = |request: &ApprovalRequest| -> Vec<&str> {
            choices(request).iter().map(|c| c.2).collect()
        };
        let mut req = request(ApprovalKind::Shell);
        assert_eq!(
            roles(&req),
            [
                "allow_once",
                "allow_session",
                "allow_project",
                "trash",
                "allow_all",
                "deny"
            ]
        );
        req.offer_project_grant = false;
        req.offer_trash = false;
        assert_eq!(
            roles(&req),
            ["allow_once", "allow_session", "allow_all", "deny"]
        );

        let json = serde_json::to_value(pending(&req)).unwrap();
        assert_eq!(json["kind"], "approval");
        assert_eq!(json["question"], "approve shell: rm -rf ./build");
        assert_eq!(json["command"], "rm -rf ./build");
        assert_eq!(json["options"][0]["label"], RUN_ONCE);
        assert_eq!(json["options"][3]["role"], "deny");
    }

    #[test]
    fn question_names_the_command_and_the_reasons() {
        let text = question_text(&request(ApprovalKind::Shell));
        assert!(text.contains("rm -rf ./build"));
        assert!(text.contains("deletes files"));
        let edit = question_text(&request(ApprovalKind::FileEdit));
        assert!(edit.contains("wants to write"));
    }

    #[test]
    fn multi_line_commands_indent_every_line_and_cap_the_block() {
        let mut req = request(ApprovalKind::Shell);
        req.command = "cd /tmp && python3 - <<'PY'\nimport json\nprint(1)\nPY".into();
        let text = question_text(&req);
        assert!(text.contains(
            "\n    cd /tmp && python3 - <<'PY'\n    import json\n    print(1)\n    PY\n"
        ));

        let long: Vec<String> = (0..100).map(|i| format!("echo {i}")).collect();
        req.command = long.join("\n");
        let text = question_text(&req);
        assert!(text.contains("    echo 39\n"));
        assert!(!text.contains("echo 40\n"));
        assert!(text.contains("… (+60 more lines)"));
    }
}
