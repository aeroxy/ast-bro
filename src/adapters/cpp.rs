use super::base::{
  children_through_conditionals, code_text, collapse_ws, document, field_text, is_block_doc,
  walk_preorder, walk_preorder_built, LanguageAdapter,
};
use super::cpp_macros::{code_mask, is_macro};
use crate::core::{CallKind, CallSite, Declaration, DeclarationKind, ParseResult, ReceiverScope};
use ast_grep_core::{Doc, Node};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::Path;
use std::rc::Rc;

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
    has_objects: language == "cpp" && !_is_header(path),
    conditionals: _conditionals(&root),
    guards: _guards(&root),
    macro_changes: _macro_changes(source),
    ..Prototypes::default()
  };
  _walk_namespace(&root, source, &mut protos, &mut decls);
  protos.drop_defined(&mut decls);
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
    error_count: 0,
    imports: Vec::new(),
    object_properties: Vec::new(),
    local_classes: Vec::new(),
    inner_imports: Vec::new(),
    self_types: match language {
      "cpp" => _classes_of_functions(&root),
      _ => Vec::new(),
    },
    calls: Vec::new(),
  }
}

/// Where each function starts that a class has and whose code stands outside of it, with
/// the class: `Cart` of `int Cart::total() { … }`, and `CartTest` of the test `TEST_F(CartTest,
/// Adds) { … }`, which is a method of a class that extends it. See `ParseResult::self_types`.
fn _classes_of_functions<'a, D: Doc>(root: &Node<'a, D>) -> Vec<(usize, Vec<String>)> {
  let mut out = Vec::new();
  walk_preorder(root, |n| {
    if n.kind() == "function_definition" {
      let classes = _classes_of_function(n).filter(|classes| !classes.is_empty());
      // Of a template the declaration starts at either.
      let whole = n.parent().filter(|p| p.kind() == "template_declaration");
      for part in whole.iter().chain([n]) {
        out.extend(classes.clone().map(|classes| (part.range().start, classes)));
      }
    }
    !matches!(
      n.kind().as_ref(),
      "function_definition"
        | "class_specifier"
        | "struct_specifier"
        | "union_specifier"
        | "enum_specifier"
        | "declaration"
        | "expression_statement"
    )
  });
  out
}

fn _classes_of_function<'a, D: Doc>(function: &Node<'a, D>) -> Option<Vec<String>> {
  let mut name = function.field("declarator")?;
  let mut parameters = None;
  while name.kind().ends_with("_declarator") {
    parameters = name.field("parameters").or(parameters);
    let inner = name.field("declarator");
    name = inner.or_else(|| name.children().find(|c| c.is_named()))?;
  }
  if name.kind() == "qualified_identifier" {
    let (_, scopes) = _innermost(&name);
    return Some(vec![scopes.trim_end().trim_end_matches("::").to_string()]);
  }
  // `TEST(Suite, Name)` names no class.
  let text = name.text();
  let is_macro = |c: char| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_';
  let has_type = function.field("type").is_some();
  if has_type || text == "TEST" || !text.chars().all(is_macro) {
    return None;
  }
  let given = parameters?;
  let given = given
    .children()
    .filter(|p| p.kind() == "parameter_declaration");
  let given = given.filter(|p| p.field("declarator").is_none());
  let mut types = given.filter_map(|p| p.field("type"));
  // The other one of `TEST_F(CartTest, Total)` is a title.
  Some(
    types
      .next()
      .iter()
      .map(|ty| ty.text().to_string())
      .collect(),
  )
}

/// How many of the parse errors of a C/C++ tree are the one that the usual
/// `extern "C"` guard of a header leaves; see [`_is_split_extern_c_guard`].
pub(crate) fn guard_errors<D: Doc>(root: &Node<D>) -> usize {
  let mut guards = 0;
  walk_preorder(root, |node| {
    if _tests_cplusplus(node) {
      guards += node.children().filter(_is_split_extern_c_guard).count();
    }
    true
  });
  guards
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

/// A function's full name, as segments, and its parameters' types; see
/// [`_function_key`].
type FunctionKey = (Vec<String>, Vec<String>);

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
  statics: HashMap<FunctionKey, Vec<usize>>,
  /// Where each `extern "C"` prototype stands, by its key; see [`_function_key`].
  extern_cs: HashMap<FunctionKey, Vec<usize>>,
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
  /// Whether `Foo x(y);` may build an object: in C++, outside of a header.
  has_objects: bool,
  /// Where the file defines each function, by its key; see [`_function_key`].
  defined: HashMap<FunctionKey, Vec<usize>>,
  /// The key of each prototype, with its first byte and its signature.
  declared: Vec<(FunctionKey, (usize, String))>,
}

impl Prototypes {
  /// Drops from `decls` the prototypes of functions that the file defines too.
  fn drop_defined(&self, decls: &mut Vec<Declaration>) {
    fn drop_from(decls: &mut Vec<Declaration>, both: &HashSet<&(usize, String)>) {
      decls.retain(|d| !is_prototype(d) || !both.contains(&(d.start_byte, d.signature.clone())));
      for d in decls {
        if d.kind == DeclarationKind::Namespace {
          drop_from(&mut d.children, both);
        }
      }
    }
    let both = self.declared.iter();
    let both = both.filter(|(key, at)| self.has_applicable(&self.defined, key, at.0));
    drop_from(decls, &both.map(|(_, at)| at).collect());
  }

  /// Whether a function in `map` for `key` applies to the one at byte `at`, a
  /// prototype to a definition or the reverse: one in a branch that is never
  /// built together with it does not.
  fn has_applicable(
    &self,
    map: &HashMap<FunctionKey, Vec<usize>>,
    key: &FunctionKey,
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
  fn is_internal(&self, key: &FunctionKey, at: usize) -> bool {
    self.has_applicable(&self.statics, key, at)
  }

  /// Whether an `extern "C"` prototype of `key` applies to a definition at
  /// byte `at`.
  fn is_extern_c(&self, key: &FunctionKey, at: usize) -> bool {
    self.has_applicable(&self.extern_cs, key, at)
  }

  /// Gives `decls`, which the `declarator` in `item` defines at the byte `at`, the linkage of
  /// a prototype that applies to them.
  fn link<'a, D: Doc>(
    &self,
    item: &Node<'a, D>,
    declarator: &Node<'a, D>,
    at: usize,
    decls: &mut [Declaration],
  ) {
    let key = |name_only| _function_key(item, declarator, &self.path, name_only);
    if key(self.is_c).is_some_and(|key| self.is_internal(&key, at)) {
      for d in decls {
        d.visibility = "private".to_string();
      }
    } else if key(true).is_some_and(|key| self.is_extern_c(&key, at)) {
      _mark_extern_c(decls);
    }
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
  bytes: Range<usize>,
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
  let children = _items(node);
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
          if let Some(key) = _function_key(child, &declarator, &protos.path, name_only) {
            target.entry(key).or_default().push(item.range().start);
          }
        }
      }
    }
  }
  for child in children {
    let start = out.len();
    _namespace_item(&child, src, protos, out);
    _document(&mut out[start..], &child, src);
    let item = _templated(&child);
    if item.kind() == "function_definition" {
      if let Some(decl) = item.field("declarator") {
        protos.link(&child, &decl, item.range().start, &mut out[start..]);
      }
    }
  }
}

/// Gives the first of `decls` the doc comment above the item `node` that declares them.
fn _document<'a, D: Doc>(decls: &mut [Declaration], node: &Node<'a, D>, src: &[u8]) {
  let is_doc = |text: &str| {
    let line = text.strip_prefix("///").or(text.strip_prefix("//!"));
    let line = line.or(text.strip_prefix("/*!"));
    is_block_doc(text) || line.is_some_and(|rest| !rest.starts_with(['/', '<']))
  };
  // What stands above `extern "C" {` is about all in it.
  let body = node
    .field("body")
    .filter(|_| node.kind() == "linkage_specification");
  let is_block = body.is_some_and(|b| b.kind() == "declaration_list");
  if let Some(first) = decls.first_mut().filter(|_| !is_block) {
    document(first, node, src, is_doc);
  }
}

/// The items of a translation unit or a namespace body, in conditionals and in
/// errors too. One construct that the grammar can't read, such as a `{` in each
/// branch of an `#if` and one `}` for both, can put all that follows in an error,
/// or in the body of the function before it ([`_split_body`]).
fn _items<'a, D: Doc>(node: &Node<'a, D>) -> Vec<Node<'a, D>> {
  let mut out = Vec::new();
  let mut stack = children_through_conditionals(node);
  stack.reverse();
  while let Some(n) = stack.pop() {
    let first = stack.len();
    if n.is_error() {
      stack.extend(children_through_conditionals(&n));
    } else {
      // `extern "C" int f() { … }`
      let inner = n
        .field("body")
        .filter(|_| n.kind() == "linkage_specification");
      let item = _templated(inner.as_ref().unwrap_or(&n));
      stack.extend(
        _split_body(&item)
          .into_iter()
          .flat_map(|(_, behind)| behind),
      );
      out.push(n);
    }
    stack[first..].reverse();
  }
  out
}

type Nodes<'a, D> = Vec<Node<'a, D>>;

/// The parts of the function `node`'s body before the first function in it, and those from
/// there on. C and C++ have none in there, so the outer one ended before it, and a `{` too
/// many kept its body open. `None` where there is none.
fn _split_body<'a, D: Doc>(node: &Node<'a, D>) -> Option<(Nodes<'a, D>, Nodes<'a, D>)> {
  let body = node
    .field("body")
    .filter(|_| node.kind() == "function_definition" && !_is_namespace(node))?;
  let mut own = children_through_conditionals(&body);
  let first = own
    .iter()
    .position(|part| _is_function(&_templated(part)))?;
  let behind = own.split_off(first);
  // GNU C has functions in functions. There the body is closed, and no error stands before.
  let is_open = body.children().last().is_some_and(|c| c.is_missing());
  let has_error = |part: &Node<'a, D>| {
    let mut found = false;
    walk_preorder(part, |n| {
      found |= n.is_error() || n.is_missing();
      !found
    });
    found
  };
  if !is_open && !own.iter().any(has_error) {
    return None;
  }
  while own.last().is_some_and(|part| part.kind() == "comment") {
    own.pop();
  }
  Some((own, behind))
}

/// The name and the head of the function `node` where the parser takes it for a field `Env`
/// and the rest for an error, as in `void Env::open(int n) { … }` behind a class that is
/// never closed.
fn _head_in_error<'a, D: Doc>(node: &Node<'a, D>) -> Option<(String, String)> {
  let from = node.field("declarator")?.range().end;
  let mut behind = node.children().filter(|c| c.range().start >= from);
  let rest = behind.find(|c| c.is_error() && c.text().starts_with("::"))?;
  let rest = rest.text();
  let name = rest.split('(').next()?.rsplit("::").next()?;
  let end = node.field("body")?.range().start - node.range().start;
  let head = collapse_ws(node.text().get(..end)?).trim().to_string();
  Some((name.trim().to_string(), head))
}

/// Whether `node` is a namespace that reads as a function `details` of the type
/// `namespace`, without parameters, as it does behind a class that is never closed.
fn _is_namespace<'a, D: Doc>(node: &Node<'a, D>) -> bool {
  let ty = node.field("type").filter(|ty| ty.text() == "namespace");
  let declarator = ty.and_then(|_| node.field("declarator"));
  declarator.is_some_and(|d| _function_declarator(&d).is_none())
}

/// Whether `node`, which stands in a function's body, is a function itself. A macro's call
/// with a block reads as one too: without a type (`foreach (auto x, all) { … }`), or in C as
/// one of the type `for_each` without parameters (`for_each(x) { … }`). So does what follows an
/// `else` or a `for_each(x)`, as one of that type: a function `if`, or one whose parameters
/// have no names (`for_each(y) { … }`, or `sum += get(x);` up to the next `{`).
fn _is_function<'a, D: Doc>(node: &Node<'a, D>) -> bool {
  let declarator = node
    .field("declarator")
    .filter(|_| node.kind() == "function_definition");
  let Some((func, _)) = declarator.and_then(|d| _function_declarator(&d)) else {
    return false;
  };
  let name = func.field("declarator");
  let Some(ty) = node.field("type") else {
    // `Env::Env() { … }`, `Env::~Env() { … }`, `Env::operator bool() { … }`
    return func.kind() == "operator_cast"
      || name.is_some_and(|n| n.kind() == "qualified_identifier");
  };
  let has_name = |p: &Node<'a, D>| {
    p.field("declarator").is_some() || matches!(p.text().as_ref(), "void" | "...")
  };
  let params = func.field("parameters");
  let mut params = params.iter().flat_map(|ps| ps.children());
  let is_call = ty.text() == "else"
    || ty.kind() == "macro_type_specifier"
      && params.any(|p| p.is_named() && p.kind() != "comment" && !has_name(&p));
  !is_call && !name.is_some_and(|n| matches!(n.text().as_ref(), "for" | "if" | "switch" | "while"))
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

/// What the one template declaration `item` is of, or `None` for any other node.
fn _template_of<'a, D: Doc>(item: &Node<'a, D>) -> Option<Node<'a, D>> {
  let named = item.children().filter(|c| c.is_named() && !c.is_error());
  let inner = named.filter(|c| c.kind() != "comment").last();
  inner.filter(|_| item.kind() == "template_declaration")
}

/// What a template declaration declares or defines, or `item` itself. A member
/// template of a class template has two lists: `template <class T> template <class U>`.
fn _templated<'a, D: Doc>(item: &Node<'a, D>) -> Node<'a, D> {
  let mut item = item.clone();
  while let Some(inner) = _template_of(&item) {
    item = inner;
  }
  item
}

/// What tells the function that the `declarator` in `item` declares or
/// defines, in the namespaces `path`, from every other: its full name, as
/// segments (`int N::f(int)` adds `N`), its parameters' types and the kinds of
/// its template's parameters. `None` for a declarator of no function.
fn _function_key<'a, D: Doc>(
  item: &Node<'a, D>,
  declarator: &Node<'a, D>,
  path: &[String],
  is_c: bool,
) -> Option<FunctionKey> {
  let (func, _) = _function_declarator(declarator)?;
  let mut name = func.field("declarator")?;
  if name.kind() == "function_declarator" {
    name = _name_behind_macro(&name)?;
  }
  // `Status` in `my_api Status Open();` reads as a scope, without its `::`.
  let mut part = name.clone();
  while part.kind() == "qualified_identifier" {
    let inner = part.field("name")?;
    if part.children().any(|c| c.is_missing()) {
      name = inner.clone();
    }
    part = inner;
  }
  // `int (f)(int)` keeps a macro `f` from expanding and names `f`.
  let name: String = name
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
  let mut types = if types == ["void"] { Vec::new() } else { types };
  let mut item = item.clone();
  while let Some(inner) = _template_of(&item) {
    let parameters = item.field("parameters");
    let parameters = parameters.iter().flat_map(|ps| ps.children());
    let parameters = parameters.filter(|p| p.is_named() && !p.is_error() && p.kind() != "comment");
    // Of `template <> void send<int>(int n);` too.
    types.push("<".to_string());
    types.extend(parameters.map(|p| {
      match p.kind().replace("optional_", "") {
        // `int N`
        kind if kind == "parameter_declaration" => format!("<{}", _param_type(&p)),
        kind => format!("<{kind}"),
      }
    }));
    item = inner;
  }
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
  let mut left_out: Vec<Range<usize>> = Vec::new();
  // `int /* units */ x`
  crate::adapters::base::walk_preorder(param, |n| {
    left_out.extend((n.kind() == "comment").then(|| n.range()));
    true
  });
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
      .or_else(|| d.children().find(|c| c.is_named() && c.kind() != "comment"));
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
  let item = _templated(child);
  if item.kind() == "function_definition" {
    let declarator = item.field("declarator");
    let key = declarator.and_then(|d| _function_key(child, &d, &protos.path, protos.is_c));
    if let Some(key) = key {
      let at = item.range().start;
      protos.defined.entry(key).or_default().push(at);
    }
  }
  match child.kind().as_ref() {
    "namespace_definition" => out.extend(_namespace_to_decl(child, src, protos)),
    "function_definition" if _is_namespace(child) => {
      out.extend(_namespace_to_decl(child, src, protos))
    }
    "class_specifier" | "struct_specifier" | "union_specifier" => {
      out.extend(_class_to_decl(child, src))
    }
    "function_definition" => {
      let start = out.len();
      out.extend(_class_as_type(child).and_then(|ty| _class_to_decl(&ty, src)));
      out.extend(_function_to_decl(child, src, false));
      if protos.extern_c {
        _mark_extern_c(&mut out[start..]);
      }
    }
    "template_declaration" if item.kind() == "declaration" => _prototypes(child, protos, out),
    "template_declaration" => {
      if item.kind() == "function_definition" {
        out.extend(_class_as_type(&item).and_then(|ty| _class_to_decl(&ty, src)));
      }
      out.extend(_template_to_decl(child, src));
    }
    "enum_specifier" => out.extend(_enum_to_decl(child, src)),
    // `typedef struct { … } Point;` defines the type it names.
    "type_definition" => out.extend(_typedef_to_decl(child, src)),
    // `struct Point { int x; } point;` wraps the type definition inside a
    // `declaration`. Only surface named definitions that carry a body so
    // variable declarations like `struct Point p;` are ignored.
    // Behind a class that is never closed, all of it reads as members.
    "declaration" | "field_declaration" => {
      if protos.extern_c && !_is_static(child) {
        for declarator in child.field_children("declarator") {
          if let Some(key) = _function_key(child, &declarator, &protos.path, true) {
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
      _prototypes(child, protos, out);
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
  _friends(child, src, protos, out);
}

/// The functions that a class in `item` defines as its friends. Such a function is no
/// method but one of the namespace around the class: `swap(a, b)` calls it without an
/// object.
fn _friends<'a, D: Doc>(
  item: &Node<'a, D>,
  src: &[u8],
  protos: &mut Prototypes,
  out: &mut Vec<Declaration>,
) {
  walk_preorder_built(item, |node| {
    let kind = node.kind();
    if kind != "friend_declaration" {
      return kind.starts_with("preproc_")
        || matches!(
          kind.as_ref(),
          "class_specifier"
            | "struct_specifier"
            | "union_specifier"
            | "field_declaration_list"
            | "field_declaration"
            | "declaration"
            | "type_definition"
            | "template_declaration"
        );
    }
    let function = node.children().find(|c| c.kind() == "function_definition");
    let Some(function) = function else {
      return false;
    };
    // With its `template <…>`.
    let whole = node.parent().filter(|p| p.kind() == "template_declaration");
    let whole = whole.unwrap_or_else(|| node.clone());
    let at = whole.range().start;
    let declarator = function.field("declarator");
    let key = declarator.as_ref();
    let key = key.and_then(|d| _function_key(&whole, d, &protos.path, protos.is_c));
    if let Some(key) = key {
      protos.defined.entry(key).or_default().push(at);
    }
    if let Some(mut decl) = _function_to_decl(&function, src, false) {
      if let Some(declarator) = &declarator {
        protos.link(&whole, declarator, at, std::slice::from_mut(&mut decl));
      }
      decl.start_line = whole.start_pos().line() + 1;
      decl.start_byte = at;
      decl.doc_start_byte = at;
      _document(std::slice::from_mut(&mut decl), &whole, src);
      out.push(decl);
    }
    false
  });
}

fn _namespace_to_decl<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  protos: &mut Prototypes,
) -> Option<Declaration> {
  let name = field_text(node, "name").or_else(|| field_text(node, "declarator"));
  let name = name.filter(|name| !name.is_empty());
  let unnamed = name.is_none();
  let name = name.unwrap_or_else(|| "?".to_string());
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

fn _is_header(path: &Path) -> bool {
  let extension = path.extension().and_then(|e| e.to_str());
  extension.is_some_and(|e| e.starts_with(['h', 'H']))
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
    .map(|name| collapse_ws(&name))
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
      let start = children.len();
      _class_member(&child, src, &mut children);
      _document(&mut children[start..], &child, src);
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
    "function_definition" if _is_namespace(child) => {
      let mut protos = Prototypes::default();
      let mut namespace = _namespace_to_decl(child, src, &mut protos);
      if let Some(namespace) = &mut namespace {
        protos.drop_defined(&mut namespace.children);
      }
      out.extend(namespace);
    }
    "function_definition" => {
      out.extend(_class_as_type(child).and_then(|ty| _class_to_decl(&ty, src)));
      out.extend(_function_to_decl(child, src, true));
    }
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

/// The class that the function definition `node` has, body and all, as its return type.
/// C++ has no such function: the parser lost its way in the class, behind a macro that
/// it can't read, and took the next member for the function. In C a `struct` of fields
/// alone can be one (`struct pair { int a, b; } make(void) { … }`).
fn _class_as_type<'a, D: Doc>(node: &Node<'a, D>) -> Option<Node<'a, D>> {
  let ty = node.field("type")?;
  let is_member = |c: Node<D>| {
    matches!(
      c.kind().as_ref(),
      "function_definition" | "access_specifier"
    )
  };
  ty.field("body")?.children().any(is_member).then_some(ty)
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
      "qualified_identifier" => {
        let (name, scope) = _innermost(&node);
        // `my_api Type *f();`: the macro reads as the type, and the type as a scope.
        if name.kind() == "pointer_type_declarator" {
          markers = format!(" {}", collapse_ws(&scope).trim());
        }
        node = name;
      }
      "pointer_declarator" | "pointer_type_declarator" | "reference_declarator" => {
        for token in node.children().filter(|c| !c.is_named()) {
          markers.push_str(&token.text());
        }
        node = node
          .field("declarator")
          .or_else(|| node.children().find(|c| c.is_named()))?;
      }
      "parenthesized_declarator" | "attributed_declarator" => {
        let inner = node.children().find(|c| c.is_named())?;
        node = inner;
      }
      _ => return None,
    }
  }
}

/// The name at the end of the qualified name `node`, past each of its scopes, and
/// what is written before it.
fn _innermost<'a, D: Doc>(node: &Node<'a, D>) -> (Node<'a, D>, String) {
  let mut name = node.clone();
  while name.kind() == "qualified_identifier" {
    let Some(inner) = name.field("name") else {
      break;
    };
    name = inner;
  }
  let before = name.range().start - node.range().start;
  (name, node.text()[..before].to_string())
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
    .map(|c| code_text(&c))
    .collect::<Vec<_>>()
    .join(" ")
}

/// The return type of the function `func` that `node` declares or defines, as
/// written: its type with the `const` or `volatile` beside it and the `*` or `&` of
/// its declarator. With a macro before it, the macro reads as the type, and the type
/// is left in an error (`my_api Status Open();`). A whole class is left out
/// ([`_class_as_type`]).
fn _return_type<'a, D: Doc>(
  node: &Node<'a, D>,
  func: Option<&Node<'a, D>>,
  markers: &str,
) -> Option<String> {
  let ty = node.field("type")?.range();
  let end = func.map_or(ty.end, |f| f.range().start);
  let is_name = |c: &Node<'a, D>| {
    let is_type = |n: Node<'a, D>| n.is_named() && !n.kind().ends_with("_declarator");
    c.is_error() && c.children().len() > 0 && c.children().all(is_type)
  };
  let is_class = _class_as_type(node).is_some();
  let parts: Vec<String> = node
    .children()
    .filter(|c| c.range().end <= end)
    .filter(|c| c.range() == ty && !is_class || c.kind() == "type_qualifier" || is_name(c))
    .map(|c| code_text(&c))
    .collect();
  (!parts.is_empty()).then(|| format!("{}{markers}", parts.join(" ")))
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

/// The `native_kind` of a function that a file declares and does not define
/// (`int add(int, int);`).
pub(crate) const PROTOTYPE: &str = "prototype";

/// Whether `d` is a prototype. The function is the one that a file, mostly
/// another, defines, and its callers are found there.
pub fn is_prototype(d: &Declaration) -> bool {
  d.native_kind.as_deref() == Some(PROTOTYPE)
}

/// The prototypes that the statement `item` declares, behind `template <…>` or not:
/// `int f(int), g();` are two. Without a type it is none, `REGISTER(Foo);`, nor behind
/// one that is defined there: `struct Node { … } __aligned(8);`.
fn _prototypes<'a, D: Doc>(
  item: &Node<'a, D>,
  protos: &mut Prototypes,
  out: &mut Vec<Declaration>,
) {
  let node = _templated(item);
  let Some(ty) = node.field("type").filter(|ty| ty.field("body").is_none()) else {
    return;
  };
  // `std::mutex m(other);` reads like a function, and builds an object.
  let may_be_object =
    protos.has_objects && item.kind() != "template_declaration" && ty.text() != "void";
  let start = out.len();
  for declarator in node.field_children("declarator") {
    let Some((func, markers)) = _function_declarator(&declarator) else {
      continue;
    };
    let Some(mut decl) = _method_decl_to_decl(&node, &func, &markers) else {
      continue;
    };
    // `API DECLARE_MUTEX(lock);` does too, but `int MAX(Config);` is a function.
    let is_plain = matches!(
      ty.kind().as_ref(),
      "primitive_type" | "sized_type_specifier"
    );
    let is_macro = is_macro(&decl.name) && !is_plain;
    if (may_be_object || is_macro) && _may_take_values(&func) {
      continue;
    }
    decl.kind = DeclarationKind::Function;
    decl.native_kind = Some(PROTOTYPE.to_string());
    decl.start_line = item.start_pos().line() + 1;
    decl.start_byte = item.range().start;
    decl.doc_start_byte = decl.start_byte;
    let key = _function_key(item, &declarator, &protos.path, protos.is_c);
    let is_internal = |key| protos.is_internal(key, node.range().start);
    if _is_static(&node) || key.as_ref().is_some_and(is_internal) {
      decl.visibility = "private".to_string();
    }
    let at = (decl.start_byte, decl.signature.clone());
    protos.declared.extend(key.map(|key| (key, at)));
    out.push(decl);
  }
  if protos.extern_c {
    _mark_extern_c(&mut out[start..]);
  }
}

/// Whether the function `func` is nothing but a name and parameters that may be
/// variables as well as types: `m(other)`, `DECLARE_MUTEX(lock)`, `v(std::begin(a))`.
fn _may_take_values<'a, D: Doc>(func: &Node<'a, D>) -> bool {
  let Some(params) = func.field("parameters") else {
    return false;
  };
  let may_be_value = |p: &Node<'a, D>| {
    let declarator = p.field("declarator").map(|d| d.kind().into_owned());
    p.field("type").is_some_and(|ty| {
      let is_name = matches!(
        ty.kind().as_ref(),
        "type_identifier" | "qualified_identifier" | "template_type"
      );
      is_name
        && match declarator.as_deref() {
          Some(kind) => kind == "abstract_function_declarator",
          None => ty.range() == p.range() && !ty.text().ends_with('>'),
        }
    })
  };
  let named = |n: &Node<'a, D>| {
    let all = n.children().filter(|c| c.is_named());
    all.filter(|c| c.kind() != "comment").collect::<Vec<_>>()
  };
  let params = named(&params);
  // `noexcept` and `-> T` come behind a function only, and no object is an operator.
  let is_bare = named(func).len() == 2;
  let name = func.field("declarator");
  is_bare
    && name.is_some_and(|n| n.kind() != "operator_name")
    && !params.is_empty()
    && params.iter().all(may_be_value)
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
  let sig_name = _drill_function_declarator_qname(func).unwrap_or_else(|| raw_name.clone());
  let return_type = _return_type(node, Some(func), markers);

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
  sig.push_str(&sig_name);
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
  let return_type = _return_type(node, func.as_ref().map(|(f, _)| f), markers);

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

  let (name, sig) = _head_in_error(node).unwrap_or((name, sig));

  // A `static` free function is its translation unit's alone; in a class,
  // `static` means no `this`, not linkage.
  let visibility = if !inside_class && _is_static(node) {
    "private"
  } else {
    ""
  };

  let own = _split_body(node).map(|(own, _)| own);
  let mut calls = Vec::new();
  match &own {
    Some(own) => own
      .iter()
      .for_each(|part| _walk_calls_in_body(part, src, &mut calls)),
    None => calls = _extract_calls(node, src),
  }
  let last = own.and_then(|own| own.last().cloned().or_else(|| node.field("declarator")));
  let last = last.as_ref().unwrap_or(node);
  // It starts behind a class that reads as its type.
  let class = _class_as_type(node);
  let behind = class.and_then(|t| node.children().find(|c| c.range().start >= t.range().end));
  let first = behind.as_ref().unwrap_or(node);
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
    start_line: first.start_pos().line() + 1,
    end_line: last.end_pos().line() + 1,
    start_byte: first.range().start,
    end_byte: last.range().end,
    doc_start_byte: first.range().start,
    native_kind: Some(if inside_class { "method" } else { "function" }.to_string()),
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls,
  })
}

fn _template_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  let item = _templated(node);
  match item.kind().as_ref() {
    "class_specifier" | "struct_specifier" | "union_specifier" => _class_to_decl(&item, src),
    "function_definition" => _function_to_decl(&item, src, false),
    _ => None,
  }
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
  let written = code_text(decl);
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
    None => code_text(&t),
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
        let text = code_text(&child);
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
      if inner.kind() == "function_declarator" {
        return _name_behind_macro(&inner).map(|name| name.text().trim().to_string());
      }
      _drill_function_declarator_name(&inner)
    }
    "pointer_declarator"
    | "pointer_type_declarator"
    | "reference_declarator"
    | "parenthesized_declarator"
    | "attributed_declarator" => {
      let inner = node
        .field("declarator")
        .or_else(|| node.children().find(|c| c.is_named()))?;
      _drill_function_declarator_name(&inner)
    }
    "identifier" | "field_identifier" | "operator_name" | "destructor_name" => {
      Some(collapse_ws(&node.text()).trim().to_string())
    }
    "operator_cast" => _function_name_and_params(node).map(|(name, _, _)| name),
    // For out-of-line method definitions: `Foo::bar` → just `bar`, as for
    // `Status Open` in `my_api Status Open();`, where the macro reads as the type.
    "qualified_identifier" if node.field("name").is_some() => {
      _drill_function_declarator_name(&_innermost(node).0)
    }
    "qualified_identifier" | "scoped_identifier" => {
      let text = collapse_ws(&node.text());
      Some(text.rsplit("::").next().unwrap_or(&text).trim().to_string())
    }
    _ => Some(collapse_ws(&node.text()).trim().to_string()),
  }
}

/// The function's name in `inner`, which reads as a function that returns another.
/// None does, but a macro can look like it: `my_api int (lua_next)(lua_State *L);`,
/// `void C_SYMBOL(Yield)();`, `STDMETHOD_(ULONG, Release)();`.
fn _name_behind_macro<'a, D: Doc>(inner: &Node<'a, D>) -> Option<Node<'a, D>> {
  let params = inner.field("parameters")?;
  let named = params.children().filter(|c| c.is_named());
  named.filter(|c| c.kind() != "comment").last()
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
      if inner.kind() == "function_declarator" {
        return Some(collapse_ws(&inner.text()).trim().to_string());
      }
      _drill_function_declarator_qname(&inner)
    }
    "pointer_declarator"
    | "pointer_type_declarator"
    | "reference_declarator"
    | "parenthesized_declarator"
    | "attributed_declarator" => {
      let inner = node
        .field("declarator")
        .or_else(|| node.children().find(|c| c.is_named()))?;
      _drill_function_declarator_qname(&inner)
    }
    "operator_cast" => _function_name_and_params(node).map(|(name, _, _)| name),
    "qualified_identifier" => {
      let (name, scope) = _innermost(node);
      match name.kind().as_ref() {
        // `Foo::operator bool() const` has its parameters in it.
        "operator_cast" => Some(scope + &_drill_function_declarator_qname(&name)?),
        "pointer_type_declarator" => _drill_function_declarator_qname(&name),
        _ => Some(collapse_ws(&node.text()).trim().to_string()),
      }
    }
    // Explicit terminals — preserve the full scope (`Foo::bar`) for
    // signature rendering. The catch-all below would also return the
    // full text today, but pinning these makes the intent explicit and
    // protects against tree-sitter-cpp grammar drift introducing a new
    // wrapper node that the catch-all would silently truncate.
    "scoped_identifier" | "identifier" | "field_identifier" | "operator_name"
    | "destructor_name" => Some(collapse_ws(&node.text()).trim().to_string()),
    _ => Some(collapse_ws(&node.text()).trim().to_string()),
  }
}

// ---------------------------------------------------------------------------
// Call-site extraction
// ---------------------------------------------------------------------------

fn _extract_calls<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Vec<CallSite> {
  let mut out = Vec::new();
  let mut parts = super::base::calling_parts(node, node.field("body"), "field_initializer_list");
  if node.field("body").is_some() {
    let declarator = node.field("declarator");
    let function = declarator.and_then(|d| _function_declarator(&d));
    parts.extend(function.and_then(|(f, _)| f.field("parameters")));
  }
  for part in parts {
    _walk_calls_in_body(&part, src, &mut out);
  }
  out
}

/// Every call below `node`. Nothing in a body is a declaration of its own, so the
/// calls in a lambda (#179) and in the methods of a local class (#330) are the
/// enclosing one's.
fn _walk_calls_in_body<'a, D: Doc>(node: &Node<'a, D>, src: &[u8], out: &mut Vec<CallSite>) {
  let mut around = super::base::Around::default();
  walk_preorder_built(node, |node| {
    around.reach(node);
    let call = match node.kind().as_ref() {
      "field_declaration_list" => {
        let members = children_through_conditionals(node);
        let names = members.iter().filter_map(_function_definition_name);
        around.enter(node, Some(("this", Rc::new(names.collect()))));
        None
      }
      "call_expression" => _call_site_from_call_cpp(node, src),
      "new_expression" => _call_site_from_new_expression(node, src),
      _ => None,
    };
    out.extend(call.and_then(|cs| around.settle(cs, true)));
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
