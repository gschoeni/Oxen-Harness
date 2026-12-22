//! Syntactic navigation, using the same grammars as structural reads.
use std::path::Path;

use tree_sitter::{Node, Parser};

use super::outline;

fn declaration(node: Node<'_>) -> bool {
    matches!(
        node.kind(),
        "function_item"
            | "function_definition"
            | "function_declaration"
            | "method_declaration"
            | "method_definition"
            | "generator_function_declaration"
            | "class_definition"
            | "class_declaration"
            | "struct_item"
            | "enum_item"
            | "const_item"
            | "trait_item"
            | "type_item"
            | "interface_declaration"
            | "type_alias_declaration"
            | "type_spec"
            | "variable_declarator"
            | "enum_declaration"
    )
}

/// A reference is an identifier occurrence outside a declaration's name.
/// This deliberately makes no claim about resolution across scopes.
pub(super) fn visit(
    path: &Path,
    source: &str,
    definitions: bool,
    mut emit: impl FnMut(&str, usize, usize) -> bool,
) -> Result<(), String> {
    let language = outline::language_for(path).ok_or("unsupported file type")?;
    let mut parser = Parser::new();
    parser.set_language(&language).map_err(|e| e.to_string())?;
    let tree = parser.parse(source, None).ok_or("could not parse source")?;
    let mut cursor = tree.walk();
    loop {
        let node = cursor.node();
        if matches!(
            node.kind(),
            "identifier" | "type_identifier" | "field_identifier" | "property_identifier"
        ) {
            let decl = node
                .parent()
                .filter(|p| declaration(*p) && p.child_by_field_name("name") == Some(node));
            if decl.is_some() == definitions {
                let name = &source[node.byte_range()];
                let span = decl.unwrap_or(node);
                if !emit(
                    name,
                    span.start_position().row + 1,
                    span.end_position().row + 1,
                ) {
                    return Ok(());
                }
            }
        }
        if !cursor.goto_first_child() {
            while !cursor.goto_next_sibling() {
                if !cursor.goto_parent() {
                    return Ok(());
                }
            }
        }
    }
}

pub(super) fn locate(path: &Path, source: &str, symbol: &str) -> Result<(usize, usize), String> {
    let mut hits = Vec::new();
    visit(path, source, true, |name, start, end| {
        if name == symbol {
            hits.push((start, end));
        }
        hits.len() < 2
    })?;
    match hits.as_slice() {
        [span] => Ok(*span),
        [] => Err(format!("no definition for {symbol}, try search_files")),
        _ => Err(format!("multiple definitions for {symbol}, choose lines with search_files definitions and read_file ranges")),
    }
}
