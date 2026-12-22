//! Exercise the actual consent-bound review contract on synthetic notes only.
use harness_agent::{Agent, AgentConfig, ReviewNote};
use harness_llm::OxenClient;
use harness_store::HistoryStore;
use std::sync::Arc;

#[tokio::test]
#[ignore = "Spends Oxen Hub credits. Run with cargo test -p harness-agent --test live_memory_review -- --ignored --nocapture"]
async fn a_real_model_can_propose_a_merge_without_changing_the_library() {
    let model = "claude-sonnet-4-6";
    let client = OxenClient::connect("https://hub.oxen.ai/api/ai", model).unwrap();
    let store = Arc::new(HistoryStore::open_in_memory().unwrap());
    let agent = Agent::detached(
        client,
        AgentConfig {
            model: model.into(),
            ..Default::default()
        },
        store.clone(),
        "",
    )
    .unwrap();
    let notes = [
        ("Tests", "Before shipping, run cargo nextest run."),
        (
            "Testing",
            "Run cargo nextest run before shipping. Use test fixtures.",
        ),
        ("Style", "Use four spaces in Python."),
    ]
    .map(|(title, body)| ReviewNote {
        title: title.into(),
        body: body.into(),
    });
    let advice = agent
        .advise_memories(&agent.memory_destination(), &notes)
        .await
        .unwrap();
    println!("{} suggestions", advice.len());
    for suggestion in &advice {
        println!(
            "{} {} related {:?} draft {}",
            suggestion.note,
            suggestion.kind,
            suggestion.related,
            suggestion.replacement.is_some()
        );
    }
    assert!(advice.iter().any(|s| s.kind == "duplicate"
        && matches!((s.note, s.related), (1, Some(2)) | (2, Some(1)))
        && s.replacement.is_some()));
    assert!(store.list_sessions().unwrap().is_empty());
}
