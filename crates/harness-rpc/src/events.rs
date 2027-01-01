//! Project only user-visible messages and tool previews onto the ACP timeline.
use harness_protocol::{ProtocolEvent, ToolPhase};
use serde_json::{json, Value};

pub fn update(sid: &str, body: Value) -> Value {
    json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":sid,"update":body}})
}
fn chunk(user: bool, text: &str) -> Value {
    let kind = if user {
        "user_message_chunk"
    } else {
        "agent_message_chunk"
    };
    json!({"sessionUpdate":kind,"content":{"type":"text","text":text}})
}
fn kind(name: &str) -> &'static str {
    match name {
        "run_shell" => "execute",
        "read_file" => "read",
        "write_file" | "edit_file" => "edit",
        "glob" | "grep" | "search" => "search",
        _ => "other",
    }
}
fn start(id: &str, name: &str, detail: &str) -> Value {
    let mut call = json!({"sessionUpdate":"tool_call","toolCallId":id,"kind":kind(name),"title":name,"status":"in_progress"});
    if let Ok(args) = serde_json::from_str::<Value>(detail) {
        if let Some(label) = args["path"].as_str().or_else(|| args["command"].as_str()) {
            call["title"] = json!(format!(
                "{name} {}",
                label.chars().take(180).collect::<String>()
            ));
        }
        call["rawInput"] = args;
    }
    call
}
fn progress(id: &str, status: &str, text: &str) -> Value {
    json!({"sessionUpdate":"tool_call_update","toolCallId":id,"status":status,
        "content":[{"type":"content","content":{"type":"text","text":text}}]})
}

pub fn live(event: &ProtocolEvent, streamed: &mut bool) -> Option<Value> {
    Some(match event {
        ProtocolEvent::TurnStarted { .. } => {
            *streamed = false;
            return None;
        }
        ProtocolEvent::Token { token, .. } => {
            *streamed = true;
            chunk(false, token)
        }
        ProtocolEvent::TurnCompleted { text, .. } if !*streamed && !text.is_empty() => {
            chunk(false, text)
        }
        ProtocolEvent::Tool {
            call_id,
            name,
            phase: ToolPhase::Start,
            detail,
            ..
        } => start(call_id, name, detail),
        ProtocolEvent::Tool {
            call_id,
            failed,
            detail,
            ..
        } => progress(
            call_id,
            if *failed { "failed" } else { "completed" },
            detail,
        ),
        ProtocolEvent::ToolProgress { call_id, chunk, .. } => {
            progress(call_id, "in_progress", chunk)
        }
        _ => return None,
    })
}

/// The decisions a client may give for one approval, in the order to show
/// them. Every request can be allowed once, allowed for the rest of the
/// session or denied. The gate says when a project-wide grant or a move to
/// the trash also applies. Switching the whole session to bypass mode is
/// left to the person at the terminal.
pub fn decisions(offer_project_grant: bool, offer_trash: bool) -> Vec<&'static str> {
    let mut offered = vec!["once", "session"];
    if offer_project_grant {
        offered.push("project");
    }
    if offer_trash {
        offered.push("trash");
    }
    offered.push("deny");
    offered
}

/// The decisions offered for a pending approval event, or none for any other.
pub fn offered(event: &ProtocolEvent) -> Vec<&'static str> {
    match event {
        ProtocolEvent::ApprovalRequest {
            offer_project_grant,
            offer_trash,
            ..
        } => decisions(*offer_project_grant, *offer_trash),
        _ => Vec::new(),
    }
}

pub struct Permission<'a> {
    pub call: &'a str,
    pub tool: &'a str,
    pub command: &'a str,
    pub reasons: &'a [String],
    /// What a lasting grant would cover, such as "this exact command".
    pub grant: &'a str,
    pub offered: &'a [&'static str],
}

pub fn permission(sid: &str, key: &str, p: &Permission) -> Value {
    let title = format!("{} {}\n{}", p.tool, p.command, p.reasons.join("\n"));
    let options: Vec<Value> = p
        .offered
        .iter()
        .map(|id| {
            let (name, kind) = match *id {
                "session" => (
                    format!("Allow {} for this session", p.grant),
                    "allow_always",
                ),
                "project" => (format!("Allow {} in this project", p.grant), "allow_always"),
                "trash" => ("Move to trash instead".to_string(), "allow_once"),
                "deny" => ("Deny".to_string(), "reject_once"),
                _ => ("Allow once".to_string(), "allow_once"),
            };
            json!({"optionId":id,"name":name,"kind":kind})
        })
        .collect();
    json!({"jsonrpc":"2.0","id":key,"method":"session/request_permission","params":{
        "sessionId":sid,"toolCall":{"toolCallId":p.call,"title":title.trim(),"kind":kind(p.tool),"status":"pending"},
        "options":options}})
}

pub fn replay(message: &Value) -> Vec<Value> {
    let role = message["role"].as_str();
    let mut updates = Vec::new();
    if role == Some("tool") {
        if let (Some(id), Some(text)) = (
            message["tool_call_id"].as_str(),
            message["content"].as_str(),
        ) {
            let status = if message["oxen_tool_failed"] == true {
                "failed"
            } else {
                "completed"
            };
            updates.push(progress(id, status, text));
        }
        return updates;
    }
    if !matches!(role, Some("user" | "assistant")) {
        return updates;
    }
    let user = role == Some("user");
    if let Some(text) = message["content"].as_str().filter(|s| !s.is_empty()) {
        updates.push(chunk(user, text));
    }
    if let Some(parts) = message["content"].as_array() {
        for part in parts {
            if let Some(text) = part["text"].as_str() {
                updates.push(chunk(user, text))
            }
        }
    }
    if let Some(calls) = message["tool_calls"].as_array() {
        for c in calls {
            let f = &c["function"];
            if let (Some(id), Some(name), Some(args)) = (
                c["id"].as_str(),
                f["name"].as_str(),
                f["arguments"].as_str(),
            ) {
                updates.push(start(id, name, args));
            }
        }
    }
    updates
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_permission_request_offers_only_what_the_gate_does() {
        assert_eq!(decisions(false, false), ["once", "session", "deny"]);
        assert_eq!(
            decisions(true, true),
            ["once", "session", "project", "trash", "deny"]
        );
        let offered = decisions(true, false);
        let request = permission(
            "s",
            "approval-1",
            &Permission {
                call: "c",
                tool: "run_shell",
                command: "git push",
                reasons: &[],
                grant: "commands starting with `git push`",
                offered: &offered,
            },
        );
        let options = request["params"]["options"].as_array().unwrap();
        let ids: Vec<_> = options.iter().map(|o| &o["optionId"]).collect();
        assert_eq!(ids, ["once", "session", "project", "deny"]);
        assert_eq!(options[1]["kind"], "allow_always");
        assert_eq!(
            options[1]["name"],
            "Allow commands starting with `git push` for this session"
        );
        assert_eq!(options[3]["kind"], "reject_once");
    }
}
