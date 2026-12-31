//! `-p --bare` — one plain model call, for scripts.
//!
//! A `-p` run is a whole agent turn: tools, project instructions, MCP servers,
//! a saved session. A script that only wants text back (name this, summarize
//! that) pays for all of it and gets a session it never wanted in its history.
//! `--bare` sends the prompt, prints the reply, and leaves nothing behind but
//! a usage row.
//!
//! With `--json-schema` the reply is JSON and nothing else: the schema goes to
//! the model as an instruction, the reply is checked against it here, and a
//! miss gets one retry that says what was wrong. That works on any model,
//! including ones whose endpoint has no structured-output mode of its own.

use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use harness_agent::{Agent, AgentConfig, RoleEfforts};
use harness_llm::OxenClient;
use harness_store::HistoryStore;
use serde_json::Value;

const DEFAULT_SYSTEM: &str = "Answer directly and concisely. Do not ask follow-up questions.";

/// Run a `--bare` prompt and return the process exit code: 0 with the reply on
/// stdout, 1 when the call fails or the reply cannot be made to fit the
/// schema, 2 when the arguments themselves are wrong.
pub(crate) async fn run(
    client: OxenClient,
    model: String,
    is_local: bool,
    args: &crate::Args,
    usage: Arc<HistoryStore>,
) -> i32 {
    let print = args.print.as_deref().unwrap_or_default();
    let Some(prompt) = super::print::resolve_prompt(print) else {
        eprintln!("--print needs a prompt: pass one as an argument or pipe it on stdin");
        return 2;
    };
    let schema = match args.json_schema.as_deref().map(parse_schema).transpose() {
        Ok(schema) => schema,
        Err(e) => {
            eprintln!("--json-schema: {e:#}");
            return 2;
        }
    };
    match execute(
        client,
        model,
        is_local,
        args,
        usage,
        &prompt,
        schema.as_ref(),
    )
    .await
    {
        Ok(reply) => {
            println!("{reply}");
            0
        }
        Err(e) => {
            eprintln!("{e:#}");
            1
        }
    }
}

async fn execute(
    client: OxenClient,
    model: String,
    is_local: bool,
    args: &crate::Args,
    usage: Arc<HistoryStore>,
    prompt: &str,
    schema: Option<&Value>,
) -> Result<String> {
    let limits = harness_runtime::limits::load();
    // Side work like this is what the small model is for. A local server
    // serves one model, an explicit --model is the caller's choice, and a
    // local smol model has no server running here.
    let model = match limits.smol_model {
        Some(smol)
            if args.model.is_none()
                && !is_local
                && crate::local::installed_local(&smol).is_none() =>
        {
            smol
        }
        _ => model,
    };
    let mut config = AgentConfig {
        max_output_tokens: harness_local::limits::max_output_tokens(&model),
        model,
        efforts: RoleEfforts {
            side: limits.reasoning_effort.side_tasks,
            ..Default::default()
        },
        // A subagent on another model (a role, a combo stage) gets that
        // model's limits, and its own endpoint when it has one.
        endpoints: Some(crate::combo::endpoints()),
        // Freeze each call's cost onto its usage row at today's rates, as the
        // interactive path does.
        price_book: Some(harness_agent::PriceBook::new(
            harness_local::rates::for_ledger,
        )),
        error_log: harness_config::paths::errors_log().ok(),
        request_log: harness_config::paths::requests_log().ok(),
        ..Default::default()
    };
    args.headless.apply(&mut config)?;
    // The spend is recorded, attributed to no session: there is none.
    let agent = Agent::detached(client, config, usage, "")?;

    let system = system_prompt(args.system.as_deref(), schema);
    let (reply, _) = agent.complete_as(&system, prompt, "bare").await?;
    let Some(schema) = schema else {
        return Ok(reply.trim().to_string());
    };
    let problem = match fit(&reply, schema) {
        Ok(json) => return Ok(json),
        Err(problem) => problem,
    };
    let again = format!(
        "{prompt}\n\nYour previous reply was:\n{reply}\n\nIt was rejected: {problem}. \
         Reply again with only the corrected JSON."
    );
    let (reply, _) = agent.complete_as(&system, &again, "bare").await?;
    fit(&reply, schema).map_err(|problem| anyhow!("the reply did not match the schema: {problem}"))
}

fn parse_schema(text: &str) -> Result<Value> {
    let schema: Value = serde_json::from_str(text).context("not valid JSON")?;
    if !schema.is_object() {
        bail!("a schema is a JSON object");
    }
    Ok(schema)
}

fn system_prompt(system: Option<&str>, schema: Option<&Value>) -> String {
    let mut text = system
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_SYSTEM)
        .to_string();
    if let Some(schema) = schema {
        text.push_str(&format!(
            "\n\nReply with a single JSON value and nothing else: no prose, no code fence. \
             It must match this JSON Schema:\n{schema}"
        ));
    }
    text
}

/// The reply as compact JSON when it holds a value that matches `schema`,
/// else what is wrong with it, in words the model can act on.
fn fit(reply: &str, schema: &Value) -> Result<String, String> {
    let value = extract_json(reply).ok_or("it was not JSON")?;
    check(schema, &value, "$")?;
    Ok(value.to_string())
}

/// Find the JSON value in a reply. Models wrap it in a code fence or a
/// sentence often enough that insisting on a bare value would waste retries.
fn extract_json(reply: &str) -> Option<Value> {
    let reply = reply.trim();
    if let Ok(value) = serde_json::from_str(reply) {
        return Some(value);
    }
    // Try the delimiter that opens first: an array of objects starts with `[`,
    // and matching its braces first would slice out just the inner object.
    let mut pairs = [('{', '}'), ('[', ']')];
    pairs.sort_by_key(|(open, _)| reply.find(*open).unwrap_or(usize::MAX));
    for (open, close) in pairs {
        let (Some(start), Some(end)) = (reply.find(open), reply.rfind(close)) else {
            continue;
        };
        if start < end {
            if let Ok(value) = serde_json::from_str(&reply[start..=end]) {
                return Some(value);
            }
        }
    }
    None
}

/// Check `value` against the part of JSON Schema this supports: `type`,
/// `enum`, `required`, `properties`, `additionalProperties: false`, `items`,
/// `minLength` and `maxLength`. Other keywords are sent to the model as
/// written but not enforced here.
fn check(schema: &Value, value: &Value, at: &str) -> Result<(), String> {
    if let Some(allowed) = schema.get("enum").and_then(Value::as_array) {
        if !allowed.contains(value) {
            return Err(format!(
                "{at} must be one of {}",
                Value::Array(allowed.clone())
            ));
        }
    }
    match schema.get("type") {
        Some(Value::String(kind)) if !is_type(value, kind) => {
            return Err(format!("{at} must be {}", article(kind)));
        }
        Some(Value::Array(kinds))
            if !kinds
                .iter()
                .filter_map(Value::as_str)
                .any(|kind| is_type(value, kind)) =>
        {
            return Err(format!(
                "{at} must be one of the types {}",
                Value::Array(kinds.clone())
            ));
        }
        _ => {}
    }
    match value {
        Value::Object(fields) => {
            for key in schema
                .get("required")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(key) = key.as_str().filter(|key| !fields.contains_key(*key)) {
                    return Err(format!("{at} is missing \"{key}\""));
                }
            }
            let properties = schema.get("properties").and_then(Value::as_object);
            let closed = schema.get("additionalProperties") == Some(&Value::Bool(false));
            for (key, field) in fields {
                match properties.and_then(|properties| properties.get(key)) {
                    Some(property) => check(property, field, &format!("{at}.{key}"))?,
                    None if closed => return Err(format!("{at} must not have \"{key}\"")),
                    None => {}
                }
            }
        }
        Value::Array(items) => {
            if let Some(item_schema) = schema.get("items").filter(|items| items.is_object()) {
                for (index, item) in items.iter().enumerate() {
                    check(item_schema, item, &format!("{at}[{index}]"))?;
                }
            }
        }
        Value::String(text) => {
            let length = text.chars().count() as u64;
            if let Some(max) = schema.get("maxLength").and_then(Value::as_u64) {
                if length > max {
                    return Err(format!(
                        "{at} must be at most {max} characters, and is {length}"
                    ));
                }
            }
            if let Some(min) = schema.get("minLength").and_then(Value::as_u64) {
                if length < min {
                    return Err(format!("{at} must be at least {min} characters"));
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn is_type(value: &Value, kind: &str) -> bool {
    match kind {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "number" => value.is_number(),
        "integer" => value.is_i64() || value.is_u64(),
        // A type this does not know is the model's to honor, not ours to enforce.
        _ => true,
    }
}

fn article(kind: &str) -> String {
    let an = matches!(kind.chars().next(), Some('a' | 'e' | 'i' | 'o' | 'u'));
    format!("{} {kind}", if an { "an" } else { "a" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn bare_args(prompt: &str) -> crate::Args {
        use clap::Parser;
        crate::Args::try_parse_from([
            "oxen-harness",
            "-p",
            prompt,
            "--bare",
            "--model",
            "chat-model",
        ])
        .expect("valid arguments")
    }

    fn sse(content: &str) -> String {
        let line = |value: Value| format!("data: {value}\n\n");
        format!(
            "{}{}data: [DONE]\n\n",
            line(json!({
                "choices": [{"index": 0, "delta": {"content": content}, "finish_reason": "stop"}]
            })),
            line(json!({
                "choices": [],
                "usage": {"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12}
            })),
        )
    }

    async fn run_bare(
        server: &mockito::Server,
        args: &crate::Args,
        prompt: &str,
        schema: Option<&Value>,
    ) -> Result<String> {
        let client = OxenClient::new(server.url(), "test-key", "chat-model");
        let usage = Arc::new(HistoryStore::open_in_memory().unwrap());
        execute(
            client,
            "chat-model".into(),
            false,
            args,
            usage,
            prompt,
            schema,
        )
        .await
    }

    fn naming() -> Value {
        json!({
            "type": "object",
            "required": ["name", "status"],
            "additionalProperties": false,
            "properties": {
                "name": {"type": "string", "minLength": 1, "maxLength": 20},
                "status": {"type": "string", "enum": ["working", "blocked", "done"]},
                "files": {"type": "array", "items": {"type": "string"}}
            }
        })
    }

    #[test]
    fn a_matching_reply_comes_back_as_compact_json() {
        let reply = "{\n  \"name\": \"Fix login\",\n  \"status\": \"done\"\n}";
        assert_eq!(
            fit(reply, &naming()).unwrap(),
            r#"{"name":"Fix login","status":"done"}"#
        );
    }

    #[test]
    fn json_is_found_inside_a_fence_or_a_sentence() {
        let fenced = "```json\n{\"name\":\"A\",\"status\":\"done\"}\n```";
        assert!(fit(fenced, &naming()).is_ok());
        let chatty = "Sure! Here it is: {\"name\":\"A\",\"status\":\"done\"} Hope that helps.";
        assert!(fit(chatty, &naming()).is_ok());
        assert_eq!(extract_json("[1, 2]"), Some(json!([1, 2])));
        assert_eq!(
            fit("no json here", &naming()).unwrap_err(),
            "it was not JSON"
        );
    }

    #[test]
    fn a_miss_says_what_to_fix() {
        let schema = naming();
        let miss = |reply: &str| fit(reply, &schema).unwrap_err();
        assert_eq!(miss(r#"{"name":"A"}"#), "$ is missing \"status\"");
        assert_eq!(miss(r#"["A"]"#), "$ must be an object");
        assert_eq!(
            miss(r#"{"name":7,"status":"done"}"#),
            "$.name must be a string"
        );
        assert!(miss(r#"{"name":"A","status":"later"}"#).starts_with("$.status must be one of"));
        assert_eq!(
            miss(r#"{"name":"A","status":"done","extra":1}"#),
            "$ must not have \"extra\""
        );
        assert_eq!(
            miss(r#"{"name":"A","status":"done","files":["a",2]}"#),
            "$.files[1] must be a string"
        );
        assert!(
            miss(r#"{"name":"A name that runs on far too long","status":"done"}"#)
                .starts_with("$.name must be at most 20 characters")
        );
        assert_eq!(
            miss(r#"{"name":"","status":"done"}"#),
            "$.name must be at least 1 characters"
        );
    }

    #[test]
    fn lengths_count_characters_and_integers_are_not_fractions() {
        let name = json!({"type": "string", "maxLength": 3});
        assert!(check(&name, &json!("née"), "$").is_ok());
        let count = json!({"type": ["integer", "null"]});
        assert!(check(&count, &json!(3), "$").is_ok());
        assert!(check(&count, &json!(null), "$").is_ok());
        assert!(check(&count, &json!(3.5), "$").is_err());
    }

    #[test]
    fn an_array_of_objects_is_not_sliced_down_to_its_first_object() {
        assert_eq!(
            extract_json("Here you go: [{\"a\": 1}]"),
            Some(json!([{"a": 1}]))
        );
        assert_eq!(
            extract_json("```json\n[{\"a\": 1}, {\"a\": 2}]\n```"),
            Some(json!([{"a": 1}, {"a": 2}]))
        );
    }

    #[test]
    fn the_schema_reaches_the_model_and_must_itself_be_an_object() {
        let system = system_prompt(Some("  Name things.  "), Some(&json!({"type": "object"})));
        assert!(system.starts_with("Name things.\n\nReply with a single JSON value"));
        assert!(system.ends_with(r#"{"type":"object"}"#));
        assert_eq!(system_prompt(None, None), DEFAULT_SYSTEM);
        assert!(parse_schema("[]").is_err());
        assert!(parse_schema("{oops").is_err());
    }

    #[tokio::test]
    async fn a_bare_prompt_returns_the_plain_reply() {
        let mut server = mockito::Server::new_async().await;
        let call = server
            .mock("POST", "/chat/completions")
            .with_header("content-type", "text/event-stream")
            .with_body(sse("  hello there  "))
            .expect(1)
            .create_async()
            .await;
        let args = bare_args("say hi");
        let reply = run_bare(&server, &args, "say hi", None).await.unwrap();
        call.assert_async().await;
        assert_eq!(reply, "hello there");
    }

    #[tokio::test]
    async fn a_matching_schema_reply_is_printed_as_compact_json() {
        let mut server = mockito::Server::new_async().await;
        let schema = json!({
            "type": "object",
            "required": ["name"],
            "additionalProperties": false,
            "properties": {"name": {"type": "string"}}
        });
        let call = server
            .mock("POST", "/chat/completions")
            .with_header("content-type", "text/event-stream")
            .with_body(sse("{\n  \"name\": \"Fix\"\n}"))
            .expect(1)
            .create_async()
            .await;
        let args = bare_args("name it");
        let reply = run_bare(&server, &args, "name it", Some(&schema))
            .await
            .unwrap();
        call.assert_async().await;
        assert_eq!(reply, r#"{"name":"Fix"}"#);
    }

    #[tokio::test]
    async fn a_schema_miss_gets_one_retry_that_says_what_was_wrong() {
        let mut server = mockito::Server::new_async().await;
        let schema = json!({
            "type": "object",
            "required": ["name"],
            "properties": {"name": {"type": "string"}}
        });
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let bodies = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = bodies.clone();
        let call = server
            .mock("POST", "/chat/completions")
            .with_header("content-type", "text/event-stream")
            .with_body_from_request(move |request| {
                recorded
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(request.body().unwrap()).to_string());
                match seen.fetch_add(1, Ordering::SeqCst) {
                    0 => sse("not json").into_bytes(),
                    _ => sse("{\"name\":\"Fix\"}").into_bytes(),
                }
            })
            .expect(2)
            .create_async()
            .await;
        let args = bare_args("name it");
        let reply = run_bare(&server, &args, "name it", Some(&schema))
            .await
            .unwrap();
        call.assert_async().await;
        assert_eq!(reply, r#"{"name":"Fix"}"#);
        let bodies = bodies.lock().unwrap();
        assert!(bodies[1].contains("It was rejected"), "{}", bodies[1]);
        assert!(bodies[1].contains("it was not JSON"), "{}", bodies[1]);
    }

    #[tokio::test]
    async fn a_second_schema_miss_fails_the_run() {
        let mut server = mockito::Server::new_async().await;
        let schema = json!({"type": "object", "required": ["name"]});
        let call = server
            .mock("POST", "/chat/completions")
            .with_header("content-type", "text/event-stream")
            .with_body(sse("not json"))
            .expect(2)
            .create_async()
            .await;
        let args = bare_args("name it");
        let err = run_bare(&server, &args, "name it", Some(&schema))
            .await
            .unwrap_err();
        call.assert_async().await;
        assert!(
            err.to_string().contains("did not match the schema"),
            "{err:#}"
        );
    }
}
