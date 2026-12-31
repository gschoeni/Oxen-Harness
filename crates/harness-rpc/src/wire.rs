//! The native protocol acknowledges admission. ACP keeps the prompt request open until settlement.
use super::Mode;
use serde_json::{json, Value};

pub struct Request {
    pub id: Value,
    pub method: String,
    pub params: Value,
}
pub enum Input {
    Command(Request),
    Permission { key: String, allow: bool },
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
                    return Ok(Input::Permission {
                        key: key.into(),
                        allow: v["jsonrpc"] == "2.0"
                            && v.get("error").is_none()
                            && outcome["outcome"] == "selected"
                            && outcome["optionId"] == "once",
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
                "mcpCapabilities":{"http":true,"sse":false}},"authMethods":[]}),
            Self::Native => {
                json!({"version":1,"agent":"oxen-harness","commands":["new_session","resume_session",
                "list_sessions","prompt","cancel","interject","get_state","get_messages","set_model",
                "answer_question","answer_approval","close_session"]})
            }
        }
    }

    pub fn prompt(self, params: &Value) -> Result<String, String> {
        let text = match self {
            Self::Acp => params["prompt"]
                .as_array()
                .ok_or("prompt must be a list of text blocks")?
                .iter()
                .map(|block| {
                    if block["type"] == "text" {
                        block["text"].as_str().ok_or("missing text")
                    } else {
                        Err("only text prompts are supported")
                    }
                })
                .collect::<Result<Vec<_>, _>>()?
                .join("\n"),
            Self::Native => params["prompt"]
                .as_str()
                .ok_or("missing prompt")?
                .to_string(),
        };
        if text.trim().is_empty() {
            return Err("empty prompt".into());
        }
        Ok(text)
    }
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
                matches!(Mode::Acp.decode(Some(reply)), Ok(Input::Permission {key, allow:false}) if key=="approval-5")
            );
        }
    }
}
