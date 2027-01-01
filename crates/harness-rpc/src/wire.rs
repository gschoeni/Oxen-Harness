//! The native protocol acknowledges admission. ACP keeps the prompt request open until settlement.
use super::Mode;
use base64::Engine as _;
use harness_llm::Attachment;
use serde_json::{json, Value};

pub struct Request {
    pub id: Value,
    pub method: String,
    pub params: Value,
}
pub enum Input {
    Command(Request),
    /// The option a client selected for a reverse permission request. `None`
    /// for a cancellation, an error or a malformed reply.
    Permission {
        key: String,
        choice: Option<String>,
    },
    Ignore,
}

impl Mode {
    pub fn error(self, id: &Value, code: i32, message: &str) -> Value {
        match self {
            Self::Acp => json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}),
            Self::Native => {
                json!({"id":id,"type":"response","success":false,"code":code,"error":message})
            }
        }
    }
    pub fn reply(self, id: &Value, result: Value) -> Value {
        match self {
            Self::Acp => json!({"jsonrpc":"2.0","id":id,"result":result}),
            Self::Native => json!({"id":id,"type":"response","success":true,"data":result}),
        }
    }
    pub fn decode(self, frame: Option<Value>) -> Result<Input, Value> {
        let invalid = || self.error(&Value::Null, -32600, "invalid request");
        let Some(v) = frame else {
            return Err(self.error(&Value::Null, -32700, "invalid JSON or record exceeds 8 MiB"));
        };
        let id = &v["id"];
        if !id.is_null() && !id.is_string() && !id.is_i64() && !id.is_u64() {
            return Err(invalid());
        }
        let (method, params) = match self {
            Self::Acp => {
                // Even a malformed response to our reverse request must
                // release the waiter. Only an explicit valid grant allows it.
                if let Some(key) = id
                    .as_str()
                    .filter(|k| k.starts_with("approval-") && v.get("method").is_none())
                {
                    let outcome = &v["result"]["outcome"];
                    let valid = v["jsonrpc"] == "2.0"
                        && v.get("error").is_none()
                        && outcome["outcome"] == "selected";
                    return Ok(Input::Permission {
                        key: key.into(),
                        choice: outcome["optionId"]
                            .as_str()
                            .filter(|_| valid)
                            .map(str::to_owned),
                    });
                }
                if v["jsonrpc"] != "2.0" {
                    return Err(invalid());
                }
                if v.get("method").is_none()
                    && (v.get("result").is_some() || v.get("error").is_some())
                {
                    return Ok(Input::Ignore);
                }
                let method = v["method"].as_str().ok_or_else(invalid)?;
                if v.get("id").is_none() {
                    if method != "session/cancel" || !v["params"]["sessionId"].is_string() {
                        return Ok(Input::Ignore);
                    }
                } else if id.is_null() || method == "session/cancel" {
                    return Err(invalid());
                }
                let params = v.get("params").cloned().unwrap_or_else(|| json!({}));
                if !params.is_object() {
                    return Err(self.error(id, -32602, "expected a parameter object"));
                }
                (method, params)
            }
            Self::Native => {
                if id.is_null() {
                    return Err(invalid());
                }
                let method = match v["type"].as_str().ok_or_else(invalid)? {
                    "initialize" => "initialize",
                    "new_session" => "session/new",
                    "resume_session" => "session/load",
                    "list_sessions" => "session/list",
                    "read_session" => "read",
                    "get_usage" => "usage",
                    "prompt" => "session/prompt",
                    "cancel" => "session/cancel",
                    "set_model" => "session/set_config_option",
                    "get_state" => "state",
                    "get_messages" => "messages",
                    "interject" => "interject",
                    "answer_question" => "answer_question",
                    "answer_approval" => "answer_approval",
                    "close_session" => "session/close",
                    _ => return Err(self.error(id, -32601, "unknown command")),
                };
                let mut params = v.clone();
                params["sessionId"] = v["session"].clone();
                (method, params)
            }
        };
        Ok(Input::Command(Request {
            id: id.clone(),
            method: method.into(),
            params,
        }))
    }
    pub fn hello(self) -> Value {
        match self {
            Self::Acp => json!({"protocolVersion":1,
                "agentInfo":{"name":"oxen-harness","title":"Oxen Harness","version":env!("CARGO_PKG_VERSION")},
                "agentCapabilities":{"loadSession":true,"sessionCapabilities":{"list":{},"close":{}},
                "promptCapabilities":{"image":true},
                "mcpCapabilities":{"http":true,"sse":false}},"authMethods":[]}),
            Self::Native => {
                json!({"version":1,"agent":"oxen-harness","harness":env!("CARGO_PKG_VERSION"),
                    "commands":NATIVE_COMMANDS})
            }
        }
    }

    /// The text of a prompt and the files sent with it. ACP carries images
    /// inline as base64 blocks. The native protocol names files the harness
    /// can read itself, since both ends share a machine.
    pub fn prompt(self, params: &Value) -> Result<(String, Vec<Attachment>), String> {
        let mut attachments = Vec::new();
        let text = match self {
            Self::Acp => {
                let mut text = Vec::new();
                for block in params["prompt"]
                    .as_array()
                    .ok_or("prompt must be a list of content blocks")?
                {
                    match block["type"].as_str() {
                        Some("text") => text.push(block["text"].as_str().ok_or("missing text")?),
                        Some("image") => attachments.push(image(block, attachments.len() + 1)?),
                        _ => return Err("only text and image prompts are supported".into()),
                    }
                }
                text.join("\n")
            }
            Self::Native => {
                if let Some(paths) = params.get("attachments").filter(|v| !v.is_null()) {
                    for path in paths
                        .as_array()
                        .ok_or("attachments must be a list of paths")?
                    {
                        let path = path.as_str().ok_or("attachments must be a list of paths")?;
                        if !std::path::Path::new(path).is_absolute() {
                            return Err(format!("attachment path must be absolute: {path}"));
                        }
                        attachments.push(Attachment::from_path(path).map_err(|e| e.to_string())?);
                    }
                }
                params["prompt"]
                    .as_str()
                    .ok_or("missing prompt")?
                    .to_string()
            }
        };
        // A picture alone is something to say.
        if text.trim().is_empty() && attachments.is_empty() {
            return Err("empty prompt".into());
        }
        Ok((text, attachments))
    }

    /// What `oxen-harness capabilities` prints: enough for a client to decide
    /// what it can use without parsing help text or trying a command.
    pub fn capabilities() -> Value {
        json!({
            "agent": "oxen-harness",
            "version": env!("CARGO_PKG_VERSION"),
            "acp": {"protocolVersion": 1, "command": ["acp"], "promptImages": true,
                    "permissionOptions": super::events::decisions(true, true)},
            "rpc": {"version": 1, "command": ["rpc"], "commands": NATIVE_COMMANDS,
                    "approvalDecisions": super::events::decisions(true, true)},
            // What a launcher that opens the terminal session can count on.
            "interactive": {"options": ["--prompt", "--resume", "--continue"],
                    "statusFile": {"path": "sessions/<pid>.json", "pending": true}},
        })
    }
}

/// Every native command after `initialize`, as `initialize` reports them.
const NATIVE_COMMANDS: &[&str] = &[
    "new_session",
    "resume_session",
    "list_sessions",
    "read_session",
    "get_usage",
    "prompt",
    "cancel",
    "interject",
    "get_state",
    "get_messages",
    "set_model",
    "answer_question",
    "answer_approval",
    "close_session",
];

/// One inline ACP image block as an attachment. The bytes say what kind of
/// image it is. The declared type only names the file.
fn image(block: &Value, ordinal: usize) -> Result<Attachment, String> {
    let data = block["data"]
        .as_str()
        .ok_or("image block is missing data")?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|_| "image data is not valid base64")?;
    let extension = match block["mimeType"].as_str() {
        Some("image/jpeg") => "jpg",
        Some("image/gif") => "gif",
        Some("image/webp") => "webp",
        _ => "png",
    };
    let attachment = Attachment::from_bytes(format!("image-{ordinal}.{extension}"), bytes)
        .map_err(|e| e.to_string())?;
    // Every format ACP clients send decodes, so one with no size is not an image.
    if attachment.dimensions.is_none() {
        return Err("image data is not a readable image".into());
    }
    Ok(attachment)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_permission_responses_unblock_without_granting_access() {
        let grant = json!({"outcome":{"outcome":"selected","optionId":"once"}});
        for reply in [
            json!({"id":"approval-5","jsonrpc":"2.0"}),
            json!({"id":"approval-5","result":grant}),
            json!({"id":"approval-5","jsonrpc":"2.0","result":grant,"error":{}}),
            json!({"id":"approval-5","jsonrpc":"2.0","result":{"outcome":{"outcome":"cancelled"}}}),
        ] {
            assert!(
                matches!(Mode::Acp.decode(Some(reply)), Ok(Input::Permission {key, choice:None}) if key=="approval-5")
            );
        }
        let reply = json!({"id":"approval-5","jsonrpc":"2.0","result":grant});
        assert!(
            matches!(Mode::Acp.decode(Some(reply)), Ok(Input::Permission {choice:Some(c), ..}) if c=="once")
        );
    }
}
