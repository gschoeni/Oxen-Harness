//! Retrieval of compressed-away tool output (the "R" in compress-cache-
//! retrieve).
//!
//! When context compression is on, bulky tool results are shrunk before each
//! model call and the removed content is stashed in a
//! [`harness_compress::CcrStore`] behind an inline `<<ccr:HASH>>` marker. This
//! tool is the model's way back: given the hash, it returns the full original.
//!
//! It is also how anything *parked* is read: a tool result over the agent's
//! cap, a fleet lane's whole reply, a patch. The parked thing is a variable
//! the model never has to load whole — `lines` reads a slice, `grep` finds
//! the lines that matter, and `chunks` splits it into parked pieces an agent
//! each can take (the recursive-language-model move: the context stays out
//! of the context).

use std::sync::Arc;

use async_trait::async_trait;
use harness_compress::CcrStore;

use crate::{CallContext, ToolError, TypedTool};

pub const RETRIEVE_ORIGINAL_TOOL: &str = "retrieve_original";

/// What `retrieve_original` accepts.
#[derive(Default, serde::Deserialize, schemars::JsonSchema)]
pub struct RetrieveArgs {
    /// Hash or <<ccr:HASH ...>> marker.
    pub hash: String,
    /// Line range, e.g. "40-80", "120-", "-30".
    #[serde(default)]
    pub lines: Option<String>,
    /// Case-insensitive text search with context.
    #[serde(default)]
    pub grep: Option<String>,
    /// Split into 2-64 parked pieces for agent inputs.
    #[serde(default)]
    pub chunks: Option<usize>,
    /// JSON Pointer, e.g. /items/0/title.
    pub pointer: Option<String>,
    /// Resume within the result (1-based character).
    pub start_char: Option<usize>,
}

/// Character limit per page, applied after any selection.
pub const MAX_RETRIEVE_CHARS: usize = 60_000;

/// Most pieces `chunks` will cut.
pub const MAX_CHUNKS: usize = 64;

/// Serves originals back out of the compression store.
pub struct RetrieveOriginalTool {
    store: Arc<CcrStore>,
}

impl RetrieveOriginalTool {
    pub fn new(store: Arc<CcrStore>) -> Self {
        Self { store }
    }
}

#[async_trait]
impl TypedTool for RetrieveOriginalTool {
    const NAME: &'static str = RETRIEVE_ORIGINAL_TOOL;
    type Args = RetrieveArgs;

    fn description(&self) -> &str {
        "Read parked output. Select only what you need with lines, grep or a JSON pointer, \
         or use chunks for agent inputs. Omit selectors for the full text."
    }

    async fn run(&self, args: RetrieveArgs, call: &CallContext) -> Result<String, ToolError> {
        // Accept the bare hash or a pasted marker (`<<ccr:HASH note>>`).
        let hash = args
            .hash
            .trim()
            .trim_start_matches("<<ccr:")
            .trim_end_matches(">>")
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_string();
        if hash.is_empty() {
            return Err(ToolError::InvalidArguments(
                "provide the hex hash from a <<ccr:HASH>> marker".into(),
            ));
        }
        let Some(original) = self.store.get(&hash) else {
            return Ok(format!(
                "No stored content for hash {hash} — it may have been evicted or the hash is \
                 mistyped. Work with the compressed view, or ask the user to re-run the \
                 original tool call if the full output is essential."
            ));
        };
        let selection = if let Some(pointer) = args.pointer.as_deref() {
            if args.grep.is_some() || args.lines.is_some() || args.chunks.is_some() {
                return Err(ToolError::InvalidArguments(
                    "use pointer on its own with the hash".into(),
                ));
            }
            let value: serde_json::Value = serde_json::from_str(&original).map_err(|e| {
                ToolError::InvalidArguments(format!(
                    "parked output is not a JSON document ({e}); use lines or grep"
                ))
            })?;
            let Some(selected) = value.pointer(pointer) else {
                return Err(ToolError::InvalidArguments(
                    "JSON pointer did not match. Use /key/0/field with zero-based array indices"
                        .into(),
                ));
            };
            selected.to_string()
        } else if let Some(needle) = args
            .grep
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
        {
            let hits = harness_core::text::grep_lines(&original, needle, 2, 80);
            if hits.is_empty() {
                format!("no line contains {needle:?}")
            } else {
                hits
            }
        } else if let Some(spec) = args.lines.as_deref() {
            let (from, to) = harness_core::text::parse_line_range(spec).ok_or_else(|| {
                ToolError::InvalidArguments(format!(
                    "lines must look like \"40-80\", \"120-\" or \"-30\" (got {spec:?})"
                ))
            })?;
            harness_core::text::slice_lines(&original, from, to)
        } else if let Some(count) = args.chunks {
            self.chunk(&original, count)
        } else {
            original
        };
        page(selection, args.start_char.unwrap_or(1), call.page_bytes)
    }
}

/// A line range or grep can still be megabytes (a one-line JSON document).
/// Page the selected text so even a single long line is recoverable.
fn page(text: String, start: usize, page_bytes: Option<usize>) -> Result<String, ToolError> {
    let rest = if start == 1 {
        text.as_str()
    } else {
        let offset = start
            .checked_sub(1)
            .and_then(|skip| text.char_indices().nth(skip))
            .map(|(i, _)| i)
            .ok_or_else(|| {
                ToolError::InvalidArguments(
                    "start_char must be within the selected text (1-based)".into(),
                )
            })?;
        &text[offset..]
    };
    // Preserve the character limit for standalone requests. Agent pages
    // can stop sooner to fit the available UTF-8 bytes in the prompt.
    let limit = match page_bytes {
        Some(bytes) => bytes.clamp(100, MAX_RETRIEVE_CHARS),
        None => rest
            .char_indices()
            .nth(MAX_RETRIEVE_CHARS)
            .map_or(rest.len(), |(i, _)| i),
    };
    if rest.len() <= limit {
        return Ok(if start == 1 { text } else { rest.to_owned() });
    }
    let part = &rest[..rest.floor_char_boundary(limit - 80)];
    Ok(format!(
        "{part}\n… [repeat the same selection with start_char={}]",
        start + part.chars().count()
    ))
}

impl RetrieveOriginalTool {
    /// Cut `text` into `count` line-balanced pieces, park each, and list them.
    fn chunk(&self, text: &str, count: usize) -> String {
        let count = count.clamp(2, MAX_CHUNKS);
        let lines: Vec<&str> = text.lines().collect();
        if lines.is_empty() {
            return "(nothing to split)".into();
        }
        let count = count.min(lines.len());
        let per = lines.len().div_ceil(count);
        let mut out = format!("{count} pieces of {} lines:\n", lines.len());
        for (index, piece) in lines.chunks(per).enumerate() {
            let first = index * per + 1;
            let last = first + piece.len() - 1;
            let content = piece.join("\n");
            let hash = self.store.put(&content);
            out.push_str(&format!(
                "{}. {} lines {first}-{last} ({} chars)\n",
                index + 1,
                harness_compress::ccr::marker(&hash, Some("chunk")),
                content.chars().count()
            ));
        }
        out.trim_end().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reads_one_nested_value_without_sending_the_rest_of_the_json() {
        let store = Arc::new(CcrStore::default());
        let data = serde_json::json!({"issues":[{"a/b":"fixed", "body":"x".repeat(5000)}]});
        let hash = store.put(&data.to_string());
        let tool = RetrieveOriginalTool::new(store.clone());
        let out = tool
            .invoke(serde_json::json!({"hash":hash,"pointer":"/issues/0/a~1b"}))
            .await
            .unwrap();
        assert_eq!(out, r#""fixed""#);
        let missing = tool
            .invoke(serde_json::json!({"hash":hash,"pointer":"/issues/5"}))
            .await
            .unwrap_err();
        assert!(missing.to_string().contains("pointer"));
        let other = store.put("unparseable private log");
        let err = tool
            .invoke(serde_json::json!({"hash":other,"pointer":"/data"}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("JSON"));
        assert!(!err.to_string().contains("private"));
    }

    #[tokio::test]
    async fn wide_lines_and_grep_results_page_without_splitting_unicode_or_losing_text() {
        let store = Arc::new(CcrStore::default());
        let raw = format!("needle {} end", "🦀".repeat(300));
        let hash = store.put(&raw);
        let tool = RetrieveOriginalTool::new(store);
        let call = CallContext {
            page_bytes: Some(190),
            ..Default::default()
        };
        for mut args in [
            serde_json::json!({"hash":hash}),
            serde_json::json!({"hash":hash, "lines":"1-"}),
            serde_json::json!({"hash":hash, "grep":"needle"}),
        ] {
            let full = tool.invoke(args.clone()).await.unwrap();
            let mut joined = String::new();
            for _ in 0..15 {
                let page = tool.invoke_from(args.clone(), &call).await.unwrap();
                assert!(page.len() <= 190, "page was {} bytes", page.len());
                let Some((text, note)) = page.rsplit_once("\n… [") else {
                    joined.push_str(&page);
                    break;
                };
                joined.push_str(text);
                let next = joined.chars().count() + 1;
                assert!(note.contains(&format!("start_char={next}")), "{note}");
                args["start_char"] = serde_json::json!(next);
            }
            assert_eq!(joined, full);
        }
    }

    #[tokio::test]
    async fn retrieves_stored_original_by_hash_or_pasted_marker() {
        let store = Arc::new(CcrStore::default());
        let hash = store.put("the full original output");
        let tool = RetrieveOriginalTool::new(store);

        let out = tool
            .run(
                RetrieveArgs {
                    hash: hash.clone(),
                    ..Default::default()
                },
                &CallContext::default(),
            )
            .await
            .unwrap();
        assert_eq!(out, "the full original output");

        // A pasted marker (with note) resolves too.
        let out = tool
            .run(
                RetrieveArgs {
                    hash: format!("<<ccr:{hash} 42_rows_offloaded>>"),
                    ..Default::default()
                },
                &CallContext::default(),
            )
            .await
            .unwrap();
        assert_eq!(out, "the full original output");
    }

    #[tokio::test]
    async fn slices_greps_and_chunks_read_a_parked_thing_without_loading_it() {
        let store = Arc::new(CcrStore::default());
        let text = (1..=10)
            .map(|n| format!("line {n}{}", if n == 7 { " needle" } else { "" }))
            .collect::<Vec<_>>()
            .join("\n");
        let hash = store.put(&text);
        let tool = RetrieveOriginalTool::new(store.clone());
        let ask = |lines: Option<&str>, grep: Option<&str>, chunks: Option<usize>| RetrieveArgs {
            hash: hash.clone(),
            lines: lines.map(str::to_owned),
            grep: grep.map(str::to_owned),
            chunks,
            ..Default::default()
        };

        assert_eq!(
            tool.run(ask(Some("3-4"), None, None), &CallContext::default())
                .await
                .unwrap(),
            "3: line 3\n4: line 4"
        );
        assert_eq!(
            tool.run(ask(None, Some("NEEDLE"), None), &CallContext::default())
                .await
                .unwrap(),
            "5: line 5\n6: line 6\n7: line 7 needle\n8: line 8\n9: line 9"
        );
        assert!(tool
            .run(ask(Some("x"), None, None), &CallContext::default())
            .await
            .is_err());

        // Chunks come back parked, each readable on its own, none of the
        // content in the reply.
        let listing = tool
            .run(ask(None, None, Some(3)), &CallContext::default())
            .await
            .unwrap();
        assert!(listing.starts_with("3 pieces of 10 lines:"), "{listing}");
        assert!(!listing.contains("line 1\n"), "{listing}");
        let markers: Vec<&str> = listing
            .split("<<ccr:")
            .skip(1)
            .filter_map(|rest| rest.split_whitespace().next())
            .collect();
        assert_eq!(markers.len(), 3);
        assert_eq!(
            store.get(markers[0]).as_deref(),
            Some("line 1\nline 2\nline 3\nline 4")
        );
        assert!(listing.contains("lines 1-4"), "{listing}");
        assert!(listing.contains("lines 9-10"), "{listing}");
        assert_eq!(store.get(markers[2]).as_deref(), Some("line 9\nline 10"));
    }

    #[tokio::test]
    async fn unknown_hash_returns_guidance_not_an_error() {
        let tool = RetrieveOriginalTool::new(Arc::new(CcrStore::default()));
        let out = tool
            .run(
                RetrieveArgs {
                    hash: "ffffffffffff".into(),
                    ..Default::default()
                },
                &CallContext::default(),
            )
            .await
            .unwrap();
        assert!(out.contains("No stored content"));
    }

    #[tokio::test]
    async fn empty_hash_is_invalid_arguments() {
        let tool = RetrieveOriginalTool::new(Arc::new(CcrStore::default()));
        let err = tool
            .run(
                RetrieveArgs {
                    hash: "  ".into(),
                    ..Default::default()
                },
                &CallContext::default(),
            )
            .await;
        assert!(matches!(err, Err(ToolError::InvalidArguments(_))));
    }
}
