use crate::core::ParseResult;
use ast_grep_core::{Doc, Node};
use std::path::Path;

pub trait LanguageAdapter {
  fn language_name(&self) -> &'static str;

  /// Parses the file content, using an initial root Node parsed by ast_grep
  fn parse<'a, D: Doc>(&self, path: &Path, source: &[u8], root: Node<'a, D>) -> ParseResult;
}

pub fn count_parse_errors<D: Doc>(root: Node<D>) -> usize {
  let mut total = 0;
  let mut stack = vec![root];
  while let Some(n) = stack.pop() {
    if n.kind() == "ERROR" || n.is_missing() {
      total += 1;
    }
    for child in n.children() {
      stack.push(child);
    }
  }
  total
}

/// Visit `root` and every node below it in source order, entering a node's
/// children only when `visit` returns `true`. It keeps its own stack rather
/// than recursing: the call-site walks used one call frame per syntax level,
/// and a few thousand nested calls or chained `+` in one expression
/// overflowed a walker thread's 2 MiB stack and aborted the process (#161).
pub fn walk_preorder<'r, D: Doc>(root: &Node<'r, D>, mut visit: impl FnMut(&Node<'r, D>) -> bool) {
  let mut stack = vec![root.clone()];
  while let Some(node) = stack.pop() {
    if visit(&node) {
      let first = stack.len();
      stack.extend(node.children());
      stack[first..].reverse();
    }
  }
}

pub fn field_text<'a, D: Doc>(node: &Node<'a, D>, field_name: &str) -> Option<String> {
  node.field(field_name).map(|n| n.text().into_owned())
}

pub fn collapse_ws(text: &str) -> String {
  text.split_whitespace().collect::<Vec<_>>().join(" ")
}
