use super::base::{
  children_through_conditionals, collapse_ws, count_parse_errors, field_text, walk_preorder,
  LanguageAdapter,
};
use crate::core::{CallKind, CallSite, Declaration, DeclarationKind, ParseResult, ReceiverScope};
use ast_grep_core::{Doc, Node};
use std::collections::HashMap;
use std::path::Path;

/// The source with each export or visibility macro between `class`,
/// `struct` or `union` and the type's name (`class MYLIB_API Env {`)
/// blanked to spaces of its own length, or `None` when it holds none.
/// tree-sitter reads such a declaration as a function, so the type, its
/// members and its bases were lost (#184). Blanked, it parses as written,
/// and every offset and line stays where it was, so the adapter still reads
/// the file's own bytes.
///
/// A macro is an upper-case word with the type's name after it and then
/// `:`, `final`, `<`, or a `{` opening a body that declares something (a
/// `;` at its top level), a place only a macro can hold. Neither `class FOO
/// final {` (no macro, `FOO` is the name) nor the field `struct STAT st{};`
/// counts, and neither does a `;` after the name, since in C `struct FOO
/// bar;` declares a variable. Comments and string literals are left alone.
pub(crate) fn blank_export_macros(source: &str) -> Option<String> {
  static TYPE_WITH_MACROS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(
      r"\b(?:class|struct|union)\s+((?:[A-Z][A-Z0-9_]*\s+)+)([A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)*)\s*(final\b|\{|<|:[^:])",
    )
    .unwrap()
  });
  if !TYPE_WITH_MACROS.is_match(source) {
    return None;
  }
  let code = code_mask(source.as_bytes());
  let mut out: Option<Vec<u8>> = None;
  for caps in TYPE_WITH_MACROS.captures_iter(source) {
    let (Some(whole), Some(macros), Some(name), Some(after)) =
      (caps.get(0), caps.get(1), caps.get(2), caps.get(3))
    else {
      continue;
    };
    if !code[whole.start()]
      || name.as_str() == "final"
      || (after.as_str() == "{" && !declares_members(source.as_bytes(), &code, after.start()))
    {
      continue;
    }
    let bytes = out.get_or_insert_with(|| source.as_bytes().to_vec());
    for b in &mut bytes[macros.range()] {
      if !b.is_ascii_whitespace() {
        *b = b' ';
      }
    }
  }
  // Only ASCII letters, digits and `_` were replaced, by spaces.
  out.map(|b| String::from_utf8(b).expect("ASCII replaced by ASCII"))
}

/// Whether the braces opening at `open` declare something, as a class body
/// does and a braced initializer (`st{}`, `v{1, f(2)}`) does not: a `;` at
/// their own top level, an access label (`public:`), or a member function
/// defined inline, a `{` that follows a parameter list. Empty braces cannot
/// be told from `st{}`, and do not count.
fn declares_members(src: &[u8], code: &[bool], open: usize) -> bool {
  let mut depth = 0usize;
  // A parameter list since the last top-level `;` or `,`, and how many of
  // its parentheses are open: a `,` inside them separates parameters.
  let mut params = false;
  let mut parens = 0usize;
  for (i, &b) in src.iter().enumerate().skip(open) {
    if !code[i] {
      continue;
    }
    match b {
      b'{' => {
        if depth == 1 && params {
          return true;
        }
        depth += 1;
      }
      b'}' => {
        if depth <= 1 {
          return false;
        }
        depth -= 1;
      }
      _ if depth != 1 => {}
      b';' => return true,
      b',' if parens == 0 => params = false,
      b'(' => {
        params = true;
        parens += 1;
      }
      b')' => parens = parens.saturating_sub(1),
      b':' if ends_with_access_label(&src[open..i]) => return true,
      _ => {}
    }
  }
  false
}

/// Whether `text` ends in `public`, `private` or `protected`, as a word.
fn ends_with_access_label(text: &[u8]) -> bool {
  let text = text.trim_ascii_end();
  ["public", "private", "protected"].iter().any(|label| {
    text.ends_with(label.as_bytes())
      && text[..text.len() - label.len()]
        .last()
        .is_none_or(|&c| !(c.is_ascii_alphanumeric() || c == b'_'))
  })
}

/// Whether the token `before` ends in starts with a digit: a number.
fn starts_with_digit(before: &[u8]) -> bool {
  let token = before
    .iter()
    .rev()
    .take_while(|&&c| c.is_ascii_alphanumeric() || c == b'_' || c == b'\'' || c == b'.')
    .count();
  before[before.len() - token..]
    .first()
    .is_some_and(u8::is_ascii_digit)
}

/// Where the `//` comment starting at `start` ends: at its newline, unless a
/// backslash before the newline splices the next line into the comment.
fn line_comment_end(src: &[u8], start: usize) -> usize {
  let mut from = start;
  loop {
    let Some(n) = src[from..].iter().position(|&b| b == b'\n') else {
      return src.len();
    };
    let newline = from + n;
    let before = if newline > 0 && src[newline - 1] == b'\r' {
      newline - 1
    } else {
      newline
    };
    if before == 0 || src[before - 1] != b'\\' {
      return newline;
    }
    from = newline + 1;
  }
}

/// Per byte of C++ source, whether it is code: not inside a comment, a
/// string or character literal, or a raw string.
fn code_mask(src: &[u8]) -> Vec<bool> {
  let mut code = vec![true; src.len()];
  let mut i = 0;
  while i < src.len() {
    let start = i;
    let end = match src[i] {
      b'/' if src.get(i + 1) == Some(&b'/') => line_comment_end(src, i),
      b'/' if src.get(i + 1) == Some(&b'*') => src[i + 2..]
        .windows(2)
        .position(|w| w == b"*/")
        .map_or(src.len(), |n| i + 2 + n + 2),
      b'"' if i > 0 && src[i - 1] == b'R' => {
        // A raw string, `R"delim( … )delim"`.
        let open = src[i + 1..].iter().position(|&b| b == b'(');
        match open {
          Some(n) => {
            let delim = &src[i + 1..i + 1 + n];
            let mut close = Vec::with_capacity(delim.len() + 2);
            close.push(b')');
            close.extend_from_slice(delim);
            close.push(b'"');
            let body = i + 2 + n;
            src[body..]
              .windows(close.len())
              .position(|w| w == close.as_slice())
              .map_or(src.len(), |m| body + m + close.len())
          }
          None => src.len(),
        }
      }
      // A digit separator (`1'000`, `0xFF'FF`) is no quote: the token it
      // sits in starts with a digit.
      b'\'' if starts_with_digit(&src[..i]) => {
        i += 1;
        continue;
      }
      quote @ (b'"' | b'\'') => {
        let mut j = i + 1;
        while j < src.len() && src[j] != quote && src[j] != b'\n' {
          j += if src[j] == b'\\' { 2 } else { 1 };
        }
        (j + 1).min(src.len())
      }
      _ => {
        i += 1;
        continue;
      }
    };
    for c in &mut code[start..end] {
      *c = false;
    }
    i = end.max(start + 1);
  }
  code
}

pub struct CppAdapter;

impl LanguageAdapter for CppAdapter {
  fn language_name(&self) -> &'static str {
    "cpp"
  }

  fn parse<'a, D: Doc>(&self, path: &Path, source: &[u8], root: Node<'a, D>) -> ParseResult {
    parse_c_family(self.language_name(), path, source, root)
  }
}

pub struct CAdapter;

impl LanguageAdapter for CAdapter {
  fn language_name(&self) -> &'static str {
    "c"
  }

  fn parse<'a, D: Doc>(&self, path: &Path, source: &[u8], root: Node<'a, D>) -> ParseResult {
    parse_c_family(self.language_name(), path, source, root)
  }
}

fn parse_c_family<'a, D: Doc>(
  language: &'static str,
  path: &Path,
  source: &[u8],
  root: Node<'a, D>,
) -> ParseResult {
  let mut decls = Vec::new();
  let mut protos = Prototypes {
    is_c: language == "c",
    conditionals: _conditionals(&root),
    guards: _guards(&root),
    macro_changes: _macro_changes(source),
    ..Prototypes::default()
  };
  _walk_namespace(&root, source, &mut protos, &mut decls);
  // What has internal linkage in a header is copied into every file that
  // includes it and is callable from each, so the walk's `private` on it
  // stands only in a translation unit (#172).
  if !_is_translation_unit(path) {
    _clear_internal(&mut decls);
  }
  ParseResult {
    path: path.to_path_buf(),
    language,
    source: source.to_vec(),
    line_count: source.iter().filter(|&&b| b == b'\n').count() + 1,
    declarations: decls,
    error_count: _count_parse_errors(root.clone()),
    imports: Vec::new(),
    object_properties: Vec::new(),
    local_classes: Vec::new(),
    inner_imports: Vec::new(),
  }
}

/// Counts the parse errors of a C/C++ tree, without the one that the usual
/// `extern "C"` guard of a header leaves; see [`_is_split_extern_c_guard`].
fn _count_parse_errors<D: Doc>(root: Node<D>) -> usize {
  let total = count_parse_errors(root.clone());
  if total == 0 {
    return 0;
  }
  let mut guards = 0;
  walk_preorder(&root, |node| {
    if _tests_cplusplus(node) {
      guards += node.children().filter(_is_split_extern_c_guard).count();
    }
    true
  });
  total.saturating_sub(guards)
}

/// Whether `node`, an item of an `#ifdef __cplusplus`, is an `extern "C"`
/// block whose braces stand in two such conditionals (#306):
///
/// ```c
/// #ifdef __cplusplus
/// extern "C" {
/// #endif
/// int f(void);
/// #ifdef __cplusplus
/// }
/// #endif
/// ```
///
/// Tree-sitter cannot nest that. The block holds the first `#endif` as a
/// stray directive, and ends in the second `#ifdef`, whose own `#endif` it
/// reports as missing because the first `#ifdef` took it.
fn _is_split_extern_c_guard<D: Doc>(node: &Node<D>) -> bool {
  if node.kind() != "linkage_specification" {
    return false;
  }
  let Some(body) = node.field("body") else {
    return false;
  };
  let items: Vec<_> = body
    .children()
    .filter(|c| c.is_named() && c.kind() != "comment")
    .collect();
  let Some((last, before)) = items.split_last() else {
    return false;
  };
  _tests_cplusplus(last)
    && last
      .children()
      .any(|c| c.is_missing() && c.kind() == "#endif")
    && before.iter().any(|c| {
      c.kind() == "preproc_call"
        && c
          .field("directive")
          .is_some_and(|d| d.text().trim() == "#endif")
    })
}

/// Whether `node` is an `#ifdef __cplusplus`, `#if defined(__cplusplus)` or
/// `#if __cplusplus`, the condition in parentheses or not.
fn _tests_cplusplus<D: Doc>(node: &Node<D>) -> bool {
  if node.kind() == "preproc_ifdef" {
    return _tested_macro(node) == Some(("__cplusplus".to_string(), true));
  }
  if node.kind() != "preproc_if" {
    return false;
  }
  let mut condition = node.field("condition");
  while let Some(c) = condition {
    match c.kind().as_ref() {
      "identifier" => return c.text() == "__cplusplus",
      "parenthesized_expression" | "preproc_defined" => {
        condition = c.children().find(|c| c.is_named() && c.kind() != "comment");
      }
      _ => return false,
    }
  }
  false
}

/// The `static` function prototypes a translation unit has declared so far,
/// and the namespaces the walk is in. A function's linkage is its first
/// declaration's: after `static int f(int);`, the definition
/// `int f(int x) { … }` is internal too (#172), in a reopened namespace or
/// as `int N::f(int x)` outside it, and an overload `int f(double)` is not.
#[derive(Default)]
struct Prototypes {
  /// The namespaces the walk is in, outermost first; an unnamed one is `?`.
  path: Vec<String>,
  /// Where each `static` prototype stands, by its key; see [`_function_key`].
  statics: HashMap<(Vec<String>, Vec<String>), Vec<usize>>,
  /// Where each `extern "C"` prototype stands, by its key; see [`_function_key`].
  extern_cs: HashMap<(Vec<String>, Vec<String>), Vec<usize>>,
  /// The file's conditionals that have an `#else` or `#elif`.
  conditionals: Vec<Conditional>,
  /// The branches built only with a macro defined, or only without it.
  guards: Vec<Guard>,
  /// Where a macro may change; see [`_macro_changes`].
  macro_changes: Vec<(usize, Option<String>)>,
  /// C has no function overloading, so an earlier `static int f();` gives
  /// `int f(int x) { ... }` internal linkage regardless of parameter list.
  is_c: bool,
  /// Whether the walk is currently inside an `extern "C"` linkage specification.
  extern_c: bool,
}

impl Prototypes {
  /// Whether a prototype in `map` for `key` applies to a definition at byte
  /// `at`: one in a branch that is never built together with it does not.
  fn has_applicable(
    &self,
    map: &HashMap<(Vec<String>, Vec<String>), Vec<usize>>,
    key: &(Vec<String>, Vec<String>),
    at: usize,
  ) -> bool {
    map.get(key).is_some_and(|protos| {
      protos.iter().any(|&proto| {
        !self.conditionals.iter().any(|c| c.separates(proto, at)) && !self.guards_exclude(proto, at)
      })
    })
  }

  /// Whether a `static` prototype of `key` applies to a definition at byte
  /// `at`: one in a branch that is never built together with it does not.
  fn is_internal(&self, key: &(Vec<String>, Vec<String>), at: usize) -> bool {
    self.has_applicable(&self.statics, key, at)
  }

  /// Whether an `extern "C"` prototype of `key` applies to a definition at
  /// byte `at`.
  fn is_extern_c(&self, key: &(Vec<String>, Vec<String>), at: usize) -> bool {
    self.has_applicable(&self.extern_cs, key, at)
  }

  /// Whether byte `a` needs a macro defined that byte `b` needs undefined,
  /// or the reverse (`#ifdef X` … `#endif` and a later `#ifndef X`). Both
  /// can hold in one build when the macro may change between the two tests
  /// (`#ifndef X`, `#define X`, `#endif`, `#ifdef X`).
  fn guards_exclude(&self, a: usize, b: usize) -> bool {
    let around = |at: usize| self.guards.iter().filter(move |g| g.bytes.contains(&at));
    let changes = |g: &Guard, h: &Guard| {
      let between = g.tested.min(h.tested)..g.tested.max(h.tested);
      self
        .macro_changes
        .iter()
        .any(|(at, name)| between.contains(at) && name.as_ref().is_none_or(|name| *name == g.name))
    };
    around(a)
      .any(|g| around(b).any(|h| g.name == h.name && g.defined != h.defined && !changes(g, h)))
  }
}

/// A branch that is built only when the macro `name` is `defined`, or only
/// when it is not.
struct Guard {
  /// Where the condition is tested, which for an `#else` is its `#if`.
  tested: usize,
  bytes: std::ops::Range<usize>,
  name: String,
  defined: bool,
}

/// The guards around a file's declarations: `#ifdef X`, `#ifndef X`,
/// `#if defined(X)`, `#if !defined(X)`, and what follows their `#else` or
/// `#elif`.
fn _guards<'a, D: Doc>(root: &Node<'a, D>) -> Vec<Guard> {
  let mut out: Vec<Guard> = Vec::new();
  _walk_conditionals(root, |node| {
    let Some((name, defined)) = _tested_macro(node) else {
      return;
    };
    let all = node.range();
    let mut own = all.clone();
    if let Some(alternative) = node.field("alternative") {
      own.end = alternative.range().start;
      out.push(Guard {
        tested: all.start,
        bytes: own.end..all.end,
        name: name.clone(),
        defined: !defined,
      });
    }
    out.push(Guard {
      tested: all.start,
      bytes: own,
      name,
      defined,
    });
  });
  out
}

/// Where a file may change what a macro is: each `#define` and `#undef`,
/// with the macro's name, and each `#include`, whose header may hold either
/// for any macro, with `None`.
fn _macro_changes(src: &[u8]) -> Vec<(usize, Option<String>)> {
  let mut out = Vec::new();
  let mut start = 0;
  for line in _blank_comments(src).split(|&b| b == b'\n') {
    let at = start;
    start += line.len() + 1;
    let line = String::from_utf8_lossy(line).replace(CONTINUATION, "");
    let Some(directive) = line.trim_start().strip_prefix('#') else {
      continue;
    };
    let directive = directive.trim_start();
    if directive.starts_with("include") || directive.starts_with("import") {
      out.push((at, None));
    } else if let Some(rest) = directive
      .strip_prefix("define")
      .or_else(|| directive.strip_prefix("undef"))
    {
      let name = rest
        .trim_start()
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .next()
        .unwrap_or("");
      out.push((at, Some(name.to_string())));
    }
  }
  out
}

/// Stands for each byte of a line continuation in [`_blank_comments`].
const CONTINUATION: char = '\u{1}';

/// `src` with its comments and literals as spaces and its line continuations
/// as [`CONTINUATION`], so that a directive stands on one line and every
/// offset stays. A continuation joins what is around it (`FL\` and `AG` on
/// the next line are `FLAG`), so a reader of the text removes it.
fn _blank_comments(src: &[u8]) -> Vec<u8> {
  let mut out: Vec<u8> = src
    .iter()
    .zip(code_mask(src))
    .map(|(&b, code)| if code { b } else { b' ' })
    .collect();
  for i in 0..out.len() {
    let len = match &out[i..] {
      [b'\\', b'\n', ..] => 2,
      [b'\\', b'\r', b'\n', ..] => 3,
      _ => continue,
    };
    out[i..i + len].fill(CONTINUATION as u8);
  }
  out
}
/// The one macro a conditional tests for being defined, and whether its
/// branch is built when it is; `None` for any other condition.
fn _tested_macro<'a, D: Doc>(node: &Node<'a, D>) -> Option<(String, bool)> {
  if let Some(name) = node.field("name") {
    let directive = node.children().next()?.text().to_string();
    let defined = match directive.trim_start_matches('#').trim() {
      "ifdef" | "elifdef" => true,
      "ifndef" | "elifndef" => false,
      _ => return None,
    };
    return Some((name.text().to_string(), defined));
  }
  let condition = _blank_comments(node.field("condition")?.text().as_bytes());
  let condition: String = String::from_utf8_lossy(&condition)
    .replace(CONTINUATION, "")
    .split_whitespace()
    .collect::<Vec<_>>()
    .join(" ");
  let (test, defined) = match condition.strip_prefix('!') {
    Some(rest) => (rest.trim_start(), false),
    None => (condition.as_str(), true),
  };
  let name = test.strip_prefix("defined")?;
  let name = name
    .trim_start()
    .strip_prefix('(')
    .and_then(|n| n.strip_suffix(')'))
    .or_else(|| name.strip_prefix(' '))?
    .trim();
  let is_name = !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_');
  is_name.then(|| (name.to_string(), defined))
}

/// The bytes a conditional spans, and where its `#else` or `#elif` starts.
struct Conditional {
  start: usize,
  alternative: usize,
  end: usize,
}

impl Conditional {
  /// Whether bytes `a` and `b` stand in branches that exclude each other.
  fn separates(&self, a: usize, b: usize) -> bool {
    let own = self.start..self.alternative;
    let other = self.alternative..self.end;
    (own.contains(&a) && other.contains(&b)) || (own.contains(&b) && other.contains(&a))
  }
}

/// The conditionals around a file's declarations that have an alternative.
/// An `#elif` nests in the branch before it and is a conditional of its own.
fn _conditionals<'a, D: Doc>(root: &Node<'a, D>) -> Vec<Conditional> {
  let mut out = Vec::new();
  _walk_conditionals(root, |node| {
    if let Some(alternative) = node.field("alternative") {
      out.push(Conditional {
        start: node.range().start,
        alternative: alternative.range().start,
        end: node.range().end,
      });
    }
  });
  out
}

/// Calls `visit` on each preprocessor directive around or among a file's
/// declarations; those inside a function or a type are left out.
fn _walk_conditionals<'a, D: Doc>(root: &Node<'a, D>, mut visit: impl FnMut(&Node<'a, D>)) {
  walk_preorder(root, |node| {
    let kind = node.kind();
    if kind.starts_with("preproc_") {
      visit(node);
      return true;
    }
    matches!(
      kind.as_ref(),
      "translation_unit" | "namespace_definition" | "linkage_specification" | "declaration_list"
    )
  });
}

/// The declarations among the items of a translation unit or a namespace
/// body, preprocessor conditionals looked through.
fn _walk_namespace<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  protos: &mut Prototypes,
  out: &mut Vec<Declaration>,
) {
  let children = children_through_conditionals(node);
  for child in &children {
    let item = _templated(child);
    if item.kind() == "declaration" {
      let is_static = _is_static(&item);
      if is_static || protos.extern_c {
        // `static int f(int), g(int);` declares both. C linkage cannot be
        // overloaded, so `extern "C"` prototypes match by name alone.
        let (target, name_only) = if is_static {
          (&mut protos.statics, protos.is_c)
        } else {
          (&mut protos.extern_cs, true)
        };
        for declarator in item.field_children("declarator") {
          if let Some(key) = _function_key(&declarator, &protos.path, name_only) {
            target.entry(key).or_default().push(item.range().start);
          }
        }
      }
    }
  }
  for child in children {
    let start = out.len();
    _namespace_item(&child, src, protos, out);
    let item = _templated(&child);
    if item.kind() == "function_definition" {
      if let Some(decl) = item.field("declarator") {
        let at = item.range().start;
        if _function_key(&decl, &protos.path, protos.is_c)
          .is_some_and(|key| protos.is_internal(&key, at))
        {
          for d in &mut out[start..] {
            d.visibility = "private".to_string();
          }
        } else if _function_key(&decl, &protos.path, true)
          .is_some_and(|key| protos.is_extern_c(&key, at))
        {
          _mark_extern_c(&mut out[start..]);
        }
      }
    }
  }
}

/// The modifier on a function with C linkage, which C code can call even
/// when it is declared in a namespace.
pub(crate) const EXTERN_C: &str = "extern \"C\"";

/// Marks the functions of an `extern "C"` block or prototype. A `static` one
/// is marked too: in a header, each C file that includes it can call it, and
/// in a translation unit its `private` still keeps other files' calls off.
fn _mark_extern_c(decls: &mut [Declaration]) {
  for d in decls {
    if !d.modifiers.iter().any(|m| m == EXTERN_C) {
      d.modifiers.push(EXTERN_C.to_string());
    }
  }
}

/// What a template declaration declares or defines, or `item` itself.
fn _templated<'a, D: Doc>(item: &Node<'a, D>) -> Node<'a, D> {
  if item.kind() != "template_declaration" {
    return item.clone();
  }
  item
    .children()
    .find(|c| matches!(c.kind().as_ref(), "declaration" | "function_definition"))
    .unwrap_or_else(|| item.clone())
}

/// What tells the function `declarator` declares or defines, in the
/// namespaces `path`, from every other: its full name, as segments
/// (`int N::f(int)` adds `N`), and its parameters' types. `None` for a
/// declarator of no function.
fn _function_key<'a, D: Doc>(
  declarator: &Node<'a, D>,
  path: &[String],
  is_c: bool,
) -> Option<(Vec<String>, Vec<String>)> {
  let (func, _) = _function_declarator(declarator)?;
  // `int (f)(int)` keeps a macro `f` from expanding and names `f`.
  let name: String = func
    .field("declarator")?
    .text()
    .chars()
    .filter(|c| !c.is_whitespace() && *c != '(' && *c != ')')
    .collect();
  let mut segments = path.to_vec();
  segments.extend(name.split("::").filter(|s| !s.is_empty()).map(String::from));
  if is_c {
    return Some((segments, Vec::new()));
  }
  let types = func
    .field("parameters")?
    .children()
    .filter_map(|p| match p.kind().as_ref() {
      "..." => Some("...".to_string()),
      "parameter_declaration"
      | "optional_parameter_declaration"
      | "variadic_parameter_declaration" => Some(_param_type(&p)),
      _ => None,
    })
    .collect::<Vec<_>>();
  // `f(void)` is `f()`.
  let types = if types == ["void"] { Vec::new() } else { types };
  Some((segments, types))
}

/// A parameter's type as written, without its name, its default value or
/// whitespace (`const char *s = nullptr` is `constchar*`): a prototype and
/// a definition of one function seldom name a parameter alike. A `const`
/// or `volatile` on the parameter itself is left out too, since it does
/// not change the function's type (`int` and `const int x` are one
/// function, `const char*` and `char*` are not), and an array parameter
/// is the pointer it decays to (`int a[]` is `int*`). Two spellings of one
/// type through a typedef stay apart: telling them apart needs the types.
fn _param_type<'a, D: Doc>(param: &Node<'a, D>) -> String {
  let start = param.range().start;
  let end = param
    .children()
    .find(|c| c.kind() == "=")
    .map_or(param.range().end, |eq| eq.range().start);
  let top = param.field("declarator");
  let mut left_out: Vec<std::ops::Range<usize>> = Vec::new();
  let mut suffix = "";
  let qualifiers = |n: &Node<'a, D>| {
    n.children()
      .filter(|c| c.kind() == "type_qualifier")
      .map(|c| c.range())
      .collect::<Vec<_>>()
  };
  // The declarator next to the name gives the parameter its own type, the
  // one a `const` is left out of: in `int * const * p`, `p` is a plain
  // pointer to a `const` one, and in `int * const & r` a reference, which
  // takes no `const`.
  let is_declarator = |n: &Node<'a, D>| n.kind().ends_with("declarator");
  let mut own = top.clone().filter(is_declarator);
  while let Some(inner) = own
    .as_ref()
    .and_then(|d| {
      d.field("declarator")
        .or_else(|| d.children().find(is_declarator))
    })
    .filter(is_declarator)
  {
    own = Some(inner);
  }
  match own.as_ref() {
    None => left_out.extend(qualifiers(param)),
    Some(o) => match o.kind().as_ref() {
      "pointer_declarator" | "abstract_pointer_declarator" => left_out.extend(qualifiers(o)),
      "array_declarator" | "abstract_array_declarator" => {
        let brackets = o
          .field("declarator")
          .map_or(o.range().start, |d| d.range().end);
        left_out.push(brackets..o.range().end);
        suffix = "*";
      }
      _ => {}
    },
  }
  // The identifier a declarator ends at, past `*`, `&` and `[]`.
  let mut name = top;
  while let Some(d) = name.clone().filter(|d| d.kind() != "identifier") {
    name = d
      .field("declarator")
      .or_else(|| d.children().find(|c| c.is_named()));
  }
  left_out.extend(name.map(|n| n.range()));
  let mut ty: String = param.text()[..end - start]
    .char_indices()
    .filter(|(i, c)| !c.is_whitespace() && !left_out.iter().any(|r| r.contains(&(start + i))))
    .map(|(_, c)| c)
    .collect();
  ty.push_str(suffix);
  ty
}

/// The declarations one item of a translation unit or a namespace body makes.
fn _namespace_item<'a, D: Doc>(
  child: &Node<'a, D>,
  src: &[u8],
  protos: &mut Prototypes,
  out: &mut Vec<Declaration>,
) {
  match child.kind().as_ref() {
    "namespace_definition" => out.extend(_namespace_to_decl(child, src, protos)),
    "class_specifier" | "struct_specifier" | "union_specifier" => {
      out.extend(_class_to_decl(child, src))
    }
    "function_definition" => {
      let start = out.len();
      out.extend(_function_to_decl(child, src, false));
      if protos.extern_c {
        _mark_extern_c(&mut out[start..]);
      }
    }
    "template_declaration" => out.extend(_template_to_decl(child, src)),
    "enum_specifier" => out.extend(_enum_to_decl(child, src)),
    // `typedef struct { … } Point;` defines the type it names.
    "type_definition" => out.extend(_typedef_to_decl(child, src)),
    // `struct Point { int x; } point;` wraps the type definition inside a
    // `declaration`. Only surface named definitions that carry a body so
    // variable declarations like `struct Point p;` are ignored.
    "declaration" => {
      if protos.extern_c && !_is_static(child) {
        for declarator in child.field_children("declarator") {
          if let Some(key) = _function_key(&declarator, &protos.path, true) {
            protos
              .extern_cs
              .entry(key)
              .or_default()
              .push(child.range().start);
          }
        }
      }
      if let Some(ty) = child.field("type") {
        if ty.field("name").is_some() && ty.field("body").is_some() {
          match ty.kind().as_ref() {
            "class_specifier" | "struct_specifier" | "union_specifier" => {
              out.extend(_class_to_decl(&ty, src))
            }
            "enum_specifier" => out.extend(_enum_to_decl(&ty, src)),
            _ => {}
          }
        }
      }
    }
    // `extern "C"` changes linkage, not scope: what it holds is declared
    // where it stands, a braced list or a single declaration.
    "linkage_specification" => {
      let prev_extern_c = protos.extern_c;
      // A chain of single-declaration specifiers is unwrapped in a loop, not
      // a frame each.
      let mut spec = child.clone();
      loop {
        if let Some(val) = spec.field("value") {
          protos.extern_c = val.text().as_ref() == "\"C\"";
        }
        match spec.field("body") {
          Some(inner) if inner.kind() == "linkage_specification" => spec = inner,
          Some(body) if body.kind() == "declaration_list" => {
            _walk_namespace(&body, src, protos, out);
            break;
          }
          Some(body) => {
            _namespace_item(&body, src, protos, out);
            break;
          }
          None => break,
        }
      }
      protos.extern_c = prev_extern_c;
    }
    _ => {}
  }
}

fn _namespace_to_decl<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  protos: &mut Prototypes,
) -> Option<Declaration> {
  let unnamed = node.field("name").is_none();
  let name = field_text(node, "name").unwrap_or_else(|| "?".to_string());
  let body = node.field("body")?;
  // The same walk as the file's top level, so a namespace nested in braces
  // inside another is read too (#76). `namespace a::b` is in `b` in `a`.
  let depth = protos.path.len();
  protos
    .path
    .extend(name.split("::").filter(|s| !s.is_empty()).map(String::from));
  let mut children = Vec::new();
  _walk_namespace(&body, src, protos, &mut children);
  protos.path.truncate(depth);
  if unnamed {
    _mark_internal(&mut children);
  }

  let sig = format!("namespace {}", name);
  let range = node.range();
  Some(Declaration {
    kind: DeclarationKind::Namespace,
    name: name.clone(),
    signature: sig,
    bases: Vec::new(),
    attrs: Vec::new(),
    docs: Vec::new(),
    docs_inside: false,
    group: None,
    visibility: if unnamed { "private" } else { "" }.to_string(),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: range.start,
    native_kind: Some("namespace".to_string()),
    modifiers: Vec::new(),
    deprecated: false,
    children,
    calls: Vec::new(),
  })
}

/// What an unnamed namespace declares has internal linkage: only its own
/// translation unit can name it, its nested namespaces' members included
/// (#172). Each is `private`, as a `static` function is, so `--no-private`
/// leaves it out and the call graph keeps other files' calls off it. A
/// class's members keep their access.
fn _mark_internal(decls: &mut [Declaration]) {
  for d in decls {
    d.visibility = "private".to_string();
    if d.kind == DeclarationKind::Namespace {
      _mark_internal(&mut d.children);
    }
  }
}

/// Whether `path` is compiled on its own, as a translation unit, rather
/// than included: not a header (`.hpp`, `.hh`), nor an Arduino sketch
/// file, which the build joins with the sketch's others.
fn _is_translation_unit(path: &Path) -> bool {
  path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
    ["c", "cpp", "cc", "cxx", "c++", "cu"]
      .iter()
      .any(|unit| e.eq_ignore_ascii_case(unit))
  })
}

/// Takes the walk's internal-linkage marks back off: they are on
/// namespace-scope declarations, where nothing else is `private`. A
/// class's members keep their access.
fn _clear_internal(decls: &mut [Declaration]) {
  for d in decls {
    d.visibility.clear();
    if d.kind == DeclarationKind::Namespace {
      _clear_internal(&mut d.children);
    }
  }
}

/// Whether a definition is declared `static`. At namespace scope that is
/// internal linkage: only its own translation unit can call it (#172).
fn _is_static<'a, D: Doc>(node: &Node<'a, D>) -> bool {
  node
    .children()
    .any(|c| c.kind() == "storage_class_specifier" && c.text() == "static")
}

fn _class_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  _class_to_decl_named(node, src, None)
}

/// [`_class_to_decl`] under `alias` when the type has no name of its own, as in
/// `typedef struct { … } Point;`.
fn _class_to_decl_named<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  alias: Option<String>,
) -> Option<Declaration> {
  let name = field_text(node, "name")
    .or(alias)
    .unwrap_or_else(|| "?".to_string());
  let kind_str = match node.kind().as_ref() {
    "struct_specifier" => "struct",
    "union_specifier" => "union",
    _ => "class",
  };

  let bases = _class_bases(node);
  let body = node.field("body");
  let mut children = Vec::new();

  if let Some(b) = body {
    for child in children_through_conditionals(&b) {
      _class_member(&child, src, &mut children);
    }
  }

  let mut sig = format!("{} {}", kind_str, name);
  if !bases.is_empty() {
    sig.push_str(" : ");
    sig.push_str(&bases.join(", "));
  }

  let range = node.range();
  Some(Declaration {
    kind: DeclarationKind::Class,
    name: name.clone(),
    signature: sig,
    bases,
    attrs: Vec::new(),
    docs: Vec::new(),
    docs_inside: false,
    group: None,
    visibility: String::new(),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: range.start,
    native_kind: Some(kind_str.to_string()),
    modifiers: Vec::new(),
    deprecated: false,
    children,
    calls: Vec::new(),
  })
}

/// Build a constructor/destructor `Declaration` from a `declaration` whose
/// declarator is a `function_declarator` (no return type).
fn _ctor_decl_to_decl<'a, D: Doc>(node: &Node<'a, D>, func: &Node<'a, D>) -> Option<Declaration> {
  let (raw_name, params, _) = _function_name_and_params(func)?;

  let kind = if raw_name.starts_with('~') {
    DeclarationKind::Destructor
  } else {
    DeclarationKind::Constructor
  };

  let sig = format!("{}({})", raw_name, params.join(", "));
  let range = node.range();
  Some(Declaration {
    kind,
    name: raw_name,
    signature: sig,
    bases: Vec::new(),
    attrs: Vec::new(),
    docs: Vec::new(),
    docs_inside: false,
    group: None,
    visibility: String::new(),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: range.start,
    native_kind: Some("ctor".to_string()),
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls: Vec::new(),
  })
}

/// The members one item of a class body declares (#184).
///
/// tree-sitter-cpp writes a data member and a method declared without a body
/// alike, as a `field_declaration`; a constructor or a conversion operator
/// has no return type and arrives as a `declaration`. A declarator that leads
/// to a function, past the `*` or `&` of its return type, is a method, every
/// declarator counts (`int a, b;`), and a member with no declarator at all is
/// a nested type (`class Inner { … };`, `enum Mode { … };`). A member template
/// is the member under its `template <…>`.
fn _class_member<'a, D: Doc>(child: &Node<'a, D>, src: &[u8], out: &mut Vec<Declaration>) {
  match child.kind().as_ref() {
    "function_definition" => out.extend(_function_to_decl(child, src, true)),
    "type_definition" => out.extend(_typedef_to_decl(child, src)),
    kind @ ("field_declaration" | "declaration") => {
      let declarators: Vec<_> = child.field_children("declarator").collect();
      // A named type defined here is a member of its own, whether or not an
      // object of it is declared too (`struct Inner { … } value;`). With
      // nothing else declared, so is a forward declaration (`class Impl;`),
      // as at the top level, and an anonymous union or struct, whose fields
      // are the class's. An unnamed type an object is declared with is only
      // that object's type, and the field shows it.
      // The members of an unnamed type an object is declared with are listed
      // under that object's field, the only place they can be reached from;
      // under the first object only, when there are several (`struct { … }
      // a, b;`), since a copy under each would double the tree at every
      // level of nesting.
      let mut anonymous_members = Vec::new();
      if let Some(ty) = child.field("type") {
        let has_body = ty.field("body").is_some();
        let named_definition = has_body && ty.field("name").is_some();
        if named_definition || declarators.is_empty() {
          out.extend(_nested_type_to_decl(&ty, src));
        } else if has_body {
          anonymous_members = _nested_type_to_decl(&ty, src)
            .map(|d| d.children)
            .unwrap_or_default();
        }
      }
      for d in &declarators {
        match _function_declarator(d) {
          Some((func, markers)) => {
            let is_ctor = kind == "declaration"
              && child.field("type").is_none()
              && func.kind() == "function_declarator";
            if is_ctor {
              out.extend(_ctor_decl_to_decl(child, &func));
            } else {
              out.extend(_method_decl_to_decl(child, &func, &markers));
            }
          }
          None if kind == "field_declaration" => {
            if let Some(mut field) = _field_to_decl(child, d) {
              field.children = std::mem::take(&mut anonymous_members);
              out.push(field);
            }
          }
          None => {}
        }
      }
    }
    "template_declaration" => {
      let before = out.len();
      for inner in child.children().filter(|c| c.is_named()) {
        match inner.kind().as_ref() {
          "function_definition" | "field_declaration" | "declaration" => {
            _class_member(&inner, src, out)
          }
          "class_specifier" | "struct_specifier" | "union_specifier" => {
            out.extend(_class_to_decl(&inner, src))
          }
          _ => {}
        }
      }
      // The member spans its `template <…>` line, which `show` needs to
      // print what `T` is.
      let range = child.range();
      for decl in &mut out[before..] {
        decl.start_line = child.start_pos().line() + 1;
        decl.start_byte = range.start;
        decl.doc_start_byte = range.start;
      }
    }
    _ => {}
  }
}

/// The nested type a member defines or forward-declares; `None` for a type
/// the member only uses (`int`, an unnamed type with no body).
fn _nested_type_to_decl<'a, D: Doc>(ty: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  if ty.field("body").is_none() && ty.field("name").is_none() {
    return None;
  }
  match ty.kind().as_ref() {
    "class_specifier" | "struct_specifier" | "union_specifier" => _class_to_decl(ty, src),
    "enum_specifier" => _enum_to_decl(ty, src),
    _ => None,
  }
}

/// `typedef struct { … } Point;`: the type it defines, named by the typedef
/// when the type has no name of its own, and spanning the whole typedef. A
/// typedef of an existing type (`typedef int Id;`) defines none.
fn _typedef_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  let ty = node.field("type")?;
  ty.field("body")?;
  // Named by its first plain alias (`Point` in `typedef struct { … } Point,
  // *PointRef;`), else by the identifier under the first one (`*Point`).
  let declarators: Vec<_> = node.field_children("declarator").collect();
  let alias = declarators
    .iter()
    .find(|d| d.kind() == "type_identifier")
    .or(declarators.first())
    .and_then(|d| _declarator_name(d));
  let mut decl = match ty.kind().as_ref() {
    "class_specifier" | "struct_specifier" | "union_specifier" => {
      _class_to_decl_named(&ty, src, alias)?
    }
    "enum_specifier" => {
      let mut decl = _enum_to_decl(&ty, src)?;
      if ty.field("name").is_none() {
        if let Some(alias) = alias {
          decl.signature = format!("enum {alias}");
          decl.name = alias;
        }
      }
      decl
    }
    _ => return None,
  };
  let range = node.range();
  decl.start_line = node.start_pos().line() + 1;
  decl.end_line = node.end_pos().line() + 1;
  decl.start_byte = range.start;
  decl.end_byte = range.end;
  decl.doc_start_byte = range.start;
  Some(decl)
}

/// The function declarator under `decl`, past the pointer, reference and
/// parentheses a return type wraps around it (`int* f()`, `const T& f()`), and
/// those markers as written (`*`, `&`, `&&`), which belong to the return type.
/// A conversion operator (`operator bool()`) is returned as its
/// `operator_cast`. `None` for a declarator that is not a function's, which
/// includes a pointer to one: in `int (*handler)(int)` the parentheses put the
/// name under the `*`, so `handler` is a pointer, data and not a method.
/// Parentheses around the bare name (`int (max)(int, int)`, which keeps a
/// function-like macro from expanding) still declare a function.
fn _function_declarator<'a, D: Doc>(decl: &Node<'a, D>) -> Option<(Node<'a, D>, String)> {
  let mut node = decl.clone();
  let mut markers = String::new();
  loop {
    match node.kind().as_ref() {
      "function_declarator"
        if node
          .field("declarator")
          .is_some_and(|d| d.kind() == "parenthesized_declarator" && !_bare_name_in_parens(&d)) =>
      {
        return None
      }
      "function_declarator" | "operator_cast" => return Some((node, markers)),
      "pointer_declarator" | "reference_declarator" => {
        for token in node.children().filter(|c| !c.is_named()) {
          markers.push_str(&token.text());
        }
        node = node
          .field("declarator")
          .or_else(|| node.children().find(|c| c.is_named()))?;
      }
      "parenthesized_declarator" => {
        let inner = node.children().find(|c| c.is_named())?;
        node = inner;
      }
      _ => return None,
    }
  }
}

/// Whether a parenthesized declarator holds a bare name and nothing else.
fn _bare_name_in_parens<'a, D: Doc>(parens: &Node<'a, D>) -> bool {
  let mut named = parens.children().filter(|c| c.is_named());
  matches!(
    (named.next(), named.next()),
    (Some(only), None) if matches!(
      only.kind().as_ref(),
      "identifier" | "field_identifier" | "qualified_identifier"
    )
  )
}

/// A conversion operator's target type as written (`int*`, `const int&`),
/// and the abstract declarator holding its parameters and qualifiers.
fn _conversion_parts<'a, D: Doc>(func: &Node<'a, D>) -> Option<(String, Node<'a, D>)> {
  let mut target: Vec<String> = func
    .children()
    .filter(|c| c.kind() == "type_qualifier")
    .map(|c| c.text().trim().to_string())
    .collect();
  target.push(collapse_ws(&func.field("type")?.text()).trim().to_string());
  let mut target = target.join(" ");
  let mut node = func.field("declarator")?;
  loop {
    match node.kind().as_ref() {
      "abstract_function_declarator" => return Some((target, node)),
      "abstract_pointer_declarator" | "abstract_reference_declarator" => {
        for token in node.children().filter(|c| !c.is_named()) {
          target.push_str(&token.text());
        }
        let inner = node
          .field("declarator")
          .or_else(|| node.children().find(|c| c.kind().starts_with("abstract_")))?;
        node = inner;
      }
      _ => return None,
    }
  }
}

/// What follows a function's parameter list as written: `const`, a ref
/// qualifier, `noexcept`, `override`, a trailing return type. It tells a
/// `const` overload from the other one.
fn _trailing_qualifiers<'a, D: Doc>(holder: &Node<'a, D>) -> String {
  holder
    .children()
    .skip_while(|c| c.kind() != "parameter_list")
    .skip(1)
    .filter(|c| c.is_named())
    .map(|c| collapse_ws(&c.text()).trim().to_string())
    .collect::<Vec<_>>()
    .join(" ")
}

/// A declaration's return type as written, with the `const` or `volatile`
/// beside its type and the `*` or `&` its declarator carries.
fn _return_type<'a, D: Doc>(node: &Node<'a, D>, markers: &str) -> Option<String> {
  let ty = node.field("type")?;
  let mut parts: Vec<String> = node
    .children()
    .filter(|c| c.kind() == "type_qualifier")
    .map(|c| c.text().trim().to_string())
    .collect();
  parts.push(format!("{}{markers}", collapse_ws(&ty.text()).trim()));
  Some(parts.join(" "))
}

/// The name a function declarator gives (`getRef`, `~Foo`, `operator==`, and
/// `operator int*` for a conversion operator), its parameters, and the
/// qualifiers after them.
fn _function_name_and_params<'a, D: Doc>(
  func: &Node<'a, D>,
) -> Option<(String, Vec<String>, String)> {
  if func.kind() == "operator_cast" {
    let (target, holder) = _conversion_parts(func)?;
    return Some((
      format!("operator {target}"),
      _function_params(&holder, &[]),
      _trailing_qualifiers(&holder),
    ));
  }
  Some((
    _drill_function_declarator_name(func)?,
    _function_params(func, &[]),
    _trailing_qualifiers(func),
  ))
}

/// A method `Declaration` from a member declared without a body, given the
/// function declarator found under it and the markers (`*`, `&`) that belong
/// to its return type.
fn _method_decl_to_decl<'a, D: Doc>(
  node: &Node<'a, D>,
  func: &Node<'a, D>,
  markers: &str,
) -> Option<Declaration> {
  let (raw_name, params, trailing) = _function_name_and_params(func)?;
  let return_type = _return_type(node, markers);

  let kind = if raw_name.starts_with('~') {
    DeclarationKind::Destructor
  } else if raw_name.contains("operator") {
    DeclarationKind::Operator
  } else {
    DeclarationKind::Method
  };

  let mut sig = String::new();
  if let Some(rt) = return_type {
    if !rt.is_empty() {
      sig.push_str(&rt);
      sig.push(' ');
    }
  }
  sig.push_str(&raw_name);
  sig.push('(');
  sig.push_str(&params.join(", "));
  sig.push(')');
  if !trailing.is_empty() {
    sig.push(' ');
    sig.push_str(&trailing);
  }

  let range = node.range();
  Some(Declaration {
    kind,
    name: raw_name,
    signature: sig,
    bases: Vec::new(),
    attrs: Vec::new(),
    docs: Vec::new(),
    docs_inside: false,
    group: None,
    visibility: String::new(),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: range.start,
    native_kind: Some("method".to_string()),
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls: Vec::new(),
  })
}

fn _function_to_decl<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  inside_class: bool,
) -> Option<Declaration> {
  let name = _function_definition_name(node)
    .or_else(|| field_text(node, "name"))
    .unwrap_or_else(|| "?".to_string());

  // Bare `name` is used for symbol lookup (callers/callees suffix matching),
  // so for `void Greeter::greet()` it's just `greet`. The signature wants
  // the full `Greeter::greet` so the rendered output preserves scope.
  let sig_name = _function_definition_qualified_name(node).unwrap_or_else(|| name.clone());

  // The parameters and the return type's `*` or `&` sit on the declarator,
  // not on the definition.
  let func = node
    .field("declarator")
    .and_then(|d| _function_declarator(&d));
  let markers = func.as_ref().map(|(_, m)| m.as_str()).unwrap_or_default();
  let return_type = _return_type(node, markers);

  let (params, trailing) = func
    .as_ref()
    .and_then(|(f, _)| _function_name_and_params(f))
    .map(|(_, params, trailing)| (params, trailing))
    .unwrap_or_default();
  let params = _knr_param_types(node, params);

  let kind = if inside_class {
    if name.contains("operator") {
      DeclarationKind::Operator
    } else if name.starts_with('~') {
      DeclarationKind::Destructor
    } else {
      DeclarationKind::Method
    }
  } else {
    DeclarationKind::Function
  };

  let mut sig = String::new();
  if let Some(rt) = return_type {
    sig.push_str(&rt);
    sig.push(' ');
  }
  sig.push_str(&sig_name);
  sig.push('(');
  sig.push_str(&params.join(", "));
  sig.push(')');
  if !trailing.is_empty() {
    sig.push(' ');
    sig.push_str(&trailing);
  }

  // A `static` free function is its translation unit's alone; in a class,
  // `static` means no `this`, not linkage.
  let visibility = if !inside_class && _is_static(node) {
    "private"
  } else {
    ""
  };

  let calls = _extract_calls(node, src);
  let range = node.range();
  Some(Declaration {
    kind,
    name: name.clone(),
    signature: sig,
    bases: Vec::new(),
    attrs: Vec::new(),
    docs: Vec::new(),
    docs_inside: false,
    group: None,
    visibility: visibility.to_string(),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: range.start,
    native_kind: Some(if inside_class { "method" } else { "function" }.to_string()),
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls,
  })
}

fn _template_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  for child in node.children() {
    if !child.is_named() {
      continue;
    }
    let kind = child.kind();
    if kind == "class_specifier" || kind == "struct_specifier" || kind == "union_specifier" {
      return _class_to_decl(&child, src);
    } else if kind == "function_definition" {
      return _function_to_decl(&child, src, false);
    }
  }
  None
}

fn _enum_to_decl<'a, D: Doc>(node: &Node<'a, D>, _src: &[u8]) -> Option<Declaration> {
  let name = field_text(node, "name").unwrap_or_else(|| "?".to_string());
  let sig = format!("enum {}", name);
  let range = node.range();
  Some(Declaration {
    kind: DeclarationKind::Enum,
    name: name.clone(),
    signature: sig,
    bases: Vec::new(),
    attrs: Vec::new(),
    docs: Vec::new(),
    docs_inside: false,
    group: None,
    visibility: String::new(),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: range.start,
    native_kind: Some("enum".to_string()),
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls: Vec::new(),
  })
}

/// A data member from one of its declaration's declarators: named by the
/// identifier inside it (`p` in `int* p`, `arr` in `int arr[4]`), with the
/// declarator as written in its signature.
fn _field_to_decl<'a, D: Doc>(node: &Node<'a, D>, decl: &Node<'a, D>) -> Option<Declaration> {
  let written = collapse_ws(&decl.text()).trim().to_string();
  let name = _declarator_name(decl).unwrap_or_else(|| written.clone());
  // A type defined in the same declaration is listed as a member of its
  // own, so the field names it rather than repeating its body.
  let type_str = node.field("type").map(|t| match t.field("body") {
    Some(body) => {
      let head = &t.text()[..body.range().start - t.range().start];
      let head = collapse_ws(head).trim().to_string();
      if t.field("name").is_some() {
        head
      } else {
        format!("{head} {{…}}")
      }
    }
    None => collapse_ws(&t.text()).trim().to_string(),
  });

  let sig = if let Some(t) = type_str {
    format!("{} {}", t, written)
  } else {
    written
  };

  let range = node.range();
  Some(Declaration {
    kind: DeclarationKind::Field,
    name,
    signature: sig,
    bases: Vec::new(),
    attrs: Vec::new(),
    docs: Vec::new(),
    docs_inside: false,
    group: None,
    visibility: String::new(),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: range.start,
    native_kind: Some("field".to_string()),
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls: Vec::new(),
  })
}

/// The identifier a data member's declarator names, past the pointer,
/// reference, array, initializer and function-pointer parentheses around it
/// (`md` in `EVP_MD *(*md)(void)`).
fn _declarator_name<'a, D: Doc>(decl: &Node<'a, D>) -> Option<String> {
  let mut node = decl.clone();
  loop {
    match node.kind().as_ref() {
      "field_identifier" | "identifier" | "type_identifier" => {
        return Some(node.text().trim().to_string())
      }
      "pointer_declarator"
      | "reference_declarator"
      | "array_declarator"
      | "function_declarator"
      | "parenthesized_declarator"
      | "init_declarator"
      | "attributed_declarator" => {
        node = node
          .field("declarator")
          .or_else(|| node.children().find(|c| c.is_named()))?;
      }
      _ => return None,
    }
  }
}

/// The base types a class or struct names after its `:`, as written
/// (`Base<int>`, `ns::Shape`); the matcher reduces them to the bare name.
///
/// The `base_class_clause` is a child of the class, not a field of it (#178).
/// Beside each base it holds what is not one, and those are what is dropped:
/// the `public` before it (an `access_specifier`), a `virtual`, an attribute,
/// a comment, and the anonymous colon and commas. Naming those rather than the
/// kinds a base can take keeps a kind the list never heard of, such as
/// `decltype(expr)`, where a list of base kinds would drop it in silence, and
/// a class whose base went missing reads as a class with none.
fn _class_bases<'a, D: Doc>(node: &Node<'a, D>) -> Vec<String> {
  let Some(clause) = node.children().find(|c| c.kind() == "base_class_clause") else {
    return Vec::new();
  };
  clause
    .children()
    .filter(|c| {
      c.is_named()
        && !matches!(
          c.kind().as_ref(),
          "access_specifier" | "virtual" | "attribute_declaration" | "comment"
        )
    })
    .map(|c| collapse_ws(&c.text()))
    // A base the parser had to invent (`struct X : public {}`) has no text.
    .filter(|t| !t.is_empty())
    .collect()
}

/// The parameters of a function declarator, or of a conversion operator's,
/// which keeps them on its abstract declarator.
fn _function_params<'a, D: Doc>(node: &Node<'a, D>, _src: &[u8]) -> Vec<String> {
  let mut params = Vec::new();
  let param_list = if node.kind() == "operator_cast" {
    node.field("declarator").and_then(|d| d.field("parameters"))
  } else {
    node.field("parameters")
  };
  if let Some(pl) = param_list {
    for child in pl.children() {
      // A parameter with a default (`int n = 0`) and a variadic one
      // (`Args... args`, `...`) are parameters too; reading the first kind
      // alone dropped them from the signature.
      if child.kind() == "..." {
        params.push("...".to_string());
      } else if child.is_named()
        && matches!(
          child.kind().as_ref(),
          "parameter_declaration"
            | "optional_parameter_declaration"
            | "variadic_parameter_declaration"
            | "variadic_parameter"
            | "identifier"
        )
      {
        let text = collapse_ws(&child.text());
        if !text.is_empty() {
          params.push(text);
        }
      }
    }
  }
  params
}

/// Old-style (K&R) C definitions name their parameters in an identifier list
/// and declare each one's type after the declarator, before the body
/// (`int f(a, b) char *a; long b; { … }`). Give each bare name the type its
/// declaration gives it, so the signature reads `f(char *a, long b)`.
fn _knr_param_types<'a, D: Doc>(node: &Node<'a, D>, params: Vec<String>) -> Vec<String> {
  let declarations: Vec<Node<'a, D>> = node
    .children()
    .filter(|c| c.kind().as_ref() == "declaration")
    .collect();
  if declarations.is_empty() {
    return params;
  }
  params
    .into_iter()
    .map(|param| {
      if param.is_empty() || !param.chars().all(|c| c.is_alphanumeric() || c == '_') {
        return param;
      }
      for decl in &declarations {
        let Some(ty) = decl.field("type") else {
          continue;
        };
        let mut declarators = decl.field_children("declarator").peekable();
        let Some(first_end) = declarators.peek().map(|d| d.range().start) else {
          continue;
        };
        let prefix: Vec<String> = decl
          .children()
          .take_while(|c| c.range().end <= first_end)
          .map(|c| collapse_ws(&c.text()))
          .filter(|s| !s.is_empty())
          .collect();
        let type_str = if prefix.is_empty() {
          collapse_ws(&ty.text())
        } else {
          prefix.join(" ")
        };
        for declarator in declarators {
          if _declarator_name(&declarator).as_deref() == Some(param.as_str()) {
            return format!("{} {}", type_str, collapse_ws(&declarator.text()));
          }
        }
      }
      param
    })
    .collect()
}

/// Extract just the bare callable name from a `function_definition` node by
/// drilling through its `function_declarator` to the inner declarator.
/// `field_text(node, "declarator")` returns the full `greet()` text instead
/// of `greet`, which breaks suffix matching for `callers` / `callees`.
fn _function_definition_name<'a, D: Doc>(node: &Node<'a, D>) -> Option<String> {
  let declarator = node.field("declarator")?;
  _drill_function_declarator_name(&declarator)
}

fn _drill_function_declarator_name<'a, D: Doc>(node: &Node<'a, D>) -> Option<String> {
  let kind = node.kind();
  let kind: &str = kind.as_ref();
  match kind {
    "function_declarator" => {
      let inner = node.field("declarator")?;
      _drill_function_declarator_name(&inner)
    }
    "pointer_declarator" | "reference_declarator" | "parenthesized_declarator" => {
      let inner = node
        .field("declarator")
        .or_else(|| node.children().find(|c| c.is_named()))?;
      _drill_function_declarator_name(&inner)
    }
    "identifier" | "field_identifier" | "operator_name" | "destructor_name" => {
      Some(collapse_ws(&node.text()).trim().to_string())
    }
    "operator_cast" => _function_name_and_params(node).map(|(name, _, _)| name),
    "qualified_identifier" | "scoped_identifier" => {
      // For out-of-line method definitions: `Foo::bar` → just `bar`.
      let text = collapse_ws(&node.text());
      Some(text.rsplit("::").next().unwrap_or(&text).trim().to_string())
    }
    _ => Some(collapse_ws(&node.text()).trim().to_string()),
  }
}

/// Sibling of `_function_definition_name` that preserves scope qualifiers
/// for the rendered signature. `void Greeter::greet()` → `Greeter::greet`,
/// keeping the `Foo::` that the bare-name extractor strips for lookup.
fn _function_definition_qualified_name<'a, D: Doc>(node: &Node<'a, D>) -> Option<String> {
  let declarator = node.field("declarator")?;
  _drill_function_declarator_qname(&declarator)
}

fn _drill_function_declarator_qname<'a, D: Doc>(node: &Node<'a, D>) -> Option<String> {
  let kind = node.kind();
  let kind: &str = kind.as_ref();
  match kind {
    "function_declarator" => {
      let inner = node.field("declarator")?;
      _drill_function_declarator_qname(&inner)
    }
    "pointer_declarator" | "reference_declarator" | "parenthesized_declarator" => {
      let inner = node
        .field("declarator")
        .or_else(|| node.children().find(|c| c.is_named()))?;
      _drill_function_declarator_qname(&inner)
    }
    "operator_cast" => _function_name_and_params(node).map(|(name, _, _)| name),
    // Explicit terminals — preserve the full scope (`Foo::bar`) for
    // signature rendering. The catch-all below would also return the
    // full text today, but pinning these makes the intent explicit and
    // protects against tree-sitter-cpp grammar drift introducing a new
    // wrapper node that the catch-all would silently truncate.
    "qualified_identifier"
    | "scoped_identifier"
    | "identifier"
    | "field_identifier"
    | "operator_name"
    | "destructor_name" => Some(collapse_ws(&node.text()).trim().to_string()),
    _ => Some(collapse_ws(&node.text()).trim().to_string()),
  }
}

// ---------------------------------------------------------------------------
// Call-site extraction
// ---------------------------------------------------------------------------

fn _extract_calls<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Vec<CallSite> {
  let mut out = Vec::new();
  let body = node.field("body").unwrap_or_else(|| node.clone());
  _walk_calls_in_body(&body, src, &mut out);
  out
}

fn _walk_calls_in_body<'a, D: Doc>(node: &Node<'a, D>, src: &[u8], out: &mut Vec<CallSite>) {
  crate::adapters::base::walk_preorder_built(node, |node| {
    let kind = node.kind();
    let kind: &str = kind.as_ref();
    if matches!(
      kind,
      // A lambda is walked through: an anonymous closure is no declaration of its own, so its calls
      // are the enclosing one's (#179).
      "function_definition" | "class_specifier" | "struct_specifier" | "namespace_definition"
    ) {
      return false;
    }

    if kind == "call_expression" {
      if let Some(cs) = _call_site_from_call_cpp(node, src) {
        out.push(cs);
      }
    } else if kind == "new_expression" {
      if let Some(cs) = _call_site_from_new_expression(node, src) {
        out.push(cs);
      }
    }
    true
  });
}

fn _call_site_from_call_cpp<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<CallSite> {
  let func = node.field("function")?;
  let (name, receiver) = _split_callee_cpp(&func, src)?;
  let line = node.start_pos().line() as u32 + 1;
  Some(CallSite {
    name,
    receiver: crate::core::bounded_receiver(receiver),
    line,
    kind: CallKind::Call,
    receiver_scope: ReceiverScope::None,
    imports: Vec::new(),
    arity: None,
    path_root: None,
    receiver_type: None,
    through_path: false,
    receiver_local: false,
    path_in_project: false,
  })
}

fn _call_site_from_new_expression<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<CallSite> {
  let type_node = node
    .field("type")
    .or_else(|| node.children().find(|c| c.is_named() && c.kind() != "new"))?;
  let raw = String::from_utf8_lossy(&src[type_node.range()]).to_string();
  let name = _last_type_segment_cpp(&raw);
  if name.is_empty() {
    return None;
  }
  let line = node.start_pos().line() as u32 + 1;
  Some(CallSite {
    name,
    receiver: None,
    line,
    kind: CallKind::Construct,
    receiver_scope: ReceiverScope::None,
    imports: Vec::new(),
    arity: None,
    path_root: None,
    receiver_type: None,
    through_path: false,
    receiver_local: false,
    path_in_project: false,
  })
}

fn _split_callee_cpp<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
) -> Option<(String, Option<String>)> {
  let kind = node.kind();
  let kind: &str = kind.as_ref();
  match kind {
    "identifier" | "field_identifier" | "destructor_name" => {
      let text = String::from_utf8_lossy(&src[node.range()]).to_string();
      Some((text, None))
    }
    "field_expression" => {
      let field = node.field("field")?;
      let arg = node.field("argument");
      let name = String::from_utf8_lossy(&src[field.range()]).to_string();
      let receiver = arg.map(|a| collapse_ws(&String::from_utf8_lossy(&src[a.range()])));
      Some((name, receiver))
    }
    "qualified_identifier" | "scoped_identifier" => {
      let raw = String::from_utf8_lossy(&src[node.range()]).to_string();
      let collapsed = collapse_ws(&raw);
      let name = collapsed
        .rsplit("::")
        .next()
        .unwrap_or(&collapsed)
        .to_string();
      let receiver = if collapsed.contains("::") {
        let cut = collapsed.rfind("::").unwrap();
        Some(collapsed[..cut].to_string())
      } else {
        None
      };
      Some((name, receiver))
    }
    "template_function" => {
      let name_node = node
        .field("name")
        .or_else(|| node.children().find(|c| c.is_named()))?;
      _split_callee_cpp(&name_node, src)
    }
    _ => {
      let raw = String::from_utf8_lossy(&src[node.range()]).to_string();
      let collapsed = collapse_ws(&raw);
      if collapsed.is_empty() {
        return None;
      }
      let name = collapsed
        .rsplit("::")
        .next()
        .unwrap_or(&collapsed)
        .rsplit('.')
        .next()
        .unwrap_or(&collapsed)
        .split('<')
        .next()
        .unwrap_or(&collapsed)
        .trim()
        .to_string();
      if name.is_empty() {
        return None;
      }
      Some((name, None))
    }
  }
}

fn _last_type_segment_cpp(text: &str) -> String {
  let head = text.split('<').next().unwrap_or(text).trim();
  head
    .rsplit("::")
    .next()
    .unwrap_or(head)
    .rsplit('.')
    .next()
    .unwrap_or(head)
    .trim()
    .to_string()
}
