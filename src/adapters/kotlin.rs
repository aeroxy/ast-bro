use super::base::{
  collapse_ws, document, field_text, is_block_doc, without_comments, LanguageAdapter,
};
use crate::core::{CallKind, CallSite, Declaration, DeclarationKind, ParseResult, ReceiverScope};
use ast_grep_core::tree_sitter::StrDoc;
use ast_grep_core::{AstGrep, Doc, Node};
use ast_grep_language::SupportLang;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::Path;
use std::rc::Rc;

pub struct KotlinAdapter;

impl LanguageAdapter for KotlinAdapter {
  fn language_name(&self) -> &'static str {
    "kotlin"
  }

  fn parse<'a, D: Doc>(&self, path: &Path, source: &[u8], root: Node<'a, D>) -> ParseResult {
    let mut decls = Vec::new();
    _walk_top(&root, source, &mut decls);
    let calls = super::base::loose_calls(&root, &decls, |part, calls| {
      _walk_calls_in_body(part, source, calls)
    });
    let mut self_types = _extensions(&root);
    _restore_heads(&root, source, &mut decls, &mut self_types);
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
      self_types,
      calls,
    }
  }
}

/// What starts a declaration, and is never a name.
const KEYWORDS: [&str; 7] = [
  "class",
  "fun",
  "interface",
  "object",
  "typealias",
  "val",
  "var",
];

const MODIFIERS: [&str; 24] = [
  "abstract",
  "actual",
  "annotation",
  "companion",
  "const",
  "data",
  "enum",
  "expect",
  "external",
  "final",
  "infix",
  "inline",
  "inner",
  "internal",
  "lateinit",
  "open",
  "operator",
  "override",
  "private",
  "protected",
  "public",
  "sealed",
  "suspend",
  "value",
];

/// Those that say how the grammar has to read what follows, as an `enum` has entries.
const STRUCTURAL: [&str; 4] = ["annotation", "companion", "data", "enum"];

/// Where the modifiers that end at the end of `text` start, if it ends with any. A line above
/// has nothing else but annotations, and is no comment and no end of `val x = value`.
fn _modifiers_start(text: &str) -> Option<usize> {
  let (mut start, mut rest) = (None, text);
  loop {
    let head = rest.trim_ascii_end();
    let at = head.trim_end_matches(_is_word).len();
    // `@file:internal`, `a.data`
    let is_part = head[..at].ends_with(['@', '.', ':']);
    if head.len() == rest.len() || is_part || !MODIFIERS.contains(&&head[at..]) {
      return start;
    }
    if rest[head.len()..].contains('\n') {
      let line = head.rfind('\n').map_or(0, |end| end + 1);
      let is_whole = line + _head(&rest[line..]).2 >= head.len() && !head[line..].contains("//");
      let above = rest[..line].trim_ascii_end();
      let is_open = above.ends_with(['=', '(', ',', '.', '+', '-', '*', '/', ':', '&', '|'])
        || above.ends_with("->");
      if !is_whole || is_open && !above.ends_with("*/") {
        return start;
      }
    }
    (start, rest) = (Some(at), &rest[..at]);
  }
}

fn _is_word(c: char) -> bool {
  c.is_ascii_alphanumeric() || c == '_'
}

/// The syntax tree of the file `source`, parsed again where the grammar misreads it. `None`
/// where a parse gave up.
pub(crate) fn tree(source: &str) -> Option<AstGrep<StrDoc<SupportLang>>> {
  let mut ast = crate::parse::ast_grep(SupportLang::Kotlin, source)?;
  // One without an error is one of an `object`, or a statement of the file.
  let is_deep = ast.root().get_inner_node().has_error() || source.contains("object");
  let mut text = source.to_string();
  // One round brings out the next in few files.
  for _ in 0..4 {
    let Some(again) = _reworded(&ast.root(), &text, is_deep) else {
      break;
    };
    let tree = crate::parse::ast_grep(SupportLang::Kotlin, &again)?;
    (ast, text) = (tree, again);
  }
  Some(ast)
}

/// `text`, which parsed as `root`, with what the grammar misreads changed, in place, to what
/// it reads right, or `None` if there is nothing of it.
///
/// - Some declarations read as a call with functions called `public` and `class`, with no
///   error: an annotated `public class A { … }` that holds a `public companion object { … }`.
///   Each shows by a keyword that reads as a name. The modifiers before it are blanked, or
///   else the annotations.
/// - `data object A { … }` at the top of a file, or `object A` with no body, does so with what
///   follows, and the `object` reads as a value. Where there is nothing else to change, it
///   turns into a `class`, which is never one.
/// - A body on one line lacks the end of its last member: `object A { val b = 1 }` reads as
///   a call, and `interface A { fun b() }` as an error. Each `}` in there gets a `;`.
fn _reworded<D: Doc>(root: &Node<'_, D>, text: &str, is_deep: bool) -> Option<String> {
  let (mut keywords, mut annotations, mut ends) = (Vec::new(), Vec::new(), Vec::new());
  let mut objects = Vec::new();
  // The end of the last line that is misread.
  let mut until = 0;
  crate::adapters::base::walk_preorder(root, |n| {
    let (kind, range) = (n.kind(), n.range());
    // `object` and `data object`, with none of what an object as a value has.
    let bare_object = |n: &Node<'_, D>| {
      let is_object = n.kind() == "object_literal" && text[n.range()].ends_with("object");
      is_object.then(|| n.range().end - "object".len())
    };
    match kind.as_ref() {
      "annotation" => annotations.push(range.clone()),
      "simple_identifier" if KEYWORDS.contains(&&text[range.clone()]) => keywords.push(range.start),
      "object_literal" => objects.extend(bare_object(n)),
      "}" if range.end <= until && text[..range.start].ends_with([' ', '\t']) => {
        let is_empty = text[..range.start].trim_ascii_end().ends_with('{');
        ends.extend((!is_empty).then_some(range.start - 1));
      }
      _ => {}
    }
    let is_value = |n: &Node<'_, D>| n.children().any(|c| c.kind() == "class_body");
    let is_misread = match kind.as_ref() {
      "ERROR" => true,
      "class_body" | "enum_class_body" => n.children().any(|c| c.is_error()),
      "infix_expression" | "call_expression" => n
        .child(0)
        .is_some_and(|c| c.kind() == "object_literal" && !is_value(&c)),
      _ => false,
    };
    if is_misread && n.start_pos().line() == n.end_pos().line() {
      until = until.max(range.end);
    }
    is_deep || !kind.ends_with("_declaration") && kind != "import_list"
  });
  let blanked = keywords.iter().chain(&objects).filter_map(|at| {
    let first = _modifiers_start(&text[..*at]).unwrap_or(*at);
    let mut kept = text[first..*at].split_ascii_whitespace();
    let is_object = text[*at..].starts_with("object");
    let kept = kept.find(|word| STRUCTURAL.contains(word) && !(is_object && *word == "data"));
    let kept = kept.and_then(|word| text[first..*at].find(word));
    let end = kept.map_or(*at, |n| first + n);
    if first < end {
      return Some(first..end);
    }
    let is_behind = |from: usize, a: &Range<usize>| {
      a.end <= from && text[a.end..from].bytes().all(|b| b.is_ascii_whitespace())
    };
    let mut from = first;
    loop {
      // One can hold others.
      let before = annotations.partition_point(|a| a.start < from);
      let mut before = annotations[..before].iter().rev().take(8);
      match before.find(|a| is_behind(from, a)) {
        Some(a) => from = a.start,
        None => break,
      }
    }
    (from < first).then_some(from..first)
  });
  let blanked: Vec<_> = blanked.collect();
  let is_last = blanked.is_empty() && ends.is_empty();
  if is_last && objects.is_empty() {
    return None;
  }
  let mut text = super::cpp_macros::blank(text, blanked);
  for end in ends {
    text.replace_range(end..end + 1, ";");
  }
  for at in objects.into_iter().filter(|_| is_last) {
    text.replace_range(at..at + "object".len(), "class ");
  }
  Some(text)
}

/// Gives each of `decls` the modifiers and the annotations back that [`_reworded`] took from
/// the text that parsed as `root`, and the `extensions` their place.
fn _restore_heads<D: Doc>(
  root: &Node<'_, D>,
  source: &[u8],
  decls: &mut [Declaration],
  extensions: &mut [(usize, Vec<String>)],
) {
  // The root starts at the first token, and only blanks stand before it.
  let (parsed, first) = (root.text(), root.range().start);
  let bom = source.len() - source.strip_prefix(b"\xef\xbb\xbf").unwrap_or(source).len();
  let is_whole = source[bom.min(first)..first].trim_ascii().is_empty();
  let source = String::from_utf8_lossy(source);
  if is_whole && source.get(first..) == Some(&*parsed) {
    return;
  }
  let mut moved = HashMap::new();
  let mut rest: Vec<&mut Declaration> = decls.iter_mut().collect();
  while let Some(d) = rest.pop() {
    let (at, text) = (d.start_byte, &*source);
    // The blanks in front of it.
    let before = parsed[..at - first].trim_ascii_end().len();
    let before = if before == 0 {
      bom.min(first)
    } else {
      first + before
    };
    let start = at - text[before..at].trim_ascii_start().len();
    let (annotations, modifiers, head) = _head(&text[start..]);
    let taken = at..(start + head).max(at);
    if start < at || text[taken.clone()] != parsed[taken.start - first..taken.end - first] {
      let (.., own) = _head(&d.signature);
      let words = modifiers.iter().map(String::as_str);
      let words: Vec<_> = words.chain([d.signature[own..].trim_start()]).collect();
      let limits = ["internal", "private", "protected"];
      let visibility = modifiers
        .iter()
        .find(|word| limits.contains(&word.as_str()));
      d.visibility = visibility.map_or("public", String::as_str).to_string();
      d.signature = words.join(" ");
      d.attrs = annotations;
      d.start_line -= text[start..at].matches('\n').count();
      d.doc_start_byte = d.doc_start_byte.min(start);
      d.start_byte = start;
      _document(d, start, text.as_bytes());
      moved.insert(at, start);
    }
    rest.extend(&mut d.children);
  }
  for (start, _) in extensions {
    *start = moved.get(start).copied().unwrap_or(*start);
  }
}

/// Gives `decl`, which starts at the byte `start`, the doc comment right above it where the
/// tree has none: the grammar loses one in the line below a `}`.
fn _document(decl: &mut Declaration, start: usize, src: &[u8]) {
  let above = src[..start].trim_ascii_end();
  if !decl.docs.is_empty() || !above.ends_with(b"*/") {
    return;
  }
  let Some(from) = _comment_start(above) else {
    return;
  };
  let doc = String::from_utf8_lossy(&above[from..]);
  let is_near = src[above.len()..start]
    .iter()
    .filter(|b| **b == b'\n')
    .count()
    < 2;
  let line = above[..from]
    .rsplit(|b| *b == b'\n')
    .next()
    .unwrap_or_default();
  let line = line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(line);
  if is_near && is_block_doc(&doc) && line.trim_ascii().is_empty() {
    decl.docs = vec![doc.into_owned()];
    decl.doc_start_byte = from;
  }
}

/// Where the `/* … */` at the end of `text` starts. They can be nested.
fn _comment_start(text: &[u8]) -> Option<usize> {
  let (mut depth, mut at) = (0, text.len());
  while at >= 2 {
    match &text[at - 2..at] {
      b"*/" => (depth, at) = (depth + 1, at - 2),
      b"/*" => (depth, at) = (depth - 1, at - 2),
      _ => at -= 1,
    }
    if depth == 0 {
      return Some(at);
    }
  }
  None
}

/// The annotations and the modifiers that `text` starts with, and how far they reach.
fn _head(text: &str) -> (Vec<String>, Vec<String>, usize) {
  let (mut annotations, mut modifiers, mut rest) = (Vec::new(), Vec::new(), text);
  loop {
    let here = rest.trim_ascii_start();
    if let Some(behind) = _past_comment(here) {
      rest = behind;
      continue;
    }
    let behind = match _past_annotation(here) {
      Some(behind) => behind,
      None => here.trim_start_matches(_is_word),
    };
    let word = &here[..here.len() - behind.len()];
    if word.starts_with('@') {
      annotations.push(collapse_ws(word));
    } else if MODIFIERS.contains(&word) && behind.starts_with(|c: char| c.is_ascii_whitespace()) {
      modifiers.push(word.to_string());
    } else {
      return (annotations, modifiers, text.len() - rest.len());
    }
    rest = behind;
  }
}

/// Where each extension (`fun Foo.bar()`, `val Foo.x`) starts, with the type it is
/// one of; see `ParseResult::self_types`.
fn _extensions<'a, D: Doc>(root: &Node<'a, D>) -> Vec<(usize, Vec<String>)> {
  let mut out = Vec::new();
  crate::adapters::base::walk_preorder(root, |n| {
    let kind = n.kind();
    if matches!(
      kind.as_ref(),
      "function_declaration" | "property_declaration"
    ) {
      let parts: Vec<_> = n.children().collect();
      let ty = parts.windows(2).find(|two| two[1].kind() == ".");
      let ty = ty.map(|two| two[0].text().trim_end_matches('?').to_string());
      out.extend(ty.map(|ty| (n.range().start, vec![ty])));
    }
    kind != "function_body"
  });
  out
}

fn _walk_top<'a, D: Doc>(node: &Node<'a, D>, src: &[u8], out: &mut Vec<Declaration>) {
  let children: Vec<_> = node.children().collect();
  let header = children.iter().position(|c| c.kind() == "package_header");
  let below = children.iter().skip(header.map_or(0, |at| at + 1));
  let decls = _declarations(below, src, None);
  let Some(header) = header else {
    out.extend(decls);
    return;
  };
  let mut ns = _package_to_decl(&children[header], src);
  if let Some(last) = decls.last() {
    ns.end_line = last.end_line;
    ns.end_byte = last.end_byte;
  }
  ns.children = decls;
  out.push(ns);
}

/// The declarations among `nodes`, those of a file, or of a type of the kind
/// `parent_kind`.
fn _declarations<'n, 'a: 'n, D: Doc + 'n>(
  nodes: impl Iterator<Item = &'n Node<'a, D>>,
  src: &[u8],
  parent_kind: Option<&str>,
) -> Vec<Declaration> {
  let mut out: Vec<Declaration> = Vec::new();
  // Whether an accessor that comes next can be the last declaration's: nothing but
  // an annotation or a `where` stands behind that property.
  let mut open = false;
  for node in nodes.filter(|n| n.is_named() && !n.kind().ends_with("comment")) {
    let kind = node.kind();
    if _is_accessor(&kind) {
      // No statement stands in a type's body.
      let is_its = |d: &&mut Declaration| {
        parent_kind.is_some() || !_may_be_call(node) || _is_under(d, node, src)
      };
      let property = out.last_mut().filter(|_| open).filter(is_its);
      open = property.is_some();
      if let Some(property) = property {
        _add_accessor(property, node, src);
      }
      continue;
    }
    let is_decl = parent_kind.is_some() || _is_top_decl(&kind);
    let decl = is_decl.then(|| _decl_from_node(node, src, parent_kind));
    let decl = decl.flatten();
    let is_part = || {
      let text = node.text();
      text.starts_with('@') || text.split_whitespace().next() == Some("where")
    };
    open = match decl {
      Some(_) => kind == "property_declaration",
      None => open && is_part(),
    };
    out.extend(decl);
  }
  out
}

/// Whether the accessor `node` can be a script's call `set(x) { … }`, which the grammar
/// reads as one. `get() = 1` is none.
fn _may_be_call<D: Doc>(node: &Node<D>) -> bool {
  let is_block = |c: Node<D>| c.kind() == "function_body" && c.text().starts_with('{');
  node.children().any(is_block)
}

/// Whether the accessor `node` stands right below the property `d`, or further down
/// and indented. The grammar has one on a line of its own behind its property, and
/// not in it (#286).
fn _is_under<'a, D: Doc>(d: &Declaration, node: &Node<'a, D>, src: &[u8]) -> bool {
  let indent = |at: usize| {
    let line = src[..at].iter().rposition(|&b| b == b'\n');
    let line = &src[line.map_or(0, |n| n + 1)..];
    line.iter().take_while(|b| b.is_ascii_whitespace()).count()
  };
  let line = node.start_pos().line() + 1;
  line <= d.end_line + 1 || indent(node.range().start) > indent(d.start_byte)
}

fn _is_accessor(kind: &str) -> bool {
  matches!(kind, "getter" | "setter")
}

fn _add_accessor<'a, D: Doc>(property: &mut Declaration, node: &Node<'a, D>, src: &[u8]) {
  property.kind = DeclarationKind::Property;
  property.end_line = node.end_pos().line() + 1;
  property.end_byte = node.range().end;
  for part in node.children() {
    _walk_calls_in_body(&part, src, &mut property.calls);
  }
}

fn _is_top_decl(kind: &str) -> bool {
  matches!(
    kind,
    "class_declaration"
      | "object_declaration"
      | "function_declaration"
      | "property_declaration"
      | "type_alias"
  )
}

fn _package_to_decl<'a, D: Doc>(node: &Node<'a, D>, _src: &[u8]) -> Declaration {
  let mut name_node = None;
  for c in node.children() {
    if c.kind() == "qualified_identifier" || c.kind() == "identifier" {
      name_node = Some(c);
      break;
    }
  }
  let name = name_node
    .map(|n| collapse_ws(&n.text()))
    .unwrap_or_default();

  let signature = if name.is_empty() {
    "package".to_string()
  } else {
    format!("package {}", name)
  };
  let range = node.range();
  Declaration {
    kind: DeclarationKind::Namespace,
    name: name.clone(),
    signature,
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
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls: Vec::new(),
  }
}

fn _decl_from_node<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  parent_kind: Option<&str>,
) -> Option<Declaration> {
  let mut decl = match node.kind().as_ref() {
    "class_declaration" => Some(_type_to_decl(node, src, parent_kind)),
    "object_declaration" => Some(_object_to_decl(node, src, parent_kind)),
    "companion_object" => Some(_companion_to_decl(node, src, parent_kind)),
    "function_declaration" => Some(_function_to_decl(node, src, parent_kind)),
    "property_declaration" => _property_to_decl(node, src, parent_kind),
    "secondary_constructor" => Some(_secondary_ctor_to_decl(node, src, parent_kind)),
    "type_alias" => _type_alias_to_decl(node, src),
    "enum_entry" => _enum_entry_to_decl(node, src),
    _ => None,
  }?;
  document(&mut decl, node, src, is_block_doc);
  _document(&mut decl, node.range().start, src);
  Some(decl)
}

fn _type_to_decl<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  _parent_kind: Option<&str>,
) -> Declaration {
  let kind = _class_decl_kind(node);
  let name = _decl_name(node);
  let bases = _delegation_bases(node, src);
  let attrs = _annotations(node, src);
  let visibility = _visibility(node);
  let signature = _type_signature(node, src);

  let mut children = _primary_ctor_fields(node, src);
  children.extend(_collect_type_children(node, src, kind.as_str()));
  let calls = _type_calls(node, src, &children);

  let range = node.range();
  Declaration {
    kind,
    name,
    signature,
    bases,
    attrs,
    docs: Vec::new(),
    docs_inside: false,
    group: None,
    visibility,
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: range.start,
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children,
    calls,
  }
}

fn _object_to_decl<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  _parent_kind: Option<&str>,
) -> Declaration {
  let name = _decl_name(node);
  let bases = _delegation_bases(node, src);
  let attrs = _annotations(node, src);
  let visibility = _visibility(node);
  let signature = _type_signature(node, src);

  let children = _collect_type_children(node, src, DeclarationKind::Class.as_str());
  let calls = _type_calls(node, src, &children);

  let range = node.range();
  Declaration {
    kind: DeclarationKind::Class,
    name,
    signature,
    bases,
    attrs,
    docs: Vec::new(),
    docs_inside: false,
    group: None,
    visibility,
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: range.start,
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children,
    calls,
  }
}

fn _companion_to_decl<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  _parent_kind: Option<&str>,
) -> Declaration {
  let name = _decl_name_or(node, "Companion");
  let bases = _delegation_bases(node, src);
  let attrs = _annotations(node, src);
  let visibility = _visibility(node);
  let signature = _type_signature(node, src);

  let children = _collect_type_children(node, src, DeclarationKind::Class.as_str());
  let calls = _type_calls(node, src, &children);

  let range = node.range();
  Declaration {
    kind: DeclarationKind::Class,
    name,
    signature,
    bases,
    attrs,
    docs: Vec::new(),
    docs_inside: false,
    group: None,
    visibility,
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: range.start,
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children,
    calls,
  }
}

fn _class_decl_kind<'a, D: Doc>(node: &Node<'a, D>) -> DeclarationKind {
  for c in node.children() {
    if c.kind() == "interface" {
      return DeclarationKind::Interface;
    }
    if c.kind() == "enum" {
      return DeclarationKind::Enum;
    }
    if c.kind() == "class" {
      break;
    }
  }
  if let Some(mods) = _modifiers_node(node) {
    for m in mods.children() {
      if m.kind() == "class_modifier" {
        let token = m.text().trim().to_string();
        if token == "data" {
          return DeclarationKind::Record;
        }
        if token == "annotation" {
          return DeclarationKind::Interface;
        }
      }
    }
  }
  DeclarationKind::Class
}

fn _type_body<'a, D: Doc>(node: &Node<'a, D>) -> Option<Node<'a, D>> {
  node
    .children()
    .find(|c| c.kind() == "class_body" || c.kind() == "enum_class_body")
}

fn _collect_type_children<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  kind: &str,
) -> Vec<Declaration> {
  let body = _type_body(node);
  let children: Vec<_> = body.iter().flat_map(|b| b.children()).collect();
  _declarations(children.iter(), src, Some(kind))
}

fn _primary_ctor_fields<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Vec<Declaration> {
  let mut out = Vec::new();
  let pc = node.children().find(|c| c.kind() == "primary_constructor");
  if let Some(pc_node) = pc {
    // The grammar ast-bro bundles puts each `class_parameter` straight
    // under `primary_constructor`; another wraps them in `class_parameters`.
    let params = pc_node.children().flat_map(|c| {
      if c.kind() == "class_parameters" {
        c.children().collect::<Vec<_>>()
      } else {
        vec![c]
      }
    });
    for cp in params {
      if cp.kind() == "class_parameter" {
        if let Some(decl) = _class_parameter_to_field(&cp, src) {
          out.push(decl);
        }
      }
    }
  }
  out
}

fn _class_parameter_to_field<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  // `val` or `var` makes the parameter a property, written straight under
  // the parameter or, in the bundled grammar, in a `binding_pattern_kind`.
  let is_prop = node
    .children()
    .any(|c| matches!(c.kind().as_ref(), "val" | "var" | "binding_pattern_kind"));
  if !is_prop {
    return None;
  }

  let name_node = node
    .children()
    .find(|c| matches!(c.kind().as_ref(), "identifier" | "simple_identifier"))?;
  let name = name_node.text().into_owned();
  let attrs = _annotations(node, src);
  let sig = collapse_ws(&_strip_leading_annotations(&without_comments(
    node,
    node.range(),
    src,
  )));
  // The default value is evaluated when the constructor runs, as the
  // property's (#181).
  let mut calls = Vec::new();
  _walk_calls_in_body(node, src, &mut calls);
  let mut around = node.ancestors();
  let constructor = around.find(|a| a.kind() == "primary_constructor");
  super::base::mark_header(&mut calls);
  if let Some(class) = constructor.and_then(|c| c.parent()) {
    _mark_constructor_names(&class, &mut calls);
  }

  let range = node.range();
  let mut decl = Declaration {
    kind: DeclarationKind::Field,
    name,
    signature: sig,
    bases: Vec::new(),
    attrs,
    docs: Vec::new(),
    docs_inside: false,
    group: None,
    visibility: _visibility(node),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: range.start,
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls,
  };
  document(&mut decl, node, src, is_block_doc);
  _document(&mut decl, node.range().start, src);
  Some(decl)
}

fn _function_to_decl<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  parent_kind: Option<&str>,
) -> Declaration {
  let kind = if parent_kind.is_some() {
    DeclarationKind::Method
  } else {
    DeclarationKind::Function
  };
  let name = _decl_name(node);
  let attrs = _annotations(node, src);
  let visibility = _visibility(node);
  let signature = _callable_signature(node, src);
  let calls = _extract_calls(node, src);

  let range = node.range();
  Declaration {
    kind,
    name,
    signature,
    bases: Vec::new(),
    attrs,
    docs: Vec::new(),
    docs_inside: false,
    group: None,
    visibility,
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: range.start,
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls,
  }
}

fn _secondary_ctor_to_decl<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  _parent_kind: Option<&str>,
) -> Declaration {
  let attrs = _annotations(node, src);
  let visibility = _visibility(node);
  let signature = _callable_signature(node, src);
  let calls = _extract_calls(node, src);

  let range = node.range();
  Declaration {
    kind: DeclarationKind::Constructor,
    name: "constructor".to_string(),
    signature,
    bases: Vec::new(),
    attrs,
    docs: Vec::new(),
    docs_inside: false,
    group: None,
    visibility,
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: range.start,
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls,
  }
}

fn _property_to_decl<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  _parent_kind: Option<&str>,
) -> Option<Declaration> {
  let name = _property_name(node)?;
  let kind = if node.children().any(|c| _is_accessor(&c.kind())) {
    DeclarationKind::Property
  } else {
    DeclarationKind::Field
  };
  let attrs = _annotations(node, src);
  let visibility = _visibility(node);
  let signature = _property_signature(node, src);
  let calls = _property_calls(node, src);

  let range = node.range();
  Some(Declaration {
    kind,
    name,
    signature,
    bases: Vec::new(),
    attrs,
    docs: Vec::new(),
    docs_inside: false,
    group: None,
    visibility,
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: range.start,
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls,
  })
}

fn _property_name<'a, D: Doc>(node: &Node<'a, D>) -> Option<String> {
  for c in node.children() {
    if c.kind() == "variable_declaration" || c.kind() == "multi_variable_declaration" {
      for cc in c.children() {
        if matches!(cc.kind().as_ref(), "identifier" | "simple_identifier") {
          return Some(cc.text().into_owned());
        }
      }
    }
  }
  None
}

fn _enum_entry_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  let name_node = node
    .children()
    .find(|c| matches!(c.kind().as_ref(), "identifier" | "simple_identifier"))?;
  let name = name_node.text().into_owned();
  let attrs = _annotations(node, src);
  let sig = collapse_ws(&_strip_leading_annotations(&without_comments(
    node,
    node.range(),
    src,
  )))
  .trim_end_matches(',')
  .to_string();
  // What it gives to the enum's constructor, and what its own body calls.
  let mut calls = Vec::new();
  _walk_calls_in_body(node, src, &mut calls);

  let range = node.range();
  Some(Declaration {
    kind: DeclarationKind::EnumMember,
    name,
    signature: sig,
    bases: Vec::new(),
    attrs,
    docs: Vec::new(),
    docs_inside: false,
    group: None,
    visibility: "public".to_string(),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: range.start,
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls,
  })
}

fn _type_alias_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  let name_node = node
    .children()
    .find(|c| matches!(c.kind().as_ref(), "identifier" | "type_identifier"))?;
  let name = name_node.text().into_owned();
  let attrs = _annotations(node, src);
  let visibility = _visibility(node);
  let sig = collapse_ws(&_strip_leading_annotations(&without_comments(
    node,
    node.range(),
    src,
  )))
  .trim_end_matches(';')
  .to_string();

  let range = node.range();
  Some(Declaration {
    kind: DeclarationKind::Delegate,
    name,
    signature: sig,
    bases: Vec::new(),
    attrs,
    docs: Vec::new(),
    docs_inside: false,
    group: None,
    visibility,
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: range.start,
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls: Vec::new(),
  })
}

fn _type_signature<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> String {
  let body = _type_body(node);
  let end = body.map(|b| b.range().start).unwrap_or(node.range().end);
  let text = without_comments(node, node.range().start..end, src);
  let text = _strip_leading_annotations(&text);
  collapse_ws(&text)
    .trim_end_matches(&[' ', '{', ';'][..])
    .to_string()
}

fn _callable_signature<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> String {
  let mut cut = None;
  for c in node.children() {
    // A secondary constructor has its body right in it.
    if matches!(c.kind().as_ref(), "function_body" | "block" | "{") {
      cut = Some(c.range().start);
      break;
    }
  }
  let end = cut.unwrap_or(node.range().end);
  let text = without_comments(node, node.range().start..end, src);
  let text = _strip_leading_annotations(&text);
  collapse_ws(&text)
    .trim_end_matches(&[' ', '{', ';', '='][..])
    .to_string()
}

fn _property_signature<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> String {
  let accessor = node.children().find(|c| _is_accessor(&c.kind()));
  let end = accessor.map_or(node.range().end, |c| c.range().start);
  let text = without_comments(node, node.range().start..end, src);
  let text = _strip_leading_annotations(&text);
  collapse_ws(&text)
    .trim_end_matches(&[' ', '{', ';'][..])
    .to_string()
}

/// The supertypes a class, interface or object names after its `:`.
///
/// The bundled grammar (tree-sitter-kotlin-sg 0.4.1) puts each
/// `delegation_specifier` directly under the declaration (#178); a grammar that
/// wraps them in `delegation_specifiers` is read through the wrapper.
fn _delegation_bases<'a, D: Doc>(node: &Node<'a, D>, _src: &[u8]) -> Vec<String> {
  match node
    .children()
    .find(|c| c.kind() == "delegation_specifiers")
  {
    Some(wrapper) => _collect_delegation_types(&wrapper),
    None => _collect_delegation_types(node),
  }
}

fn _collect_delegation_types<'a, D: Doc>(container: &Node<'a, D>) -> Vec<String> {
  let mut out = Vec::new();
  for spec in container.children() {
    if spec.kind() == "delegation_specifier" {
      if let Some(t) = _delegation_type_text(&spec) {
        out.push(t);
      }
    }
  }
  out
}

fn _delegation_type_text<'a, D: Doc>(spec: &Node<'a, D>) -> Option<String> {
  for c in spec.children() {
    if !c.is_named() {
      continue;
    }
    if c.kind() == "constructor_invocation" {
      for cc in c.children() {
        if cc.kind() == "user_type" {
          return Some(collapse_ws(&cc.text()));
        }
      }
    } else if c.kind() == "user_type" {
      return Some(collapse_ws(&c.text()));
    } else if c.kind() == "explicit_delegation" {
      for cc in c.children() {
        if cc.kind() == "user_type" {
          return Some(collapse_ws(&cc.text()));
        }
      }
    }
  }
  None
}

fn _modifiers_node<'a, D: Doc>(node: &Node<'a, D>) -> Option<Node<'a, D>> {
  node.children().find(|c| c.kind() == "modifiers")
}

fn _annotations<'a, D: Doc>(node: &Node<'a, D>, _src: &[u8]) -> Vec<String> {
  let mut out = Vec::new();
  if let Some(mods) = _modifiers_node(node) {
    for c in mods.children() {
      if c.kind() == "annotation" {
        out.push(collapse_ws(&c.text()));
      }
    }
  }
  out
}

fn _visibility<'a, D: Doc>(node: &Node<'a, D>) -> String {
  if let Some(mods) = _modifiers_node(node) {
    for c in mods.children() {
      if c.kind() == "visibility_modifier" {
        for cc in c.children() {
          let k = cc.kind();
          if k == "public" || k == "protected" || k == "private" || k == "internal" {
            return k.to_string();
          }
        }
      }
    }
  }
  "public".to_string()
}

fn _strip_leading_annotations(text: &str) -> String {
  let mut s = text.trim_start();
  while let Some(rest) = _past_annotation(s) {
    s = rest.trim_start();
  }
  s.to_string()
}

/// `s` behind the annotation that it starts with, if there is one: `@Dsl`, `@get:Rule`,
/// `@Of<Int>("x")`, `@[A B]`.
fn _past_annotation(s: &str) -> Option<&str> {
  let s = s.strip_prefix('@')?;
  let past_name = |s: &str| {
    let is_of_name = |c| _is_word(c) || matches!(c, '.' | '`');
    s.trim_start_matches(is_of_name).len()
  };
  let mut rest = &s[s.len() - past_name(s)..];
  if let Some(behind) = rest.strip_prefix(':') {
    rest = &behind[behind.len() - past_name(behind)..];
  }
  for (open, close) in [(b'[', b']'), (b'<', b'>'), (b'(', b')')] {
    if rest.as_bytes().first() == Some(&open) {
      rest = _past_brackets(rest, open, close);
    }
  }
  Some(rest)
}

/// `s` behind the brackets that it starts with.
fn _past_brackets(s: &str, open: u8, close: u8) -> &str {
  let (bytes, mut depth, mut i) = (s.as_bytes(), 0, 0);
  while i < bytes.len() {
    match bytes[i] {
      quote @ (b'"' | b'\'') => {
        i = _skip_string_literal(s, i, quote);
        continue;
      }
      b'/' => {
        if let Some(behind) = _past_comment(&s[i..]) {
          i = s.len() - behind.len();
          continue;
        }
      }
      // The arrow of `@Of<(Int) -> Unit>` closes nothing.
      b'-' if bytes.get(i + 1) == Some(&b'>') => i += 1,
      b if b == open => depth += 1,
      b if b == close => depth -= 1,
      _ => {}
    }
    i += 1;
    if depth == 0 {
      break;
    }
  }
  &s[i..]
}

/// `s` behind the comment that it starts with, if there is one. They can be nested.
fn _past_comment(s: &str) -> Option<&str> {
  if s.starts_with("//") {
    return Some(s.find('\n').map_or("", |end| &s[end..]));
  }
  let (bytes, mut depth, mut at) = (s.as_bytes(), 0, 0);
  loop {
    match bytes.get(at..at + 2) {
      Some(b"/*") => (depth, at) = (depth + 1, at + 2),
      Some(b"*/") if depth > 1 => (depth, at) = (depth - 1, at + 2),
      Some(b"*/") if depth == 1 => return Some(&s[at + 2..]),
      Some(_) if depth > 0 => at += 1,
      None if depth > 0 => return Some(""),
      _ => return None,
    }
  }
}

fn _skip_string_literal(s: &str, mut i: usize, quote: u8) -> usize {
  const RAW: &str = "\"\"\"";
  if let Some(raw) = s[i..].strip_prefix(RAW) {
    let behind = raw.find(RAW).map_or("", |end| &raw[end..]);
    return s.len() - behind.trim_start_matches('"').len();
  }
  i += 1;
  let bytes = s.as_bytes();
  while i < bytes.len() {
    if bytes[i] == b'\\' && i + 1 < bytes.len() {
      i += 2;
      continue;
    }
    if bytes[i] == quote {
      return i + 1;
    }
    i += 1;
  }
  i
}

// tree-sitter-kotlin (fwcd) does NOT expose a "name" field on
// function_declaration / class_declaration / object_declaration. The name is
// a positional `simple_identifier` (or `type_identifier`) child sitting after
// the keyword token. Try the field first for forward-compat with grammars
// that do define it, then fall back to the first identifier child.
fn _decl_name<'a, D: Doc>(node: &Node<'a, D>) -> String {
  _decl_name_or(node, "?")
}

fn _decl_name_or<'a, D: Doc>(node: &Node<'a, D>, fallback: &str) -> String {
  if let Some(n) = field_text(node, "name") {
    return n;
  }
  for c in node.children() {
    let k = c.kind();
    let k: &str = k.as_ref();
    if matches!(k, "simple_identifier" | "type_identifier" | "identifier") {
      return c.text().into_owned();
    }
  }
  fallback.to_string()
}

// ---------------------------------------------------------------------------
// Call-site extraction
// ---------------------------------------------------------------------------

/// The calls a property makes, as its own (#181): in its initializer or
/// delegate, and in its getter's and setter's bodies.
fn _property_calls<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Vec<CallSite> {
  let mut out = Vec::new();
  for c in node.children() {
    if _is_accessor(&c.kind()) {
      for part in c.children() {
        _walk_calls_in_body(&part, src, &mut out);
      }
    } else {
      _walk_calls_in_body(&c, src, &mut out);
    }
  }
  // The parameters of the class's constructor are in scope in its initializers.
  let class = node.parent().and_then(|body| body.parent());
  if let Some(class) = class {
    _mark_constructor_names(&class, &mut out);
  }
  _mark_implicit(node, &mut out);
  out
}

/// The calls that the class or object `node` makes itself: in the defaults of its
/// plain parameters and in what it gives to its bases (#289), and in its `init`
/// blocks (#294). Its declarations `children` have their own.
fn _type_calls<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  children: &[Declaration],
) -> Vec<CallSite> {
  let constructor = node.children().find(|c| c.kind() == "primary_constructor");
  let bases = node
    .children()
    .filter(|c| c.kind() == "delegation_specifier");
  let parameters = constructor
    .iter()
    .flat_map(|n| super::base::loose(n, children));
  let mut out = Vec::new();
  for part in bases.chain(parameters) {
    _walk_calls_in_body(&part, src, &mut out);
  }
  super::base::mark_header(&mut out);
  let body = _type_body(node);
  for part in body.iter().flat_map(|n| super::base::loose(n, children)) {
    _walk_calls_in_body(&part, src, &mut out);
  }
  _mark_constructor_names(node, &mut out);
  out
}

/// Notes the `calls` of what the parameters of the constructor of `class` bind, also of those
/// that are no properties.
fn _mark_constructor_names<'a, D: Doc>(class: &Node<'a, D>, calls: &mut [CallSite]) {
  let (mut names, mut given) = (HashSet::new(), HashSet::new());
  let constructor = class.children().find(|c| c.kind() == "primary_constructor");
  if let Some(constructor) = constructor {
    crate::adapters::base::walk_preorder(&constructor, |n| {
      if n.kind() != "class_parameter" {
        return true;
      }
      let name = _decl_name_or(n, "");
      let mut bare = calls.iter().filter(|c| c.receiver.is_none());
      if bare.any(|c| c.name == name) && _may_be_called(n, class) {
        given.insert(name.clone());
      }
      names.insert(name);
      false
    });
  }
  crate::adapters::base::mark_own_names(calls, &names);
  crate::adapters::base::mark_given(calls, &given);
}

fn _extract_calls<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Vec<CallSite> {
  let mut out = Vec::new();
  for part in super::base::calling_parts(node, _callable_body(node), "function_value_parameters") {
    _walk_calls_in_body(&part, src, &mut out);
  }
  // What the parameters bind, which the walk of a body does not see.
  let parameters = _parameters(node);
  let bound = parameters.iter().map(|p| _decl_name_or(p, "")).collect();
  crate::adapters::base::mark_own_names(&mut out, &bound);
  _mark_implicit(node, &mut out);
  crate::adapters::base::mark_given(&mut out, &_given(node));
  out
}

fn _parameters<'a, D: Doc>(function: &Node<'a, D>) -> Vec<Node<'a, D>> {
  function
    .children()
    .filter(|c| c.kind() == "function_value_parameters")
    .flat_map(|c| c.children().collect::<Vec<_>>())
    .filter(|c| c.kind() == "parameter")
    .collect()
}

/// The parameters of `function` that a call in its body can mean.
fn _given<'a, D: Doc>(function: &Node<'a, D>) -> HashSet<String> {
  let body = _callable_body(function).unwrap_or_else(|| function.clone());
  let parameters = _parameters(function);
  let may_be_called = parameters.iter().filter(|p| _may_be_called(p, &body));
  may_be_called.map(|p| _decl_name_or(p, "")).collect()
}

/// Whether a call of its name in the `body` means the `parameter`. Kotlin passes over
/// `timeout: Int`, which can't be called, for a function `timeout`. Of another class than
/// these nothing says so here, but `delay(delay)` is a call of a function.
fn _may_be_called<'a, D: Doc>(parameter: &Node<'a, D>, body: &Node<'a, D>) -> bool {
  let (text, name) = (parameter.text(), _decl_name_or(parameter, ""));
  let ty = text.split_once(':').map_or("", |(_, ty)| ty.trim());
  if ty.contains("->") {
    return true;
  }
  // `kotlin.Int?`
  let word = ty.split(['<', '?', ' ']).next().unwrap_or_default();
  let word = word.strip_prefix("kotlin.").unwrap_or(word);
  if PLAIN_TYPES.contains(&word) {
    return false;
  }
  // `render(render = 1)` and `render(other.render)` pass another one.
  let is_other = |a: &Node<'a, D>| {
    let parent = a.parent().map(|p| p.kind().to_string());
    let is_label = || a.next().is_some_and(|n| n.kind() == "=");
    parent.as_deref() == Some("navigation_suffix") || is_label()
  };
  let mut is_passed = false;
  crate::adapters::base::walk_preorder(body, |n| {
    let callee = n.children().find(|c| c.is_named());
    if n.kind() == "call_expression" && callee.is_some_and(|c| c.text() == name) {
      for arguments in n.children().filter(|c| c.kind() == "call_suffix") {
        crate::adapters::base::walk_preorder(&arguments, |a| {
          is_passed |= a.is_leaf() && a.text() == name && !is_other(a);
          a.kind() != "lambda_literal"
        });
      }
    }
    !is_passed
  });
  !is_passed
}

/// The types of Kotlin whose values can't be called.
pub(crate) const PLAIN_TYPES: [&str; 16] = [
  "Any",
  "Array",
  "Boolean",
  "Byte",
  "Char",
  "CharSequence",
  "Double",
  "Float",
  "Int",
  "List",
  "Long",
  "Map",
  "Set",
  "Short",
  "String",
  "Unit",
];

/// Notes on the calls of the extension `node` (`fun Foo.bar()`, `val Foo.x`)
/// that they may have its receiver.
fn _mark_implicit<'a, D: Doc>(node: &Node<'a, D>, calls: &mut [CallSite]) {
  let extension = _is_extension(node);
  for c in calls.iter_mut().filter(|_| extension) {
    c.receiver_scope = ReceiverScope::Implicit;
  }
}

fn _is_extension<'a, D: Doc>(node: &Node<'a, D>) -> bool {
  node.children().any(|c| c.kind() == ".")
}

fn _callable_body<'a, D: Doc>(node: &Node<'a, D>) -> Option<Node<'a, D>> {
  node
    .children()
    .find(|c| c.kind() == "function_body" || c.kind() == "block")
}

/// Every call below `node`. Nothing in a body is a declaration of its own, so the
/// calls in a lambda (#179), a local function and a local or anonymous class
/// (#330) are the enclosing one's. `Tax(1)` beside a local `class Tax` builds no
/// other `Tax`.
fn _walk_calls_in_body<'a, D: Doc>(node: &Node<'a, D>, src: &[u8], out: &mut Vec<CallSite>) {
  let first = out.len();
  let mut around = super::base::Around::default();
  // Where the last scope ends in which a call may have a receiver that is not
  // written, a lambda, an extension, a class with a supertype, and the last of
  // these classes, which sees the classes that its base holds.
  let (mut implicit, mut object) = (0, 0);
  crate::adapters::base::walk_preorder(node, |node| {
    around.reach(node);
    let kind = node.kind();
    let kind: &str = kind.as_ref();
    if matches!(
      kind,
      "function_declaration"
        | "class_declaration"
        | "object_declaration"
        | "variable_declaration"
        | "parameter"
        | "class_parameter"
        | "catch_block"
    ) {
      around.bind(&_decl_name_or(node, ""));
    }
    match kind {
      "class_body" | "enum_class_body" => {
        around.enter(node, Some(("this", _method_names(node))));
      }
      "function_declaration"
      | "class_declaration"
      | "object_literal"
      | "secondary_constructor"
      | "lambda_literal"
      | "anonymous_function" => {
        let is_function = kind == "function_declaration";
        let is_extension = is_function && _is_extension(node);
        around.enter(node, is_extension.then(|| ("this", Rc::default())));
        if is_function {
          _given(node).iter().for_each(|name| around.give(name));
        }
        let has_super = node.children().any(|c| c.kind() == "delegation_specifier");
        if is_extension || has_super || matches!(kind, "lambda_literal" | "anonymous_function") {
          implicit = implicit.max(node.range().end);
        }
        if has_super {
          object = object.max(node.range().end);
        }
      }
      "call_expression" => {
        let call = _call_site_from_call_kt(node, src);
        if let Some(mut cs) = call.and_then(|cs| around.settle(cs, true)) {
          let at = node.range().start;
          if at < implicit {
            cs.receiver_scope = ReceiverScope::Implicit;
          }
          cs.receiver_local |= at < object && cs.first_name().starts_with(char::is_uppercase);
          out.push(cs);
        }
      }
      _ => {}
    }
    true
  });
  around.mark(&mut out[first..]);
}

/// The names of the methods in `body`, that of a class.
fn _method_names<'a, D: Doc>(body: &Node<'a, D>) -> Rc<HashSet<String>> {
  let methods = body
    .children()
    .filter(|m| m.kind() == "function_declaration");
  Rc::new(methods.map(|m| _decl_name_or(&m, "")).collect())
}

fn _call_site_from_call_kt<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<CallSite> {
  // tree-sitter-kotlin's call_expression is positional: first named child is
  // the callee expression, second is the call_suffix carrying arguments.
  let callee = node
    .children()
    .find(|c| c.is_named() && c.kind() != "call_suffix")?;
  let (name, receiver) = _extract_callee_name_kt(&callee, src)?;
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

fn _extract_callee_name_kt<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
) -> Option<(String, Option<String>)> {
  let kind = node.kind();
  let kind: &str = kind.as_ref();
  match kind {
    "simple_identifier" | "identifier" => Some((
      String::from_utf8_lossy(&src[node.range()]).to_string(),
      None,
    )),
    "navigation_expression" => {
      // A navigation_expression has the receiver as the first named
      // child and a navigation_suffix containing the member name.
      let mut iter = node.children().filter(|c| c.is_named());
      let receiver_node = iter.next()?;
      let mut name = None;
      for c in iter {
        if c.kind() == "navigation_suffix" {
          for cc in c.children() {
            let k = cc.kind();
            if cc.is_named() && (k == "simple_identifier" || k == "identifier") {
              name = Some(String::from_utf8_lossy(&src[cc.range()]).to_string());
              break;
            }
          }
        }
      }
      let name = name?;
      let recv = collapse_ws(&String::from_utf8_lossy(&src[receiver_node.range()]));
      Some((name, Some(recv)))
    }
    _ => {
      let raw = String::from_utf8_lossy(&src[node.range()]).to_string();
      let trimmed = raw.split('<').next().unwrap_or(&raw).trim().to_string();
      if trimmed.is_empty() {
        None
      } else {
        Some((trimmed, None))
      }
    }
  }
}
