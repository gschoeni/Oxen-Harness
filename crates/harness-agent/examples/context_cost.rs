//! Offline request-size and CPU probe. Run with
//! `cargo run -p harness-agent --example context_cost` in the profile of interest.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::hint::black_box;
use std::time::{Duration, Instant};

use harness_agent::{budget, cache, default_system_prompt};
use harness_llm::types::{ChatMessage, FunctionCall, ToolCall};
use harness_tools::{CallContext, ToolRegistry, Workspace};
use serde_json::json;

fn median<T>(mut run: impl FnMut() -> serde_json::Result<T>) -> serde_json::Result<Duration> {
    let mut times = [Duration::ZERO; 51];
    for sample in &mut times {
        let start = Instant::now();
        black_box(run()?);
        *sample = start.elapsed();
    }
    times.sort_unstable();
    Ok(times[times.len() / 2])
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let text: String = (1..=1000)
        .map(|n| format!("setting.{n} = v{n}\n"))
        .collect();
    std::fs::write(dir.path().join("settings.txt"), text)?;
    let tools = ToolRegistry::default_for_workspace(Workspace::new(dir.path())?);
    let defs = tools.definitions();
    let chars = budget::tool_definition_chars(&defs);
    println!("Default tool schemas: {chars} bytes");
    let separate =
        [10, 411, 990].map(|offset| json!({"path":"settings.txt", "offset":offset, "limit":5}));
    for (name, requests) in [
        ("whole file", vec![json!({"path":"settings.txt"})]),
        ("three windows", separate.to_vec()),
        (
            "one range list",
            vec![json!({"path":"settings.txt","ranges":["10-14","411-415","990-994"]})],
        ),
    ] {
        let mut bytes = 0;
        let mut calls = Vec::new();
        let mut results = Vec::new();
        for (index, args) in requests.into_iter().enumerate() {
            let id = format!("r{index}");
            calls.push(ToolCall {
                id: id.clone(),
                kind: "function".into(),
                function: FunctionCall {
                    name: "read_file".into(),
                    arguments: args.to_string(),
                },
            });
            let result = tools
                .invoke("read_file", args, &CallContext::default())
                .await?;
            bytes += result.len();
            results.push(ChatMessage::tool_result(id, result));
        }
        let mut messages = vec![
            ChatMessage::system(default_system_prompt(true)),
            ChatMessage::user("Compare settings 12, 413, and 992 with their neighbors."),
            ChatMessage::assistant_with_tools(String::new(), calls),
        ];
        messages.extend(results);
        let tokens = budget::estimate_prompt_tokens_with_tool_chars(&messages, chars);
        println!("{name}: {bytes} result bytes, ~{tokens} total prompt tokens");
    }

    let messages: Vec<_> = (0..100)
        .map(|i| ChatMessage::tool_result(format!("c{i}"), "let answer = value;\n".repeat(500)))
        .collect();
    // The original diagnostics serialized the whole transcript again to
    // fingerprint each message. Keep this baseline out of the turn loop.
    let json: Vec<_> = messages
        .iter()
        .map(serde_json::to_string)
        .collect::<Result<_, _>>()?;
    let baseline = median(|| {
        messages
            .iter()
            .map(|message| {
                let mut hasher = DefaultHasher::new();
                serde_json::to_string(message)?.hash(&mut hasher);
                Ok::<_, serde_json::Error>(hasher.finish())
            })
            .collect::<Result<Vec<_>, _>>()
    })?;
    let direct = median(|| Ok(cache::fingerprints(&messages)))?;
    println!("Fingerprinting {} JSON bytes (median of 51): serialize + hash {baseline:?}, direct {direct:?}",
        json.iter().map(String::len).sum::<usize>());
    Ok(())
}
