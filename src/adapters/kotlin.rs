use super::base::{collapse_ws, field_text, walk_back, LanguageAdapter};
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
      self_types: _extensions(&root),
      calls,
      hierarchy_imports: Default::default(),
      java_imports: Vec::new(),
      type_parameter_counts: Default::default(),
    }
  }
}

/// Where each extension (`fun Foo.bar()`, `val Foo.x`) starts; see
/// `ParseResult::self_types`.
fn _extensions<'a, D: Doc>(root: &Node<'a, D>) -> Vec<(usize, Vec<String>)> {
  let mut out = Vec::new();
  crate::adapters::base::walk_preorder(root, |n| {
    let kind = n.kind();
    if matches!(
      kind.as_ref(),
      "function_declaration" | "property_declaration"
    ) && n.children().any(|c| c.kind() == ".")
    {
      out.push((n.range().start, Vec::new()));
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
  let sig = collapse_ws(&_strip_leading_annotations(&node.text()));
  // The default value is evaluated when the constructor runs, as the
  // property's (#181).
  let mut calls = Vec::new();
  _walk_calls_in_body(node, src, &mut calls);
  crate::adapters::base::mark_own_names(&mut calls, &_constructor_names(node.parent()));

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
    calls,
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
  let kind = if node.children().any(|c| _is_accessor(&c.kind())) {
    DeclarationKind::Property
  } else {
    DeclarationKind::Field
  };
  let attrs = _annotations(node, src);
  let docs = _kdocs(node);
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
  let accessor = node.children().find(|c| _is_accessor(&c.kind()));
  let end = accessor.map_or(node.range().end, |c| c.range().start);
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

/// The calls a property makes, as its own (#181): in its initializer or
/// delegate, and in its getter's and setter's bodies, which the body walk
/// stops at when it meets them inside a callable.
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
  let constructor = class.and_then(|c| c.children().find(|c| c.kind() == "primary_constructor"));
  crate::adapters::base::mark_own_names(&mut out, &_constructor_names(constructor));
  _mark_implicit(node, &mut out);
  out
}

/// The names of the parameters in a class's `constructor`, also of those that
/// are no properties.
fn _constructor_names<'a, D: Doc>(
  constructor: Option<Node<'a, D>>,
) -> std::collections::HashSet<String> {
  let mut names = std::collections::HashSet::new();
  if let Some(constructor) = constructor {
    crate::adapters::base::walk_preorder(&constructor, |n| {
      if n.kind() == "class_parameter" {
        names.insert(_decl_name_or(n, ""));
      }
      n.kind() != "class_parameter"
    });
  }
  names
}

fn _extract_calls<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Vec<CallSite> {
  let mut out = Vec::new();
  let body = _callable_body(node).unwrap_or_else(|| node.clone());
  _walk_calls_in_body(&body, src, &mut out);
  // The parameters stand outside the body.
  let parameters: Vec<_> = node
    .children()
    .filter(|c| c.kind() == "function_value_parameters")
    .flat_map(|c| c.children().collect::<Vec<_>>())
    .filter(|c| c.kind() == "parameter")
    .collect();
  let bound = parameters.iter().map(|p| _decl_name_or(p, "")).collect();
  crate::adapters::base::mark_own_names(&mut out, &bound);
  _mark_implicit(node, &mut out);
  let may_be_called = parameters.iter().filter(|p| _may_be_called(p, &body));
  let given = may_be_called.map(|p| _decl_name_or(p, "")).collect();
  crate::adapters::base::mark_given(&mut out, &given);
  out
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
  let extension = node.children().any(|c| c.kind() == ".");
  for c in calls.iter_mut().filter(|_| extension) {
    c.receiver_scope = ReceiverScope::Implicit;
  }
}

fn _callable_body<'a, D: Doc>(node: &Node<'a, D>) -> Option<Node<'a, D>> {
  node
    .children()
    .find(|c| c.kind() == "function_body" || c.kind() == "block")
}

fn _walk_calls_in_body<'a, D: Doc>(node: &Node<'a, D>, src: &[u8], out: &mut Vec<CallSite>) {
  let first = out.len();
  // `Tax(1)` beside a local `class Tax` builds no other `Tax`.
  let mut bound = std::collections::HashSet::new();
  // Where the last lambda ends, inside which a call may have its receiver, and
  // the last anonymous object, which sees what its base has.
  let (mut lambda, mut object) = (0, 0);
  crate::adapters::base::walk_preorder(node, |node| {
    let kind = node.kind();
    let kind: &str = kind.as_ref();
    if matches!(kind, "lambda_literal" | "anonymous_function") {
      lambda = lambda.max(node.range().end);
    }
    if kind == "class_body" {
      object = object.max(node.range().end);
    }
    if matches!(
      kind,
      "function_declaration"
        | "class_declaration"
        | "object_declaration"
        | "variable_declaration"
        | "parameter"
        | "catch_block"
    ) {
      bound.insert(_decl_name_or(node, ""));
    }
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
        // An accessor's calls are its property's, which `_property_calls`
        // walks into. One met inside a callable or an initializer belongs to
        // a local or anonymous object's property, which reaches no
        // declaration of the graph: its calls are lost.
        | "getter"
        | "setter"
    ) {
      return false;
    }

    if kind == "call_expression" {
      if let Some(mut cs) = _call_site_from_call_kt(node, src) {
        if node.range().start < lambda {
          cs.receiver_scope = ReceiverScope::Implicit;
        }
        cs.receiver_local = node.range().start < object;
        out.push(cs);
      }
    }
    true
  });
  crate::adapters::base::mark_own_names(&mut out[first..], &bound);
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
