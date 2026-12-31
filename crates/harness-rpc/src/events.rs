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

pub fn permission(
    sid: &str,
    key: &str,
    call: &str,
    tool: &str,
    command: &str,
    reasons: &[String],
) -> Value {
    let title = format!("{tool} {command}\n{}", reasons.join("\n"));
    json!({"jsonrpc":"2.0","id":key,"method":"session/request_permission","params":{
        "sessionId":sid,"toolCall":{"toolCallId":call,"title":title.trim(),"kind":kind(tool),"status":"pending"},
        "options":[{"optionId":"once","name":"Allow once","kind":"allow_once"},
                   {"optionId":"deny","name":"Deny","kind":"reject_once"}]}})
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
