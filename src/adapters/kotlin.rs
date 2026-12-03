use super::base::{collapse_ws, count_parse_errors, field_text, walk_back, LanguageAdapter};
use crate::core::{CallKind, CallSite, Declaration, DeclarationKind, ParseResult, ReceiverScope};
use ast_grep_core::{Doc, Node};
use std::path::Path;

pub struct KotlinAdapter;

impl LanguageAdapter for KotlinAdapter {
  fn language_name(&self) -> &'static str {
    "kotlin"
  }

  fn parse<'a, D: Doc>(&self, path: &Path, source: &[u8], root: Node<'a, D>) -> ParseResult {
    let mut decls = Vec::new();
    _walk_top(&root, source, &mut decls);
    ParseResult {
      path: path.to_path_buf(),
      language: self.language_name(),
      source: source.to_vec(),
      line_count: source.iter().filter(|&&b| b == b'\n').count() + 1,
      declarations: decls,
      error_count: count_parse_errors(root.clone()),
      imports: Vec::new(),
      object_properties: Vec::new(),
    }
  }
}

fn _walk_top<'a, D: Doc>(node: &Node<'a, D>, src: &[u8], out: &mut Vec<Declaration>) {
  let mut package_ns: Option<Declaration> = None;

  for child in node.children() {
    if !child.is_named() {
      continue;
    }
    let kind = child.kind();

    if kind == "package_header" {
      let ns = _package_to_decl(&child, src);
      out.push(ns);
      package_ns = Some(out.last().unwrap().clone());
    } else if _is_top_decl(kind.as_ref()) {
      if let Some(decl) = _decl_from_node(&child, src, None) {
        if let Some(ns) = &mut package_ns {
          ns.end_line = decl.end_line;
          ns.end_byte = decl.end_byte;
          ns.children.push(decl);
        } else {
          out.push(decl);
        }
      }
    }
  }

  if let Some(ns) = package_ns {
    out[0] = ns;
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
  let k = node.kind();
  if k == "class_declaration" {
    return Some(_type_to_decl(node, src, parent_kind));
  }
  if k == "object_declaration" {
    return Some(_object_to_decl(node, src, parent_kind));
  }
  if k == "companion_object" {
    return Some(_companion_to_decl(node, src, parent_kind));
  }
  if k == "function_declaration" {
    return Some(_function_to_decl(node, src, parent_kind));
  }
  if k == "property_declaration" {
    return _property_to_decl(node, src, parent_kind);
  }
  if k == "secondary_constructor" {
    return Some(_secondary_ctor_to_decl(node, src, parent_kind));
  }
  if k == "type_alias" {
    return _type_alias_to_decl(node, src);
  }
  if k == "enum_entry" {
    return _enum_entry_to_decl(node, src);
  }
  None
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
  let docs = _kdocs(node);
  let visibility = _visibility(node);
  let signature = _type_signature(node, src);

  let mut children = _primary_ctor_fields(node, src);
  children.extend(_collect_type_children(node, src, kind.as_str()));

  let range = node.range();
  Declaration {
    kind,
    name,
    signature,
    bases,
    attrs,
    docs,
    docs_inside: false,
    group: None,
    visibility,
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: _resolved_doc_start(node),
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children,
    calls: Vec::new(),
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
  let docs = _kdocs(node);
  let visibility = _visibility(node);
  let signature = _type_signature(node, src);

  let children = _collect_type_children(node, src, DeclarationKind::Class.as_str());

  let range = node.range();
  Declaration {
    kind: DeclarationKind::Class,
    name,
    signature,
    bases,
    attrs,
    docs,
    docs_inside: false,
    group: None,
    visibility,
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: _resolved_doc_start(node),
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children,
    calls: Vec::new(),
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
  let docs = _kdocs(node);
  let visibility = _visibility(node);
  let signature = _type_signature(node, src);

  let children = _collect_type_children(node, src, DeclarationKind::Class.as_str());

  let range = node.range();
  Declaration {
    kind: DeclarationKind::Class,
    name,
    signature,
    bases,
    attrs,
    docs,
    docs_inside: false,
    group: None,
    visibility,
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: _resolved_doc_start(node),
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children,
    calls: Vec::new(),
  }
}

fn _class_decl_kind<'a, D: Doc>(node: &Node<'a, D>) -> DeclarationKind {
  for c in node.children() {
    if c.kind() == "interface" {
      return DeclarationKind::Interface;
    }
    if c.kind() == "class" {
      break;
    }
  }
  if let Some(mods) = _modifiers_node(node) {
    for m in mods.children() {
      if m.kind() == "class_modifier" {
        let token = m.text().trim().to_string();
        if token == "enum" {
          return DeclarationKind::Enum;
        }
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
  let mut out = Vec::new();
  if let Some(body) = _type_body(node) {
    for c in body.children() {
      if !c.is_named() {
        continue;
      }
      if let Some(decl) = _decl_from_node(&c, src, Some(kind)) {
        out.push(decl);
      }
    }
  }
  out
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
  let sig = collapse_ws(&_strip_leading_annotations(&node.text()));

  let range = node.range();
  Some(Declaration {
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
    calls: Vec::new(),
  })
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
  let docs = _kdocs(node);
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
    docs,
    docs_inside: false,
    group: None,
    visibility,
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: _resolved_doc_start(node),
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
  let docs = _kdocs(node);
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
    docs,
    docs_inside: false,
    group: None,
    visibility,
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: _resolved_doc_start(node),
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
  let mut has_acc = false;
  for c in node.children() {
    if c.kind() == "getter" || c.kind() == "setter" {
      has_acc = true;
      break;
    }
  }
  let kind = if has_acc {
    DeclarationKind::Property
  } else {
    DeclarationKind::Field
  };
  let attrs = _annotations(node, src);
  let docs = _kdocs(node);
  let visibility = _visibility(node);
  let signature = _property_signature(node, src);

  let range = node.range();
  Some(Declaration {
    kind,
    name,
    signature,
    bases: Vec::new(),
    attrs,
    docs,
    docs_inside: false,
    group: None,
    visibility,
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: _resolved_doc_start(node),
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls: Vec::new(),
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
  let docs = _kdocs(node);
  let sig = collapse_ws(&_strip_leading_annotations(&node.text()))
    .trim_end_matches(',')
    .to_string();

  let range = node.range();
  Some(Declaration {
    kind: DeclarationKind::EnumMember,
    name,
    signature: sig,
    bases: Vec::new(),
    attrs,
    docs,
    docs_inside: false,
    group: None,
    visibility: "public".to_string(),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: _resolved_doc_start(node),
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls: Vec::new(),
  })
}

fn _type_alias_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  let name_node = node
    .children()
    .find(|c| matches!(c.kind().as_ref(), "identifier" | "type_identifier"))?;
  let name = name_node.text().into_owned();
  let attrs = _annotations(node, src);
  let docs = _kdocs(node);
  let visibility = _visibility(node);
  let sig = collapse_ws(&_strip_leading_annotations(&node.text()))
    .trim_end_matches(';')
    .to_string();

  let range = node.range();
  Some(Declaration {
    kind: DeclarationKind::Delegate,
    name,
    signature: sig,
    bases: Vec::new(),
    attrs,
    docs,
    docs_inside: false,
    group: None,
    visibility,
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: _resolved_doc_start(node),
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
  let text = String::from_utf8_lossy(&src[node.range().start..end]).to_string();
  let text = _strip_leading_annotations(&text);
  collapse_ws(&text)
    .trim_end_matches(&[' ', '{', ';'][..])
    .to_string()
}

fn _callable_signature<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> String {
  let mut cut = None;
  for c in node.children() {
    if c.kind() == "function_body" || c.kind() == "block" {
      cut = Some(c.range().start);
      break;
    }
  }
  let end = cut.unwrap_or(node.range().end);
  let text = String::from_utf8_lossy(&src[node.range().start..end]).to_string();
  let text = _strip_leading_annotations(&text);
  collapse_ws(&text)
    .trim_end_matches(&[' ', '{', ';', '='][..])
    .to_string()
}

fn _property_signature<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> String {
  let mut cut = None;
  for c in node.children() {
    if c.kind() == "getter" || c.kind() == "setter" {
      cut = Some(c.range().start);
      break;
    }
  }
  let end = cut.unwrap_or(node.range().end);
  let text = String::from_utf8_lossy(&src[node.range().start..end]).to_string();
  let text = _strip_leading_annotations(&text);
  collapse_ws(&text)
    .trim_end_matches(&[' ', '{', ';'][..])
    .to_string()
}

/// The supertypes a class, interface or object names after its `:`.
///
/// The bundled grammar (tree-sitter-kotlin-sg 0.4.0) puts each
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

fn _kdocs<'a, D: Doc>(node: &Node<'a, D>) -> Vec<String> {
  let mut docs = Vec::new();
  walk_back(
    node,
    |k| k == "block_comment",
    |s| {
      let text = s.text().into_owned();
      let doc = text.starts_with("/**");
      if doc {
        docs.push(text);
      }
      doc
    },
  );
  docs.reverse();
  docs
}

fn _leading_doc_start_byte<'a, D: Doc>(node: &Node<'a, D>) -> Option<usize> {
  let mut first = None;
  walk_back(
    node,
    |k| k == "block_comment",
    |s| {
      let doc = s.text().starts_with("/**");
      if doc {
        first = Some(s.range().start);
      }
      doc
    },
  );
  first
}

fn _resolved_doc_start<'a, D: Doc>(node: &Node<'a, D>) -> usize {
  _leading_doc_start_byte(node).unwrap_or(node.range().start)
}

fn _strip_leading_annotations(text: &str) -> String {
  let mut s = text.trim_start();
  while s.starts_with('@') {
    let mut i = 1;
    let bytes = s.as_bytes();
    while i < bytes.len()
      && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.' || bytes[i] == b'_')
    {
      i += 1;
    }
    if i < bytes.len() && bytes[i] == b':' {
      i += 1;
      while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.' || bytes[i] == b'_')
      {
        i += 1;
      }
    }
    if i < bytes.len() && bytes[i] == b'(' {
      let mut depth = 1;
      i += 1;
      while i < bytes.len() && depth > 0 {
        let ch = bytes[i];
        if ch == b'"' || ch == b'\'' {
          i = _skip_string_literal(s, i, ch);
          continue;
        }
        if ch == b'(' {
          depth += 1;
        } else if ch == b')' {
          depth -= 1;
        }
        i += 1;
      }
    }
    if i < s.len() {
      s = s[i..].trim_start();
    } else {
      s = "";
      break;
    }
  }
  s.to_string()
}

fn _skip_string_literal(s: &str, mut i: usize, quote: u8) -> usize {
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

fn _extract_calls<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Vec<CallSite> {
  let mut out = Vec::new();
  let body = _callable_body(node).unwrap_or_else(|| node.clone());
  _walk_calls_in_body(&body, src, &mut out);
  // Only a call with a receiver needs its type, and the lookup walks up
  // the tree, which costs a deep node its depth.
  if out.iter().any(|c| c.receiver.is_some()) {
    _receiver_types(node, &body).fill(&mut out);
  }
  out
}

fn _callable_body<'a, D: Doc>(node: &Node<'a, D>) -> Option<Node<'a, D>> {
  node
    .children()
    .find(|c| c.kind() == "function_body" || c.kind() == "block")
}

// ---------------------------------------------------------------------------
// Receiver types (#277)
// ---------------------------------------------------------------------------

/// The types the syntax gives the names a function binds, for
/// `CallSite::receiver_type`: its parameters, each local with a type or
/// a constructor call (`val x = Foo()`, a capitalised callee), `this` (the
/// class around it), and the properties that class declares, as `this.f`
/// and as `f`. Any other binding (a lambda parameter, `it`, a `for`
/// variable) binds the name with no type.
fn _receiver_types<'a, D: Doc>(
  func: &Node<'a, D>,
  body: &Node<'a, D>,
) -> super::base::ReceiverTypes {
  let mut out = super::base::ReceiverTypes::default();
  let generics = _kt_generics(func);
  let ty = |t: &Node<'a, D>| _kt_type_name(t, &generics);
  if let Some(params) = func
    .children()
    .find(|c| c.kind() == "function_value_parameters")
  {
    for p in params.children().filter(|c| c.kind() == "parameter") {
      let t = p.children().find_map(|c| ty(&c));
      if let Some(name) = p.children().find(|c| c.kind() == "simple_identifier") {
        out.bind(&name.text(), t);
      }
    }
  }
  crate::adapters::base::walk_preorder(body, |n| {
    match n.kind().as_ref() {
      "function_declaration" | "class_declaration" | "object_declaration" => return false,
      "property_declaration" => {
        if let Some(v) = n.children().find(|c| c.kind() == "variable_declaration") {
          let t = v
            .children()
            .find_map(|c| ty(&c))
            .or_else(|| n.children().find_map(|c| _kt_constructed_type(&c)));
          if let Some(name) = v.children().find(|c| c.kind() == "simple_identifier") {
            out.bind(&name.text(), t);
          }
        }
      }
      "lambda_literal" => {
        out.bind_in(n, "it", None);
        for p in n.children().filter(|c| c.kind() == "lambda_parameters") {
          crate::adapters::base::walk_preorder(&p, |c| {
            if c.kind() == "simple_identifier" {
              out.bind_in(n, &c.text(), None);
            }
            !matches!(c.kind().as_ref(), "user_type" | "nullable_type")
          });
        }
      }
      "for_statement" | "multi_variable_declaration" => {
        for v in n.children().filter(|c| c.kind() == "variable_declaration") {
          if let Some(name) = v.children().find(|c| c.kind() == "simple_identifier") {
            out.bind(&name.text(), None);
          }
        }
      }
      _ => {}
    }
    true
  });
  if let Some(class) = _kt_enclosing_class(func) {
    let name = class
      .children()
      .find(|c| c.kind() == "type_identifier")
      .map(|n| n.text().to_string());
    out.bind_outer("this", name);
    let generics = _kt_generics(&class);
    for (field, t) in _kt_properties(&class, &generics) {
      out.bind_outer(&format!("this.{field}"), t.clone());
      out.bind_outer(&field, t);
    }
  }
  out
}

/// The class or object around a function.
fn _kt_enclosing_class<'a, D: Doc>(func: &Node<'a, D>) -> Option<Node<'a, D>> {
  let mut n = func.parent();
  while let Some(cur) = n {
    match cur.kind().as_ref() {
      "class_declaration" | "object_declaration" => return Some(cur),
      "object_literal" | "lambda_literal" | "anonymous_function" => return None,
      _ => n = cur.parent(),
    }
  }
  None
}

/// The properties a class declares: its `val`/`var` constructor parameters
/// and the properties of its body, with their types.
fn _kt_properties<'a, D: Doc>(
  class: &Node<'a, D>,
  generics: &[String],
) -> Vec<(String, Option<String>)> {
  let mut out = Vec::new();
  for ctor in class
    .children()
    .filter(|c| c.kind() == "primary_constructor")
  {
    for p in ctor.children().filter(|c| c.kind() == "class_parameter") {
      if !p.children().any(|c| c.kind() == "binding_pattern_kind") {
        continue;
      }
      let t = p.children().find_map(|c| _kt_type_name(&c, generics));
      if let Some(name) = p.children().find(|c| c.kind() == "simple_identifier") {
        out.push((name.text().to_string(), t));
      }
    }
  }
  for body in class.children().filter(|c| c.kind() == "class_body") {
    for prop in body
      .children()
      .filter(|c| c.kind() == "property_declaration")
    {
      if let Some(v) = prop.children().find(|c| c.kind() == "variable_declaration") {
        let t = v
          .children()
          .find_map(|c| _kt_type_name(&c, generics))
          .or_else(|| prop.children().find_map(|c| _kt_constructed_type(&c)));
        if let Some(name) = v.children().find(|c| c.kind() == "simple_identifier") {
          out.push((name.text().to_string(), t));
        }
      }
    }
  }
  out
}

/// The generic parameters in scope at `node`.
fn _kt_generics<'a, D: Doc>(node: &Node<'a, D>) -> Vec<String> {
  let mut out = Vec::new();
  let mut n = Some(node.clone());
  while let Some(cur) = n {
    for tp in cur.children().filter(|c| c.kind() == "type_parameters") {
      for p in tp.children().filter(|c| c.kind() == "type_parameter") {
        if let Some(name) = p.children().find(|c| c.kind() == "type_identifier") {
          out.push(name.text().to_string());
        }
      }
    }
    n = cur.parent();
  }
  out
}

/// `Foo` for a call of a capitalised name, `Foo(…)`, Kotlin's way to
/// construct a class.
fn _kt_constructed_type<'a, D: Doc>(value: &Node<'a, D>) -> Option<String> {
  if value.kind() != "call_expression" {
    return None;
  }
  let callee = value.children().find(|c| c.is_named())?;
  if callee.kind() != "simple_identifier" {
    return None;
  }
  let name = callee.text().to_string();
  let capital = name.chars().next().is_some_and(|c| c.is_ascii_uppercase());
  let all_caps = !name.chars().any(|c| c.is_ascii_lowercase());
  (capital && !all_caps).then_some(name)
}

/// A declared type as a name: `Foo` for `Foo`, `a.Foo`, `Foo<T>` and
/// `Foo?`. `None` for a generic parameter (`generics`), a function type
/// and any node that is no type.
fn _kt_type_name<'a, D: Doc>(ty: &Node<'a, D>, generics: &[String]) -> Option<String> {
  match ty.kind().as_ref() {
    "nullable_type" | "parenthesized_type" => {
      _kt_type_name(&ty.children().find(|c| c.is_named())?, generics)
    }
    "user_type" => {
      let name = ty
        .children()
        .filter(|c| c.kind() == "type_identifier")
        .last()?
        .text()
        .to_string();
      (!generics.contains(&name)).then_some(name)
    }
    _ => None,
  }
}

fn _walk_calls_in_body<'a, D: Doc>(node: &Node<'a, D>, src: &[u8], out: &mut Vec<CallSite>) {
  crate::adapters::base::walk_preorder(node, |node| {
    let kind = node.kind();
    let kind: &str = kind.as_ref();
    if matches!(
      kind,
      // A lambda or an anonymous `fun` is walked through: an anonymous closure
      // is no declaration of its own, so its calls are the enclosing one's
      // (#179), which is most of the calls in `forEach { }` and scope-function
      // code.
      "function_declaration"
        | "class_declaration"
        | "object_declaration"
        | "secondary_constructor"
        | "getter"
        | "setter"
    ) {
      return false;
    }

    if kind == "call_expression" {
      if let Some(cs) = _call_site_from_call_kt(node, src) {
        out.push(cs);
      }
    }
    true
  });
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
    expected_type: None,
    receiver_type: None,
    through_path: false,
    receiver_local: false,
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
