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

/// The named children of `node`, with the contents of each preprocessor
/// conditional (`#if`, `#ifdef`, `#elif`, `#else`) in its place (#182).
///
/// C-family grammars nest everything between `#if` and `#endif` under the
/// directive, so a walk over direct children loses an include-guarded header
/// whole, every `#ifdef _WIN32` branch and a C# member under `#if DEBUG`.
/// Every branch is read, since which one is built is not known, except one
/// switched off with `#if 0` (`#if false` in C#), the idiom for code that is
/// not built at all. The directive's own condition or macro name is not
/// returned. An `#elif` chain nests each branch inside the one before, so
/// they are unwrapped on a stack of their own rather than by recursion
/// (#161).
pub fn children_through_conditionals<'r, D: Doc>(node: &Node<'r, D>) -> Vec<Node<'r, D>> {
  let mut out = Vec::new();
  let mut stack: Vec<Node<'r, D>> = node.children().collect();
  stack.reverse();
  while let Some(n) = stack.pop() {
    let kind = n.kind();
    let is_if = matches!(kind.as_ref(), "preproc_if" | "preproc_elif");
    if !is_if
      && !matches!(
        kind.as_ref(),
        "preproc_ifdef" | "preproc_elifdef" | "preproc_else"
      )
    {
      if n.is_named() {
        out.push(n);
      }
      continue;
    }
    let condition = n.field("condition");
    let first = stack.len();
    if is_if
      && condition
        .as_ref()
        .is_some_and(|c| matches!(c.text().trim(), "0" | "false"))
    {
      stack.extend(n.field("alternative"));
    } else {
      let own: Vec<_> = condition
        .into_iter()
        .chain(n.field("name"))
        .map(|c| c.range())
        .collect();
      stack.extend(n.children().filter(|c| !own.contains(&c.range())));
    }
    stack[first..].reverse();
  }
  out
}

pub fn field_text<'a, D: Doc>(node: &Node<'a, D>, field_name: &str) -> Option<String> {
  node.field(field_name).map(|n| n.text().into_owned())
}

pub fn collapse_ws(text: &str) -> String {
  text.split_whitespace().collect::<Vec<_>>().join(" ")
}
