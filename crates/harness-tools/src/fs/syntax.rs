//! Structural feedback for edits and writes.
//!
//! The most common way a patch goes wrong is structural: a replacement that
//! drops a closing brace, an `old_string` that straddled a block boundary, a
//! batch whose hunks were individually right and jointly wrong. Nothing
//! catches it until a build runs — which is minutes later, or never, because
//! the model moved on believing the edit succeeded.
//!
//! The grammars loaded for outline reads answer this for free: parse the
//! before and after, and if the edit *introduced* an error node, say so on the
//! tool result while the model is still holding the context to fix it.
//!
//! Deliberately a comparison, not an assertion. A file that was already broken
//! (mid-refactor, a generated stub, a template with placeholders) must not be
//! blamed on the edit that touched it — that would train the model to
//! second-guess correct work.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use tree_sitter::{Node, Parser, Tree};

/// Where an edit broke the syntax.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxBreak {
    /// 1-based line of the first error node.
    pub line: usize,
    /// The offending line, trimmed, for the message.
    pub text: String,
}

fn parse(path: &Path, source: &str) -> Option<Tree> {
    if source.len() as u64 > super::outline::MAX_OUTLINE_BYTES {
        return None;
    }
    let language = super::outline::language_for(path)?;
    let mut parser = Parser::new();
    parser.set_language(&language).ok()?;
    parser.parse(source, None)
}

fn first_error(tree: &Tree, source: &str) -> Option<SyntaxBreak> {
    let node = find_error(tree.root_node())?;
    let line = node.start_position().row + 1;
    Some(SyntaxBreak {
        line,
        text: source
            .lines()
            .nth(line - 1)
            .unwrap_or_default()
            .trim()
            .chars()
            .take(120)
            .collect(),
    })
}

/// The first `ERROR`/missing node in document order.
fn find_error<'t>(node: Node<'t>) -> Option<Node<'t>> {
    if node.is_error() || node.is_missing() {
        return Some(node);
    }
    if !node.has_error() {
        return None;
    }
    // Collected before recursing: the cursor borrows the node it walks, so it
    // cannot outlive this frame while the returned node must.
    let children: Vec<Node<'t>> = {
        let mut cursor = node.walk();
        node.children(&mut cursor).collect()
    };
    children.into_iter().find_map(find_error)
}

// A directly called iterator can remain suspended when its consumer fails.
// Match real yield sites, stopping at scope boundaries. A named iterator may
// be borrowed or already managed by an enclosing context manager.
fn forwarding_loops<'a>(tree: &Tree, source: &'a str) -> BTreeMap<usize, &'a str> {
    // Multiple yields in a single loop should cost one comparison of its body.
    source
        .match_indices("yield")
        .filter_map(move |(start, word)| {
            let mut node = tree
                .root_node()
                .descendant_for_byte_range(start, start + word.len())?;
            if node.kind() != "yield" {
                return None;
            }
            while let Some(parent) = node.parent() {
                match parent.kind() {
                    "function_definition" | "lambda" | "class_definition" => return None,
                    "for_statement"
                        if parent.child(0)?.kind() == "async"
                            && parent.child_by_field_name("right")?.kind() == "call"
                            && parent.child_by_field_name("body")? == node =>
                    {
                        let line = parent.start_position().row + 1;
                        return Some((line, source.get(parent.byte_range())?));
                    }
                    _ => node = parent,
                }
            }
            None
        })
        .collect()
}

fn lifetime_note(path: &Path, tree: &Tree, before: Option<&str>, after: &str) -> Option<String> {
    if !path.extension()?.to_str()?.eq_ignore_ascii_case("py") || !after.contains("async") {
        return None;
    }
    let loops = forwarding_loops(tree, after);
    if loops.is_empty() {
        return None;
    }
    let mut existing = HashSet::new();
    if let Some(text) = before.filter(|text| text.contains("yield")) {
        let old = parse(path, text)?;
        existing.extend(forwarding_loops(&old, text).into_values());
    }
    let (line, _) = loops
        .into_iter()
        .find(|(_, body)| !existing.contains(body))?;
    Some(format!(
        "Check async iteration at line {line}: if the source is an async generator, \
         closing the outer object may leave nested generators suspended. Test a failure \
         after one item with input still pending on each configured backend, with warnings \
         as errors. Explicitly close each owned generator (e.g. contextlib.aclosing)."
    ))
}

/// Report newly introduced issues only. `before` of `None` means a new file.
pub fn regression_note(path: &Path, before: Option<&str>, after: &str) -> Option<String> {
    let tree = parse(path, after)?;
    if !tree.root_node().has_error() {
        return lifetime_note(path, &tree, before, after);
    }
    let broke = first_error(&tree, after)?;
    // Already broken before the edit: not this edit's doing, and saying so
    // would be noise at best and misleading at worst.
    if let Some(text) = before {
        if parse(path, text)?.root_node().has_error() {
            return None;
        }
    }
    Some(format!(
        "warning: this left a syntax error at line {} (`{}`) — the file no longer parses. \
         Read that area and fix it before moving on.",
        broke.line, broke.text
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_generator_wrapping_an_async_call_prompts_a_lifetime_check() {
        let path = Path::new("events.py");
        let before = "async def original():\n    async for x in source():\n        yield x\n";
        let after = format!(
            "{before}\nasync def decode():\n    async for block in source():\n        for event in parse(block):\n            yield event\n"
        );
        let note = regression_note(path, Some(before), &after).unwrap();
        assert!(note.contains("line 6"), "{note}");
        assert!(note.contains("aclosing"), "{note}");
        assert!(note.contains("warnings"), "{note}");
        assert!(regression_note(path, Some(&after), &format!("# moved\n{after}")).is_none());
        assert!(regression_note(path, None, before).is_some());
    }

    #[test]
    fn async_iteration_advice_skips_borrowed_iterators_and_unrelated_yields() {
        for source in [
            "async def forward(stream):\n    async for x in stream:\n        yield x\n",
            "async def forward():\n    async with aclosing(events()) as it:\n        async for x in it:\n            yield x\n",
            "async def collect():\n    async for x in events():\n        print('yield')\n",
            "async def visit():\n    async for x in events():\n        def other():\n            yield x\n",
            "def sync():\n    for x in events():\n        yield x\n",
        ] {
            assert_eq!(regression_note(Path::new("events.py"), None, source), None, "{source}");
        }
    }

    #[test]
    fn multiple_yields_share_one_check_and_syntax_errors_take_priority() {
        let path = Path::new("events.py");
        let src =
            "async def events():\n    async for x in source():\n        yield x\n        yield x\n";
        let tree = parse(path, src).unwrap();
        assert_eq!(forwarding_loops(&tree, src).len(), 1);
        let note = regression_note(path, None, &format!("{src}def broken(")).unwrap();
        assert!(note.contains("syntax error"), "{note}");
    }

    #[test]
    fn an_edit_that_breaks_the_syntax_is_reported_with_its_line() {
        let before = "fn main() {\n    println!(\"hi\");\n}\n";
        let after = "fn main() {\n    println!(\"hi\");\n";

        let note = regression_note(Path::new("main.rs"), Some(before), after).expect("a warning");

        assert!(note.contains("syntax error"), "{note}");
        assert!(note.contains("line"), "{note}");
    }

    #[test]
    fn a_clean_edit_says_nothing() {
        let before = "fn main() {\n    let x = 1;\n}\n";
        let after = "fn main() {\n    let x = 2;\n}\n";
        assert!(regression_note(Path::new("main.rs"), Some(before), after).is_none());
    }

    #[test]
    fn a_file_that_was_already_broken_is_not_blamed_on_this_edit() {
        // Mid-refactor state: the model is fixing it, not breaking it.
        let before = "fn main() {\n    let x = ;\n";
        let after = "fn main() {\n    let x = 1;\n";
        assert!(regression_note(Path::new("main.rs"), Some(before), after).is_none());
    }

    #[test]
    fn a_new_file_with_broken_syntax_is_still_reported() {
        let note = regression_note(Path::new("new.rs"), None, "fn main( {\n").expect("a warning");
        assert!(note.contains("syntax error"), "{note}");
    }

    #[test]
    fn an_unparsed_language_is_never_second_guessed() {
        assert!(regression_note(Path::new("notes.txt"), Some("a"), "b {{{").is_none());
        assert!(regression_note(Path::new("data.json"), None, "{{{").is_none());
    }

    #[test]
    fn python_and_typescript_are_covered_too() {
        let py = regression_note(
            Path::new("app.py"),
            Some("def f():\n    return 1\n"),
            "def f(:\n    return 1\n",
        );
        assert!(py.is_some(), "python break should be reported");

        let ts = regression_note(
            Path::new("app.ts"),
            Some("export function f() {\n  return 1;\n}\n"),
            "export function f() {\n  return 1;\n",
        );
        assert!(ts.is_some(), "typescript break should be reported");
    }
}
