use super::base::{code_text, collapse_ws, document, field_text, LanguageAdapter};
use crate::core::{CallKind, CallSite, Declaration, DeclarationKind, ParseResult, ReceiverScope};
use ast_grep_core::{Doc, Node};
use std::collections::HashSet;
use std::path::Path;
use std::rc::Rc;

pub struct RubyAdapter;

/// The qualified path of a class or module declared under `parents` when
/// Ruby does not name it `parents` + its written name: `class ::Top` inside
/// `module Outer` defines `Top`, from the top level. The declaration stays
/// where it is written, as `map` outlines the source; `None` for anything
/// else.
pub(crate) fn qualified_path(_parents: &[String], d: &Declaration) -> Option<Vec<String>> {
  let top = d.name.strip_prefix("::")?;
  (!top.is_empty()).then(|| vec![top.to_string()])
}

impl LanguageAdapter for RubyAdapter {
  fn language_name(&self) -> &'static str {
    "ruby"
  }

  fn parse<'a, D: Doc>(&self, path: &Path, source: &[u8], root: Node<'a, D>) -> ParseResult {
    let mut decls = Vec::new();
    _walk_module(&root, source, &mut decls);
    let calls = super::base::loose_calls(&root, &decls, |part, calls| {
      _walk_calls_in_body(part, source, calls)
    });
    ParseResult {
      path: path.to_path_buf(),
      language: self.language_name(),
      source: source.to_vec(),
      line_count: source.iter().filter(|&&b| b == b'\n').count() + 1,
      declarations: decls,
      error_count: 0,
      imports: Vec::new(),
      object_properties: Vec::new(),
      local_classes: Vec::new(),
      inner_imports: Vec::new(),
      self_types: Vec::new(),
      calls,
    }
  }
}

fn _walk_module<'a, D: Doc>(node: &Node<'a, D>, src: &[u8], out: &mut Vec<Declaration>) {
  for child in node.children() {
    if !child.is_named() {
      continue;
    }
    if let Some(decl) = _node_to_decl(&child, src) {
      out.push(decl);
    }
  }
}

fn _node_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  let mut decl = match node.kind().as_ref() {
    "module" => _module_to_decl(node, src),
    "class" => _class_to_decl(node, src),
    "method" => _method_to_decl(node, src),
    "singleton_method" => _singleton_method_to_decl(node, src),
    "call" => _call_to_decl(node, src),
    // tree-sitter-ruby uses one `assignment` kind for both regular and
    // constant assignments — distinguish by the LHS shape.
    "assignment" if node.field("left").is_some_and(|l| l.kind() == "constant") => {
      _constant_to_decl(node, src)
    }
    "assignment" => _assignment_to_decl(node, src),
    _ => None,
  }?;
  _document(&mut decl, node, src);
  Some(decl)
}

/// Gives `decl` the comment above the `node` that it was read from. It stands above the
/// `private` in front of a method, and outside of the body whose first statement it is about.
fn _document<'a, D: Doc>(decl: &mut Declaration, node: &Node<'a, D>, src: &[u8]) {
  let mut at = node.clone();
  while let Some(parent) = at.parent() {
    let goes_on = match parent.kind().as_ref() {
      "argument_list" | "call" => true,
      "body_statement" => at.prev().is_none(),
      _ => false,
    };
    if !goes_on {
      break;
    }
    at = parent;
  }
  // `# frozen_string_literal: true`, `# rubocop:disable …`
  const DIRECTIVES: [&str; 9] = [
    "!",
    "-*-",
    "coding:",
    "encoding:",
    "frozen_string_literal:",
    "rubocop:",
    "shareable_constant_value:",
    "typed:",
    "warn_indent:",
  ];
  let is_doc = |text: &str| {
    let words = text.trim_start_matches('#').trim_start();
    // `# :nodoc:`
    let of_rdoc = words
      .strip_prefix(':')
      .and_then(|rest| rest.split_once(':'));
    let is_of_rdoc = of_rdoc.is_some_and(|(word, behind)| {
      !word.is_empty() && !word.contains(' ') && !behind.starts_with(':')
    });
    !is_of_rdoc && !DIRECTIVES.iter().any(|d| words.starts_with(d))
  };
  document(decl, &at, src, is_doc);
}

fn _module_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  let name = _module_name(node, src)?;
  let body = node.field("body");
  let mut children = Vec::new();
  // What its body runs itself, as Rails' `test "…" do … end`.
  let mut calls = Vec::new();

  if let Some(b) = body {
    children = _body_decls(&b, src);
    for part in super::base::loose(&b, &children) {
      _walk_calls_in_body(&part, src, &mut calls);
    }
  }

  let sig = format!("module {}", name);
  let range = node.range();
  Some(Declaration {
    // Ruby modules are namespacing/mixin units, not classes — they
    // can't be instantiated. `Namespace` is the closest canonical kind;
    // `native_kind: "module"` preserves the source-true keyword for
    // outline/digest rendering.
    kind: DeclarationKind::Namespace,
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
    native_kind: Some("module".to_string()),
    modifiers: Vec::new(),
    deprecated: false,
    children,
    calls,
  })
}

fn _class_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  let name = field_text(node, "name").unwrap_or_else(|| "?".to_string());
  // The `superclass` node spans the `<` operator as well as the superclass
  // expression. Taking the first named child other than `comment` drops `<`
  // while preserving computed superclasses (`Struct.new(...)`, `Data.define(...)`)
  // alongside constants and scope-resolved paths.
  let superclass = node
    .field("superclass")
    .and_then(|s| s.children().find(|c| c.is_named() && c.kind() != "comment"))
    .map(|c| collapse_ws(&c.text()).trim().to_string())
    .unwrap_or_default();

  let body = node.field("body");
  let mut children = Vec::new();
  // What its body runs itself, as Rails' `test "…" do … end`.
  let mut calls = Vec::new();

  if let Some(b) = body {
    children = _body_decls(&b, src);
    for part in super::base::loose(&b, &children) {
      _walk_calls_in_body(&part, src, &mut calls);
    }
  }

  let mut sig = format!("class {}", name);
  if !superclass.is_empty() {
    sig.push_str(" < ");
    sig.push_str(&superclass);
  }

  let range = node.range();
  Some(Declaration {
    kind: DeclarationKind::Class,
    name: name.clone(),
    signature: sig,
    bases: if superclass.is_empty() {
      Vec::new()
    } else {
      vec![superclass]
    },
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
    native_kind: Some("class".to_string()),
    modifiers: Vec::new(),
    deprecated: false,
    children,
    calls,
  })
}

/// The declarations of a class's or module's body, with Ruby's visibility
/// applied. A bare `private` / `protected` / `public` sets the visibility of
/// the methods after it. The same word in front of a definition
/// (`private def helper`, which works because `def` returns the method's
/// name) sets that method's alone, as does `private_class_method` in front
/// of a `def self.x`; and `private :helper` sets it for a method defined
/// above (#253). A section leaves `def self.x` alone, as Ruby does, and a
/// `class << self` block keeps its own visibility scope.
fn _body_decls<'a, D: Doc>(body: &Node<'a, D>, src: &[u8]) -> Vec<Declaration> {
  let mut out: Vec<Declaration> = Vec::new();
  let mut current_vis = String::new();
  // Where the `class << self` blocks are: an `attr_*` in one defines class
  // methods.
  let mut blocks: Vec<std::ops::Range<usize>> = Vec::new();
  for child in body.children() {
    if !child.is_named() {
      continue;
    }
    let in_block = |d: &Declaration| blocks.iter().any(|b| b.contains(&d.start_byte));
    if child.kind() == "singleton_class" {
      let (decls, named) = _singleton_class_decls(&child, src);
      // `private :x` inside the block reaches a `def self.x` above it too.
      for (keyword, names) in &named {
        _set_visibility_of_names(&mut out, keyword, names, true, in_block);
      }
      blocks.push(child.range());
      out.extend(decls);
      continue;
    }
    if let Some(vis) = _visibility_scope(&child) {
      current_vis = vis;
      continue;
    }
    if let Some((def, keyword)) = _modified_def(&child) {
      if let Some(mut d) = _node_to_decl(&def, src) {
        // Ruby defines the method first, in its section, and then calls the
        // keyword with its name: `private def self.x` makes the instance
        // method `x` private, `private_class_method def x` the class method.
        _apply_section(&mut d, &current_vis);
        let singleton = keyword.ends_with("_class_method");
        if _is_attr(&d) {
          if !singleton {
            _set_visibility(&mut d, &keyword);
          }
          out.push(d);
        } else {
          let names = [d.name.clone()];
          out.push(d);
          _set_visibility_of_names(&mut out, &keyword, &names, singleton, in_block);
        }
      }
      continue;
    }
    if let Some((keyword, names)) = _visibility_of_names(&child) {
      let singleton = keyword.ends_with("_class_method");
      _set_visibility_of_names(&mut out, &keyword, &names, singleton, in_block);
      continue;
    }
    if let Some(mut decl) = _node_to_decl(&child, src) {
      _apply_section(&mut decl, &current_vis);
      out.push(decl);
    }
  }
  out
}

/// Gives a declaration the visibility of the section it is defined in. A
/// section sets instance methods' visibility, the readers and writers
/// `attr_*` defines included, and only theirs: `def self.x` after a bare
/// `private` stays public unless `private_class_method` says otherwise.
/// After `module_function` a reader is private, with no copy on the module.
fn _apply_section(decl: &mut Declaration, section: &str) {
  let instance_method = matches!(decl.kind, DeclarationKind::Method)
    && decl.native_kind.as_deref() != Some("singleton_method");
  if instance_method {
    _set_visibility(decl, section);
  } else if _is_attr(decl) {
    let vis = match section {
      "module_function" => "private",
      vis => vis,
    };
    _set_visibility(decl, vis);
  }
}

/// The visibility a bare `private` / `protected` / `public` line sets for
/// the methods after it, empty for `public`; a bare `module_function` makes
/// them module functions, as the keyword in front of one definition does.
fn _visibility_scope<'a, D: Doc>(node: &Node<'a, D>) -> Option<String> {
  // `private()` is `private`.
  let word = match _visibility_call(node) {
    Some((keyword, args)) if args.is_empty() => keyword,
    _ if node.kind() == "identifier" => collapse_ws(&node.text()),
    _ => return None,
  };
  match word.trim() {
    "public" => Some(String::new()),
    vis @ ("private" | "protected" | "module_function") => Some(vis.to_string()),
    _ => None,
  }
}

/// The keywords that set one method's visibility, or make it a module
/// function, when called with it.
const VISIBILITY_CALLS: [&str; 6] = [
  "private",
  "protected",
  "public",
  "private_class_method",
  "public_class_method",
  "module_function",
];

/// The keyword a call without a receiver names, when it is one of
/// [`VISIBILITY_CALLS`], and its arguments.
fn _visibility_call<'a, D: Doc>(node: &Node<'a, D>) -> Option<(String, Vec<Node<'a, D>>)> {
  if node.kind() != "call" || node.field("receiver").is_some() {
    return None;
  }
  let keyword = collapse_ws(&node.field("method")?.text())
    .trim()
    .to_string();
  if !VISIBILITY_CALLS.contains(&keyword.as_str()) {
    return None;
  }
  let args = node
    .field("arguments")?
    .children()
    .filter(|c| c.is_named() && c.kind() != "comment")
    .collect();
  Some((keyword, args))
}

/// The definition a visibility keyword is called with, and the keyword:
/// `private def helper ... end` is a call of `private` whose one argument is
/// the method, and `private attr_reader :token` one whose argument is the
/// `attr_*` call.
fn _modified_def<'a, D: Doc>(node: &Node<'a, D>) -> Option<(Node<'a, D>, String)> {
  let (keyword, args) = _visibility_call(node)?;
  match args.as_slice() {
    [def] if matches!(def.kind().as_ref(), "method" | "singleton_method") => {
      Some((def.clone(), keyword))
    }
    [call] if call.kind() == "call" && call.field("receiver").is_none() => {
      let method = collapse_ws(&call.field("method")?.text())
        .trim()
        .to_string();
      ATTR_MACROS
        .contains(&method.as_str())
        .then(|| (call.clone(), keyword))
    }
    _ => None,
  }
}

/// The macros that define a reader, a writer or both.
const ATTR_MACROS: [&str; 3] = ["attr_reader", "attr_writer", "attr_accessor"];

/// Whether `d` is the declaration of an `attr_*` call.
fn _is_attr(d: &Declaration) -> bool {
  d.kind == DeclarationKind::Field
    && d
      .native_kind
      .as_deref()
      .is_some_and(|k| ATTR_MACROS.contains(&k))
}

/// The methods an `attr_*` declaration defines: `attr_reader :a` defines
/// `a`, `attr_writer :a` defines `a=`, `attr_accessor :a` both.
fn _attr_methods(d: &Declaration) -> Vec<String> {
  // `attr_reader(:a)` keeps its parentheses in the name.
  let list = d.name.trim();
  let list = list
    .strip_prefix('(')
    .and_then(|l| l.strip_suffix(')'))
    .unwrap_or(list);
  let names = list
    .split(',')
    .map(|a| _literal_name(a.trim()).to_string())
    .filter(|a| !a.is_empty());
  match d.native_kind.as_deref() {
    Some("attr_reader") => names.collect(),
    Some("attr_writer") => names.map(|a| format!("{a}=")).collect(),
    _ => names.flat_map(|a| [a.clone(), format!("{a}=")]).collect(),
  }
}

/// The name a symbol or string literal spells: `:token`, `'token'` and
/// `"token"` are all `token`.
fn _literal_name(text: &str) -> &str {
  let text = text.trim_start_matches(':');
  ['\'', '"']
    .iter()
    .find_map(|q| text.strip_prefix(*q)?.strip_suffix(*q))
    .unwrap_or(text)
}

/// The method names a visibility keyword is called with (`private :a, :b`,
/// `private 'a'`), and the keyword. `None` unless every argument is a symbol
/// or a string that interpolates nothing.
fn _visibility_of_names<'a, D: Doc>(node: &Node<'a, D>) -> Option<(String, Vec<String>)> {
  let (keyword, args) = _visibility_call(node)?;
  if args.is_empty() {
    return None;
  }
  let names = args
    .iter()
    .map(|a| {
      // `:a`, `'a'` or `:"a"`, with nothing interpolated.
      let literal = matches!(
        a.kind().as_ref(),
        "simple_symbol" | "string" | "delimited_symbol"
      ) && a.children().all(|c| c.kind() != "interpolation");
      literal.then(|| _literal_name(&a.text()).to_string())
    })
    .collect::<Option<Vec<_>>>()?;
  Some((keyword, names))
}

/// Applies `private :a, :b` (or `public :`, `private_class_method :`) to the
/// declarations above it that it names: the methods of the kind it names,
/// instance or class methods (`singleton`), and an `attr_*` whose every
/// method it lists (`:a` and `:a=` for an `attr_accessor :a`), since one
/// declaration stands for all of them, when they are of that kind too
/// (`attr_in_block`: inside `class << self`).
/// A class or constant of that name is not a method, and is left alone.
/// Not tracked, since one declaration stands for several methods: an accessor
/// closed one name at a time (`private :a`, then `private :a=`), and a module
/// function hidden and then shown again by name.
fn _set_visibility_of_names(
  out: &mut [Declaration],
  keyword: &str,
  names: &[String],
  singleton: bool,
  attr_in_block: impl Fn(&Declaration) -> bool,
) {
  for d in out.iter_mut() {
    let named = match d.kind {
      DeclarationKind::Method => {
        // A module function stands for `M.x`, the copy on the module:
        // `private :x` hides the instance method alone, and only
        // `private_class_method :x` hides the copy.
        let on_the_class = d.native_kind.as_deref() == Some("singleton_method")
          || d.signature.starts_with("module_function ");
        names.contains(&d.name) && on_the_class == singleton
      }
      DeclarationKind::Field if _is_attr(d) && attr_in_block(d) == singleton => {
        // One declaration stands for a reader and a writer, and shows the
        // most visible of what it defines: naming one of its methods is
        // enough to open it, and closing it takes all of them.
        let defined = _attr_methods(d);
        let mut named = defined.iter().map(|m| names.contains(m));
        if _openness(keyword) > _openness(&d.visibility) {
          named.any(|n| n)
        } else {
          !defined.is_empty() && named.all(|n| n)
        }
      }
      _ => false,
    };
    if named {
      _set_visibility(d, keyword);
    }
  }
}

/// How visible a method with this visibility is, or with the one this
/// keyword sets.
fn _openness(visibility: &str) -> u8 {
  match visibility {
    "private" | "private_class_method" => 0,
    "protected" => 1,
    _ => 2,
  }
}

/// Gives a method the visibility `keyword` sets, shown in front of its
/// signature as a section's is; a module function is shown as one. An
/// earlier visibility is replaced: `public :helper` after a `private`
/// section makes it public again.
fn _set_visibility(decl: &mut Declaration, keyword: &str) {
  for old in ["private ", "protected ", "module_function "] {
    if let Some(rest) = decl.signature.strip_prefix(old) {
      decl.signature = rest.to_string();
    }
  }
  let (visibility, shown) = match keyword {
    "private" | "private_class_method" => ("private", "private"),
    "protected" => ("protected", "protected"),
    "module_function" => ("", "module_function"),
    _ => ("", ""),
  };
  decl.visibility = visibility.to_string();
  if !shown.is_empty() {
    decl.signature = format!("{shown} {}", decl.signature);
  }
}

/// The declarations of a `class << self` block, as the enclosing class's or
/// module's own (#85). A `def` inside it defines the same method as
/// `def self.name`, so it reads the same in the outline and joins the call
/// graph under the same qualified name; `attr_*` and the rest are read as in
/// any body. `private` / `protected` / `public` set the visibility of the
/// methods that follow, as in a class body. `class << other` opens another
/// object's singleton class, and a `def self.x` inside the block defines a
/// method on the singleton class itself: both are left out, as before.
/// Returned beside the declarations: the `private :x` calls of the block,
/// which reach a `def self.x` above it as well.
fn _singleton_class_decls<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
) -> (Vec<Declaration>, Vec<(String, Vec<String>)>) {
  let mut out = Vec::new();
  let mut named = Vec::new();
  if node.field("value").is_none_or(|v| v.kind() != "self") {
    return (out, named);
  }
  let Some(body) = node.field("body") else {
    return (out, named);
  };
  let mut current_vis = String::new();
  for child in body.children() {
    if !child.is_named() {
      continue;
    }
    if let Some(vis) = _visibility_scope(&child) {
      current_vis = vis;
      continue;
    }
    // `private :x` inside the block names a method of the block's own,
    // which is a class method of the enclosing class. `private_class_method`
    // there names a method of the block's own singleton class, which is
    // none of them.
    if let Some((keyword, names)) = _visibility_of_names(&child) {
      if !keyword.ends_with("_class_method") {
        _set_visibility_of_names(&mut out, &keyword, &names, true, |_| true);
        named.push((keyword, names));
      }
      continue;
    }
    // `private def helper` inside the block: that method's own visibility.
    let (child, keyword) = match _modified_def(&child) {
      Some((def, keyword)) => (def, Some(keyword)),
      None => (child, None),
    };
    // `def self.x` or `def Other.x` inside the block defines a method on
    // another object (the singleton class itself, `Other`), not on the
    // enclosing class: left out, as before.
    if child.kind() == "singleton_method" {
      continue;
    }
    let decl = if child.kind() == "method" {
      _method_to_decl(&child, src).map(|mut d| {
        if let Some(rest) = d.signature.strip_prefix("def ") {
          d.signature = format!("def self.{rest}");
        }
        d.native_kind = Some("singleton_method".to_string());
        _document(&mut d, &child, src);
        d
      })
    } else {
      _node_to_decl(&child, src)
    };
    if let Some(mut decl) = decl {
      if matches!(decl.kind, DeclarationKind::Method) || _is_attr(&decl) {
        _set_visibility(&mut decl, keyword.as_deref().unwrap_or(&current_vis));
      }
      out.push(decl);
    }
  }
  (out, named)
}

fn _method_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  let name = field_text(node, "name").unwrap_or_else(|| "?".to_string());
  let params = _method_params(node, src);

  let sig = format!("def {}({})", name, params.join(", "));
  let calls = _extract_calls(node, src);
  let range = node.range();
  Some(Declaration {
    kind: DeclarationKind::Method,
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
    native_kind: Some("method".to_string()),
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls,
  })
}

fn _singleton_method_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  let name = field_text(node, "name").unwrap_or_else(|| "?".to_string());
  let object = node
    .field("object")
    .map(|o| collapse_ws(&o.text()).trim().to_string())
    .unwrap_or_else(|| "?".to_string());
  let params = _method_params(node, src);

  let sig = format!("def {}.{}({})", object, name, params.join(", "));
  let calls = _extract_calls(node, src);
  let range = node.range();
  Some(Declaration {
    kind: DeclarationKind::Method,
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
    native_kind: Some("singleton_method".to_string()),
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls,
  })
}

fn _call_to_decl<'a, D: Doc>(node: &Node<'a, D>, _src: &[u8]) -> Option<Declaration> {
  // Handle operator definitions like `define_method :+` or Rails associations
  let method = node
    .field("method")
    .map(|m| collapse_ws(&m.text()).trim().to_string())
    .unwrap_or_default();

  // attr_reader / attr_writer / attr_accessor — Ruby's idiomatic field
  // declaration. Surface as a single Field whose name lists every accessor.
  if matches!(
    method.as_str(),
    "attr_reader" | "attr_writer" | "attr_accessor"
  ) {
    let args = node
      .field("arguments")
      .map(|a| {
        // A comment after a name is none of the names.
        let start = a.range().start;
        let mut text = a.text().into_owned();
        for c in a.children().filter(|c| c.kind() == "comment") {
          let range = c.range();
          let blank = " ".repeat(range.len());
          text.replace_range(range.start - start..range.end - start, &blank);
        }
        collapse_ws(&text).trim().to_string()
      })
      .unwrap_or_default();
    let sig = format!("{} {}", method, args);
    let range = node.range();
    return Some(Declaration {
      kind: DeclarationKind::Field,
      name: args,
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
      native_kind: Some(method),
      modifiers: Vec::new(),
      deprecated: false,
      children: Vec::new(),
      calls: Vec::new(),
    });
  }

  // Check for Rails association macros (has_many, belongs_to, etc.)
  let rails_associations = [
    "has_many",
    "belongs_to",
    "has_one",
    "has_and_belongs_to_many",
  ];
  if rails_associations.contains(&method.as_str()) {
    let args = node
      .field("arguments")
      .map(|a| code_text(&a))
      .unwrap_or_default();
    let sig = format!("{} {}", method, args);
    let range = node.range();
    return Some(Declaration {
      kind: DeclarationKind::Field,
      name: args,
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
      native_kind: Some("association".to_string()),
      modifiers: Vec::new(),
      deprecated: false,
      children: Vec::new(),
      calls: Vec::new(),
    });
  }

  None
}

fn _assignment_to_decl<'a, D: Doc>(node: &Node<'a, D>, _src: &[u8]) -> Option<Declaration> {
  let left = node.field("left")?;
  if left.kind() != "identifier" && left.kind() != "instance_variable" {
    return None;
  }
  let name = collapse_ws(&left.text()).trim().to_string();
  let sig = format!("{} = ...", name);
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
    native_kind: Some("assignment".to_string()),
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls: Vec::new(),
  })
}

fn _constant_to_decl<'a, D: Doc>(node: &Node<'a, D>, _src: &[u8]) -> Option<Declaration> {
  let left = node.field("left")?;
  let name = collapse_ws(&left.text()).trim().to_string();
  let sig = format!("{} = ...", name);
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
    native_kind: Some("constant".to_string()),
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls: Vec::new(),
  })
}

fn _module_name<'a, D: Doc>(node: &Node<'a, D>, _src: &[u8]) -> Option<String> {
  // Module name can be a constant or a scoped constant (e.g., Foo::Bar)
  let name_field = node.field("name")?;
  Some(collapse_ws(&name_field.text()).trim().to_string())
}

fn _method_params<'a, D: Doc>(node: &Node<'a, D>, _src: &[u8]) -> Vec<String> {
  let mut params = Vec::new();
  let param_list = node.field("parameters");
  if let Some(pl) = param_list {
    for child in pl.children() {
      if child.is_named() && child.kind() != "comment" {
        let text = code_text(&child);
        if !text.is_empty() {
          params.push(text);
        }
      }
    }
  }
  params
}

// ---------------------------------------------------------------------------
// Call-site extraction
// ---------------------------------------------------------------------------

fn _extract_calls<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Vec<CallSite> {
  let mut out = Vec::new();
  for part in super::base::calling_parts(node, node.field("body"), "method_parameters") {
    _walk_calls_in_body(&part, src, &mut out);
  }
  out
}

/// Every call below `node`. A block, a lambda (#88) and a nested `def` (#330) are
/// no declarations of their own, so their calls are the enclosing method's.
fn _walk_calls_in_body<'a, D: Doc>(node: &Node<'a, D>, src: &[u8], out: &mut Vec<CallSite>) {
  let mut around = super::base::Around::default();
  // Where the last class in the body ends.
  let mut class = 0;
  crate::adapters::base::walk_preorder(node, |node| {
    around.reach(node);
    let kind = node.kind();
    let kind: &str = kind.as_ref();
    let at = node.range();
    let is_class = matches!(kind, "class" | "module" | "singleton_class") || _is_class_block(node);
    if is_class || matches!(kind, "do_block" | "block") {
      // A `def` in the block of `describe` is a method of no class here either.
      let methods = _method_names(node);
      if is_class || !methods.is_empty() {
        around.enter(node, Some(("self", Rc::new(methods))));
      }
    }
    if is_class {
      class = class.max(at.end);
    }
    if kind != "call" {
      return true;
    }
    let mut settle = |call: Option<CallSite>| {
      let Some(mut cs) = call else {
        return;
      };
      if cs.receiver.is_none() && at.start < class {
        cs.receiver = Some("self".to_string());
      }
      out.extend(around.settle(cs, true));
    };
    // The setter a write runs: `Conf.level = 3` runs `level=`, not the
    // getter (#87), and `Factory.new = x` runs `new=`, not a construction.
    let setter = || {
      _call_site_from_call_ruby(node, src, true).map(|cs| CallSite {
        name: format!("{}=", cs.name),
        ..cs
      })
    };
    match _attribute_write(node) {
      None => settle(_call_site_from_call_ruby(node, src, false)),
      Some(AttributeWrite::Set) => settle(setter()),
      // `Conf.level += 1` reads through the getter, then writes through
      // the setter; the read keeps its own reading, so
      // `Factory.new ||= x` still constructs a `Factory`.
      Some(AttributeWrite::Update) => {
        settle(_call_site_from_call_ruby(node, src, false));
        settle(setter());
      }
    }
    true
  });
}

/// Whether the block `node` is the body of a class: `Class.new do … end`.
fn _is_class_block<'a, D: Doc>(node: &Node<'a, D>) -> bool {
  let call = node.parent().filter(|p| p.kind() == "call");
  let Some(call) = call.filter(|_| matches!(node.kind().as_ref(), "do_block" | "block")) else {
    return false;
  };
  let class = field_text(&call, "receiver").unwrap_or_default();
  let method = field_text(&call, "method").unwrap_or_default();
  matches!(
    (class.trim_start_matches("::"), method.as_str()),
    ("Class" | "Module" | "Struct", "new") | ("Data", "define")
  )
}

/// The names of the methods that stand directly in `block`.
fn _method_names<'a, D: Doc>(block: &Node<'a, D>) -> HashSet<String> {
  let body = block.field("body");
  let members = body.iter().flat_map(|b| b.children());
  let methods = members.filter(|m| m.kind() == "method");
  methods.filter_map(|m| field_text(&m, "name")).collect()
}

/// How an attribute call is written to, if it is the target of an
/// assignment rather than a read.
enum AttributeWrite {
  /// `a.b = x`, or one target of a multiple assignment (`a.b, c.d = x, y`).
  Set,
  /// `a.b += x`, `a.b ||= x`: a read, then a write.
  Update,
}

fn _attribute_write<'a, D: Doc>(node: &Node<'a, D>) -> Option<AttributeWrite> {
  let parent = node.parent()?;
  let is_left = || {
    parent
      .field("left")
      .is_some_and(|left| left.range() == node.range())
  };
  match parent.kind().as_ref() {
    "assignment" if is_left() => Some(AttributeWrite::Set),
    "operator_assignment" if is_left() => Some(AttributeWrite::Update),
    // One target of a multiple assignment, including a nested
    // `(a.b, x), y = …` and a splat `*a.b = …`.
    "left_assignment_list" | "destructured_left_assignment" | "rest_assignment" => {
      Some(AttributeWrite::Set)
    }
    _ => None,
  }
}

/// `write`: the call is an attribute write, so `Factory.new = x` names the
/// setter `new=`, not a construction of `Factory`.
fn _call_site_from_call_ruby<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  write: bool,
) -> Option<CallSite> {
  let receiver_node = node.field("receiver");
  let name = match node.field("method") {
    Some(method_node) => {
      let name_raw = String::from_utf8_lossy(&src[method_node.range()]).to_string();
      collapse_ws(&name_raw).trim().to_string()
    }
    // `Job.(1)` is Ruby's shorthand for `Job.call(1)`: a call with a
    // receiver and no method name (#89).
    None if receiver_node.is_some() => "call".to_string(),
    None => return None,
  };
  if name.is_empty() {
    return None;
  }

  // A constant path may span lines (`Foo::\n  Bar`); its name has no spaces.
  let receiver_text = receiver_node.as_ref().map(|r| {
    let text = collapse_ws(&String::from_utf8_lossy(&src[r.range()]));
    if _is_constant_path_ruby(r) {
      text.split_whitespace().collect()
    } else {
      text
    }
  });

  // Ruby idiom: `Foo.new(...)` is a constructor call. Classify as Construct
  // so callers/callees renderers can distinguish it from regular invocations
  // (mirrors the Construct edges produced by C++/C#/TS `new` expressions).
  let kind = if name == "new" && !write {
    if let Some(rcv) = &receiver_text {
      if !rcv.is_empty() && _looks_like_constant_ruby(rcv) {
        CallKind::Construct
      } else {
        CallKind::Call
      }
    } else {
      CallKind::Call
    }
  } else {
    CallKind::Call
  };

  let (final_name, final_receiver) = if matches!(kind, CallKind::Construct) {
    // For `Foo.new`, the interesting target is `Foo` (the class), not the
    // generic `new` method. Mirror C++ `new Foo()` which records the type.
    (
      receiver_text
        .as_ref()
        .map(|r| _last_const_segment_ruby(r))
        .unwrap_or_else(|| name.clone()),
      None,
    )
  } else {
    (name, receiver_text)
  };

  // A CamelCase constant path names a class or module. An all-caps one
  // may hold a value (`ENV`, `DEFAULT_PARSER`), so it gets no such claim.
  let receiver_scope = match (&receiver_node, final_receiver.as_deref()) {
    (Some(node), Some(text))
      if _is_constant_path_ruby(node)
        && _last_const_segment_ruby(text).contains(|c: char| c.is_ascii_lowercase()) =>
    {
      if text.starts_with("::") {
        ReceiverScope::Absolute
      } else {
        ReceiverScope::Lexical
      }
    }
    _ => ReceiverScope::None,
  };

  let line = node.start_pos().line() as u32 + 1;
  Some(CallSite {
    name: final_name,
    receiver: crate::core::bounded_receiver(final_receiver),
    line,
    kind,
    receiver_scope,
    imports: Vec::new(),
    arity: None,
    path_root: None,
    receiver_type: None,
    through_path: false,
    receiver_local: false,
    path_in_project: false,
  })
}

/// `Foo`, `Foo::Bar` or `::Foo`: a constant path, as opposed to a method
/// call such as `Foo::bar`.
fn _is_constant_path_ruby<'a, D: Doc>(node: &Node<'a, D>) -> bool {
  match node.kind().as_ref() {
    "constant" => true,
    "scope_resolution" => {
      let name_is_constant = node
        .field("name")
        .is_some_and(|n| n.kind().as_ref() == "constant");
      name_is_constant
        && node
          .field("scope")
          .is_none_or(|s| _is_constant_path_ruby(&s))
    }
    _ => false,
  }
}

fn _looks_like_constant_ruby(text: &str) -> bool {
  text
    .chars()
    .next()
    .map(|c| c.is_ascii_uppercase())
    .unwrap_or(false)
}

fn _last_const_segment_ruby(text: &str) -> String {
  text.rsplit("::").next().unwrap_or(text).trim().to_string()
}
