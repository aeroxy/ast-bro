use super::base::{
  collapse_ws, field_text, walk_back, without_comments, Bound, FileNames, LanguageAdapter, OwnNames,
};
use crate::core::{
  CallKind, CallSite, Declaration, DeclarationKind, ImportBinding, LocalClass, ObjectProperty,
  ParseResult, ReceiverScope,
};
use ast_grep_core::{Doc, Node};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;

pub struct TypeScriptAdapter;

impl LanguageAdapter for TypeScriptAdapter {
  fn language_name(&self) -> &'static str {
    "typescript"
  }

  fn parse<'a, D: Doc>(&self, path: &Path, source: &[u8], root: Node<'a, D>) -> ParseResult {
    let mut decls = Vec::new();
    CLASS_FIELDS.with(|c| c.borrow_mut().clear());
    OUTER_NAMES.with(|c| c.borrow_mut().clear());
    FILE_NAMES.with(|c| c.replace(_ts_file_names(&root)));
    _walk_module(&root, source, &mut decls);
    let calls = super::base::loose_calls(&root, &decls, |part, calls| {
      calls.extend(_calls_of(part, part, source));
    });
    CLASS_FIELDS.with(|c| c.borrow_mut().clear());
    OUTER_NAMES.with(|c| c.borrow_mut().clear());
    FILE_NAMES.with(|c| c.take());
    let mut imports = Vec::new();
    _walk_imports(&root, source, &mut imports);
    let mut object_properties = Vec::new();
    _walk_object_properties(&root, source, &mut object_properties);
    let has_require = imports.iter().any(|i| i.require);
    let is_stub = crate::calls::build::is_stub(&path.to_string_lossy());
    object_properties.extend(_kept_functions(&root, &decls, has_require, is_stub));
    let local_classes = _local_classes(&root);
    ParseResult {
      path: path.to_path_buf(),
      language: self.language_name(),
      source: source.to_vec(),
      line_count: source.iter().filter(|&&b| b == b'\n').count() + 1,
      declarations: decls,
      error_count: 0,
      imports,
      object_properties,
      local_classes,
      inner_imports: Vec::new(),
      self_types: Vec::new(),
      calls,
    }
  }
}

/// The classes with a base declared inside a function; see
/// `ParseResult::local_classes`. A base whose first name a function around
/// the class binds (a parameter, a variable, a class or function) is
/// written `""`.
fn _local_classes<'a, D: Doc>(root: &Node<'a, D>) -> Vec<LocalClass> {
  const FUNCTIONS: &[&str] = &[
    "function_declaration",
    "function_expression",
    "function",
    "arrow_function",
    "generator_function_declaration",
    "generator_function",
    "method_definition",
  ];
  let mut bound: HashMap<(usize, usize), HashSet<String>> = HashMap::new();
  let mut out = Vec::new();
  if !root.text().contains("extends") {
    return out;
  }
  for c in root.dfs() {
    if !matches!(
      c.kind().as_ref(),
      "class_declaration" | "class" | "abstract_class_declaration"
    ) {
      continue;
    }
    let mut functions = Vec::new();
    let mut up = c.parent();
    while let Some(p) = up {
      if FUNCTIONS.contains(&p.kind().as_ref()) {
        functions.push(p.clone());
      }
      up = p.parent();
    }
    if functions.is_empty() {
      continue;
    }
    // TypeScript writes `extends_clause` in the heritage, JavaScript the
    // base alone; `implements` names no base.
    let mut bases = Vec::new();
    for h in c.children().filter(|h| h.kind() == "class_heritage") {
      for e in h.children().filter(|e| e.is_named()) {
        match e.kind().as_ref() {
          "implements_clause" => {}
          "extends_clause" => bases.extend(
            e.children()
              .filter(|v| v.is_named() && v.kind() != "type_arguments")
              .map(|v| v.text().to_string()),
          ),
          _ => bases.push(e.text().to_string()),
        }
      }
    }
    if bases.is_empty() {
      continue;
    }
    let bases = bases
      .into_iter()
      .map(|b| {
        let head = b
          .split(['.', '<', '('])
          .next()
          .unwrap_or(&b)
          .trim()
          .to_string();
        let local = functions.iter().any(|f| {
          let r = f.range();
          bound
            .entry((r.start, r.end))
            .or_insert_with(|| _function_bindings(f))
            .contains(&head)
        });
        if local {
          String::new()
        } else {
          b
        }
      })
      .collect();
    let methods = c
      .field("body")
      .map(|body| {
        body
          .children()
          .filter(|m| m.kind() == "method_definition")
          .filter_map(|m| m.field("name").map(|n| n.text().to_string()))
          .collect()
      })
      .unwrap_or_default();
    out.push(LocalClass {
      bases,
      methods,
      base_imports: Vec::new(),
    });
  }
  out
}

/// The names a function binds: its parameters, and the variables,
/// classes and functions declared anywhere in it.
fn _function_bindings<'a, D: Doc>(f: &Node<'a, D>) -> HashSet<String> {
  let mut out = HashSet::new();
  crate::adapters::base::walk_preorder(f, |n| {
    let name = match n.kind().as_ref() {
      "variable_declarator" | "class_declaration" | "function_declaration" => n.field("name"),
      "required_parameter" | "optional_parameter" => n.field("pattern"),
      "formal_parameters" => {
        out.extend(
          n.children()
            .filter(|p| p.kind() == "identifier")
            .map(|p| p.text().to_string()),
        );
        None
      }
      _ => None,
    };
    if let Some(name) = name.filter(|x| x.kind() == "identifier" || x.kind() == "type_identifier") {
      out.insert(name.text().to_string());
    }
    true
  });
  out
}

fn _walk_module<'a, D: Doc>(node: &Node<'a, D>, src: &[u8], out: &mut Vec<Declaration>) {
  for child in node.children() {
    if !child.is_named() {
      continue;
    }
    if let Some(decl) = _node_to_decl(&child, src, false, false) {
      out.push(decl);
    }
  }
}

/// The declaration `node`. Its calls start with those that run where it stands: in its
/// decorators, and in the base and the `static { … }` blocks of a class (#333).
fn _node_to_decl<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  _inside_class: bool,
  _inside_interface: bool,
) -> Option<Declaration> {
  let mut decl = _node_to_decl_alone(node, src, _inside_class, _inside_interface)?;
  let base = node.children().find(|c| c.kind() == "class_heritage");
  let body = node.field("body").filter(|b| b.kind() == "class_body");
  let blocks = body.iter().flat_map(|b| b.children().collect::<Vec<_>>());
  let blocks = blocks.filter(|c| c.kind() == "class_static_block");
  let parts = _decorators(node).into_iter().chain(base).chain(blocks);
  let mut calls: Vec<_> = parts.flat_map(|p| _calls_of(&p, &p, src)).collect();
  calls.append(&mut decl.calls);
  decl.calls = calls;
  Some(decl)
}

fn _node_to_decl_alone<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  _inside_class: bool,
  _inside_interface: bool,
) -> Option<Declaration> {
  let kind = node.kind();

  if kind == "export_statement" {
    let export_decorators = _decorator_texts(node);
    for inner in node.children() {
      if !inner.is_named() {
        continue;
      }
      // `export declare class/function/...` — the `declare` keyword
      // wraps the real decl in an `ambient_declaration` node. Step
      // through it so we still emit the inner decl.
      let effective = if inner.kind() == "ambient_declaration" {
        inner
          .children()
          .find(|c| c.is_named() && _is_handled_top_level(c.kind().as_ref()))
          .unwrap_or_else(|| inner.clone())
      } else {
        inner.clone()
      };
      if _is_handled_top_level(effective.kind().as_ref()) {
        if let Some(mut decl) = _node_to_decl(&effective, src, _inside_class, _inside_interface) {
          decl.start_byte = node.range().start;
          decl.start_line = node.start_pos().line() + 1;
          let ds_byte = _leading_doc_start_byte(node).unwrap_or(node.range().start);
          decl.doc_start_byte = ds_byte;
          decl.docs = _collect_docs(node);

          if !export_decorators.is_empty() {
            let mut new_attrs = export_decorators.clone();
            new_attrs.extend(decl.attrs);
            decl.attrs = new_attrs;
          }

          decl.signature = match effective.kind().as_ref() {
            "lexical_declaration" | "variable_declaration" => {
              let export = node.range().start..effective.range().start;
              collapse_ws(&(without_comments(node, export, src) + &decl.signature))
            }
            _ => _signature_from_range(node, src, &effective),
          };
          return Some(decl);
        }
      }
    }
    return None;
  }

  if kind == "class_declaration" || kind == "abstract_class_declaration" {
    return Some(_class_to_decl(node, src));
  }
  if kind == "interface_declaration" {
    return Some(_interface_to_decl(node, src));
  }
  if kind == "enum_declaration" {
    return Some(_enum_to_decl(node, src));
  }
  if kind == "type_alias_declaration" {
    return Some(_type_alias_to_decl(node, src));
  }
  if kind == "function_declaration" || kind == "function_signature" {
    return Some(_function_to_decl(node, src, false));
  }

  if kind == "lexical_declaration" || kind == "variable_declaration" {
    return _lexical_to_decl(node, src);
  }

  if kind == "method_definition" {
    return _method_to_decl(node, src);
  }
  // JavaScript's has no `public_`.
  if kind == "public_field_definition" || kind == "field_definition" {
    return _class_field_to_decl(node, src);
  }

  if kind == "property_signature" {
    return _property_signature_to_decl(node, src);
  }
  if kind == "method_signature" || kind == "construct_signature" || kind == "call_signature" {
    return _method_signature_to_decl(node, src);
  }
  if kind == "index_signature" {
    return None;
  }

  if kind == "property_identifier" || kind == "enum_assignment" {
    return _enum_member_to_decl(node, src);
  }

  None
}

fn _is_handled_top_level(kind: &str) -> bool {
  matches!(
    kind,
    "class_declaration"
      | "abstract_class_declaration"
      | "interface_declaration"
      | "enum_declaration"
      | "type_alias_declaration"
      | "function_declaration"
      | "function_signature"
      | "lexical_declaration"
      | "variable_declaration"
  )
}

fn _class_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Declaration {
  let name = field_text(node, "name").unwrap_or_else(|| "?".to_string());
  let bases = _class_bases(node, src);
  let attrs = _decorator_texts(node);
  let docs = _collect_docs(node);

  let signature = _class_signature(node, src);

  let mut children = Vec::new();
  if let Some(body) = node.field("body") {
    for c in body.children() {
      if !c.is_named() {
        continue;
      }
      if let Some(d) = _node_to_decl(&c, src, true, false) {
        children.push(d);
      }
    }
  }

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
    visibility: "public".to_string(),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: _leading_doc_start_byte(node).unwrap_or(range.start),
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children,
    calls: Vec::new(),
  }
}

fn _interface_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Declaration {
  let name = field_text(node, "name").unwrap_or_else(|| "?".to_string());
  let bases = _interface_bases(node, src);
  let docs = _collect_docs(node);

  let body = node.field("body");
  let mut children = Vec::new();
  if let Some(b) = &body {
    for c in b.children() {
      if !c.is_named() {
        continue;
      }
      if let Some(d) = _node_to_decl(&c, src, false, true) {
        children.push(d);
      }
    }
  }

  let signature = _head_text(node, src, body.as_ref());
  let range = node.range();
  Declaration {
    kind: DeclarationKind::Interface,
    name,
    signature,
    bases,
    attrs: Vec::new(),
    docs,
    docs_inside: false,
    group: None,
    visibility: "public".to_string(),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: _leading_doc_start_byte(node).unwrap_or(range.start),
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children,
    calls: Vec::new(),
  }
}

fn _enum_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Declaration {
  let name = field_text(node, "name").unwrap_or_else(|| "?".to_string());
  let docs = _collect_docs(node);
  let body = node.field("body");

  let mut children = Vec::new();
  if let Some(b) = &body {
    for c in b.children() {
      if !c.is_named() {
        continue;
      }
      if let Some(d) = _node_to_decl(&c, src, false, false) {
        children.push(d);
      }
    }
  }

  let signature = _head_text(node, src, body.as_ref());
  let range = node.range();
  Declaration {
    kind: DeclarationKind::Enum,
    name,
    signature,
    bases: Vec::new(),
    attrs: Vec::new(),
    docs,
    docs_inside: false,
    group: None,
    visibility: "public".to_string(),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: _leading_doc_start_byte(node).unwrap_or(range.start),
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children,
    calls: Vec::new(),
  }
}

fn _enum_member_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  let name = if node.kind() == "enum_assignment" {
    node
      .field("name")
      .or_else(|| node.children().find(|c| c.is_named()))
      .map(|n| n.text().into_owned())
  } else {
    Some(node.text().into_owned())
  }?;

  let sig = collapse_ws(&without_comments(node, node.range(), src));
  let range = node.range();
  let value = node.field("value");
  let calls = value.map_or_else(Vec::new, |v| _calls_of(&v, &v, src));
  Some(Declaration {
    kind: DeclarationKind::EnumMember,
    name,
    signature: sig,
    bases: Vec::new(),
    attrs: Vec::new(),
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

fn _type_alias_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Declaration {
  let name = field_text(node, "name").unwrap_or_else(|| "?".to_string());
  let sig = collapse_ws(&without_comments(node, node.range(), src))
    .trim_end_matches(';')
    .to_string();
  let range = node.range();
  Declaration {
    kind: DeclarationKind::Field,
    name,
    signature: sig,
    bases: Vec::new(),
    attrs: Vec::new(),
    docs: _collect_docs(node),
    docs_inside: false,
    group: None,
    visibility: "public".to_string(),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: _leading_doc_start_byte(node).unwrap_or(range.start),
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls: Vec::new(),
  }
}

fn _function_to_decl<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  inside_class: bool,
) -> Declaration {
  let name = field_text(node, "name").unwrap_or_else(|| "?".to_string());
  let sig = _function_signature(node, src);
  let docs = _collect_docs(node);

  let kind = if inside_class {
    DeclarationKind::Method
  } else {
    DeclarationKind::Function
  };
  let visibility = _visibility_for_name(&name);

  let range = node.range();
  let mut calls = Vec::new();
  if let Some(body) = node.field("body") {
    calls = _calls_of(node, &body, src);
  }
  Declaration {
    kind,
    name,
    signature: sig,
    bases: Vec::new(),
    attrs: Vec::new(),
    docs,
    docs_inside: false,
    group: None,
    visibility,
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: _leading_doc_start_byte(node).unwrap_or(range.start),
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls,
  }
}

fn _method_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  let name = field_text(node, "name")?;
  let kind = if name == "constructor" {
    DeclarationKind::Constructor
  } else {
    DeclarationKind::Method
  };
  let sig = _function_signature(node, src);
  let docs = _collect_docs(node);

  let mut visibility = _visibility_from_modifiers(node, src);
  if visibility.is_empty() {
    visibility = _visibility_for_name(&name);
  }
  if visibility.is_empty() {
    visibility = "public".to_string();
  }

  let attrs = _decorator_texts(node);
  let range = node.range();
  let mut calls = Vec::new();
  if let Some(body) = node.field("body") {
    calls = _calls_of(node, &body, src);
  }
  Some(Declaration {
    kind,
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
    doc_start_byte: _leading_doc_start_byte(node).unwrap_or(range.start),
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls,
  })
}

fn _method_signature_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  let name = field_text(node, "name")?;
  let sig = collapse_ws(&without_comments(node, node.range(), src))
    .trim_end_matches(';')
    .to_string();
  let range = node.range();
  Some(Declaration {
    kind: DeclarationKind::Method,
    name,
    signature: sig,
    bases: Vec::new(),
    attrs: Vec::new(),
    docs: _collect_docs(node),
    docs_inside: false,
    group: None,
    visibility: "public".to_string(),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: _leading_doc_start_byte(node).unwrap_or(range.start),
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls: Vec::new(),
  })
}

/// The function that the `value` of a variable or a field is, and its body, past parentheses
/// and a cast: `(() => 1) as Handler`.
fn _ts_function<'a, D: Doc>(value: &Node<'a, D>) -> Option<(Node<'a, D>, Node<'a, D>)> {
  let bare = _ts_bare(value, false);
  let is_one = matches!(
    bare.kind().as_ref(),
    "arrow_function" | "function_expression" | "function" | "generator_function"
  );
  let body = bare.field("body").filter(|_| is_one)?;
  Some((bare, body))
}

/// What stands in `node` from `start` to the body of the `function` that `value` is:
/// `run = (at) =>`.
fn _ts_function_head<'a, D: Doc>(
  node: &Node<'a, D>,
  start: usize,
  value: &Node<'a, D>,
  (function, body): &(Node<'a, D>, Node<'a, D>),
  src: &[u8],
) -> String {
  let parts = [
    start..value.range().start,
    function.range().start..body.range().start,
  ];
  let text = parts.map(|part| without_comments(node, part, src));
  collapse_ws(&text.concat())
    .trim_end_matches('{')
    .trim()
    .to_string()
}

/// A field of a class. One that holds a function is a method: `run = () => { … }`.
fn _class_field_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  // JavaScript has the name as `property`.
  let name = field_text(node, "name").or_else(|| field_text(node, "property"))?;
  let value = node.field("value");
  let function = value.as_ref().and_then(_ts_function);
  let decorators = node.children().filter(|c| c.kind() == "decorator");
  let start = decorators
    .last()
    .map_or(node.range().start, |d| d.range().end);
  let signature = match (&value, &function) {
    (Some(value), Some(function)) => _ts_function_head(node, start, value, function, src),
    _ => {
      let text = collapse_ws(&without_comments(node, start..node.range().end, src));
      let end = text.find(" = ").unwrap_or(text.len());
      text[..end].trim_end_matches(';').to_string()
    }
  };
  let calls = match (&value, &function) {
    (_, Some((function, body))) => _calls_of(function, body, src),
    (Some(value), None) => _calls_of(value, value, src),
    _ => Vec::new(),
  };

  let mut visibility = _visibility_from_modifiers(node, src);
  if visibility.is_empty() {
    visibility = _visibility_for_name(&name);
  }
  if visibility.is_empty() {
    visibility = "public".to_string();
  }

  let range = node.range();
  Some(Declaration {
    kind: match function {
      Some(_) => DeclarationKind::Method,
      None => DeclarationKind::Field,
    },
    name,
    signature,
    bases: Vec::new(),
    attrs: _decorator_texts(node),
    docs: _collect_docs(node),
    docs_inside: false,
    group: None,
    visibility,
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: _leading_doc_start_byte(node).unwrap_or(range.start),
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls,
  })
}

fn _property_signature_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  let name = field_text(node, "name")?;
  let sig = collapse_ws(&without_comments(node, node.range(), src))
    .trim_end_matches(&[';', ','][..])
    .to_string();
  let range = node.range();
  Some(Declaration {
    kind: DeclarationKind::Field,
    name,
    signature: sig,
    bases: Vec::new(),
    attrs: Vec::new(),
    docs: _collect_docs(node),
    docs_inside: false,
    group: None,
    visibility: "public".to_string(),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: _leading_doc_start_byte(node).unwrap_or(range.start),
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls: Vec::new(),
  })
}

fn _lexical_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  let mut declarators = node
    .children()
    .filter(|c| c.kind() == "variable_declarator");
  let d = declarators.next()?;
  let name_node = d.field("name")?;
  if name_node.kind() != "identifier" {
    return None;
  }
  let name = name_node.text().into_owned();
  let docs = _collect_docs(node);
  let value = d.field("value");

  if let Some(v) = &value {
    if let Some(function) = _ts_function(v) {
      let sig = _ts_function_head(node, node.range().start, v, &function, src);
      let calls = _calls_of(&function.0, &function.1, src);

      let range = node.range();
      return Some(Declaration {
        kind: DeclarationKind::Function,
        name: name.clone(),
        signature: sig,
        bases: Vec::new(),
        attrs: Vec::new(),
        docs,
        docs_inside: false,
        group: None,
        visibility: _visibility_for_name(&name),
        start_line: node.start_pos().line() + 1,
        end_line: node.end_pos().line() + 1,
        start_byte: range.start,
        end_byte: range.end,
        doc_start_byte: _leading_doc_start_byte(node).unwrap_or(range.start),
        native_kind: None,
        modifiers: Vec::new(),
        deprecated: false,
        children: Vec::new(),
        calls,
      });
    }
  }

  let sig = collapse_ws(&without_comments(node, node.range(), src))
    .trim_end_matches(';')
    .to_string();
  let range = node.range();
  Some(Declaration {
    kind: DeclarationKind::Field,
    name: name.clone(),
    signature: sig,
    bases: Vec::new(),
    attrs: Vec::new(),
    docs,
    docs_inside: false,
    group: None,
    visibility: _visibility_for_name(&name),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: _leading_doc_start_byte(node).unwrap_or(range.start),
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls: _calls_of(node, node, src),
  })
}

fn _function_signature<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> String {
  let body = node.field("body");
  let end = body.map(|b| b.range().start).unwrap_or(node.range().end);
  let text = without_comments(node, node.range().start..end, src);
  let text = _strip_leading_decorators(&text);
  collapse_ws(&text)
    .trim_end_matches(&[' ', '{', ';'][..])
    .to_string()
}

fn _class_signature<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> String {
  let body = node.field("body");
  let end = body.map(|b| b.range().start).unwrap_or(node.range().end);
  let text = without_comments(node, node.range().start..end, src);
  let text = _strip_leading_decorators(&text);
  collapse_ws(&text)
    .trim_end_matches(&[' ', '{'][..])
    .to_string()
}

fn _head_text<'a, D: Doc>(node: &Node<'a, D>, src: &[u8], body: Option<&Node<'a, D>>) -> String {
  let end = body.map(|b| b.range().start).unwrap_or(node.range().end);
  let text = without_comments(node, node.range().start..end, src);
  collapse_ws(&text)
    .trim_end_matches(&[' ', '{'][..])
    .to_string()
}

fn _strip_leading_decorators(text: &str) -> String {
  let mut s = text.trim_start();
  while s.starts_with('@') {
    if let Some(nl) = s.find('\n') {
      s = s[nl + 1..].trim_start();
    } else {
      break;
    }
  }
  s.to_string()
}

/// The complete spelling of each superclass and implemented interface.
fn _class_bases<'a, D: Doc>(node: &Node<'a, D>, _src: &[u8]) -> Vec<String> {
  let mut out = Vec::new();
  for heritage in node.children().filter(|c| c.kind() == "class_heritage") {
    for clause in heritage
      .children()
      .filter(|c| c.is_named() && c.kind() != "comment")
    {
      match clause.kind().as_ref() {
        "extends_clause" => {
          for value in clause.field_children("value") {
            let Some(mut base) = _heritage_expr_text(&value) else {
              continue;
            };
            // TypeScript puts superclass `type_arguments` beside `value`, so
            // descending blindly emitted `<T>` as a separate base.
            if let Some(arguments) = value
              .next_all()
              .find(|next| next.kind() != "comment")
              .filter(|next| next.kind() == "type_arguments")
            {
              base.push_str(&collapse_ws(&arguments.text()));
            }
            out.push(base);
          }
        }
        "implements_clause" => {
          for interface in clause
            .children()
            .filter(|c| c.is_named() && c.kind() != "comment")
          {
            let t = collapse_ws(&interface.text())
              .trim_end_matches(',')
              .to_string();
            if !t.is_empty() {
              out.push(t);
            }
          }
        }
        // JavaScript has no `extends_clause`: the base expression sits
        // directly under `class_heritage` (#304).
        _ => {
          if let Some(base) = _heritage_expr_text(&clause) {
            out.push(base);
          }
        }
      }
    }
  }
  out
}

fn _heritage_expr_text<'a, D: Doc>(node: &Node<'a, D>) -> Option<String> {
  let mut inner = node.clone();
  while inner.kind() == "parenthesized_expression" {
    let kid = inner
      .children()
      .find(|c| c.is_named() && c.kind() != "comment");
    let Some(c) = kid else {
      break;
    };
    inner = c;
  }
  // `extends null` is a class without a base.
  if !inner.is_named() || matches!(&*inner.kind(), "comment" | "null") {
    return None;
  }
  let text: String = if inner.kind() == "member_expression" {
    let parts = inner.children().filter(|c| c.kind() != "comment");
    parts.map(|c| c.text().to_string()).collect()
  } else {
    inner.text().to_string()
  };
  let t = collapse_ws(&text).trim_end_matches(',').to_string();
  (!t.is_empty()).then_some(t)
}

fn _interface_bases<'a, D: Doc>(node: &Node<'a, D>, _src: &[u8]) -> Vec<String> {
  let mut out = Vec::new();
  for child in node.children() {
    if child.kind() == "extends_type_clause" {
      for inner in child.children() {
        if !inner.is_named() {
          continue;
        }
        let t = collapse_ws(&inner.text()).trim_end_matches(',').to_string();
        if !t.is_empty() {
          out.push(t);
        }
      }
    }
  }
  out
}

/// The decorators of `node`: those before it, as a class body holds them, and
/// its own.
fn _decorators<'a, D: Doc>(node: &Node<'a, D>) -> Vec<Node<'a, D>> {
  let mut out = Vec::new();
  walk_back(
    node,
    |k| k == "decorator",
    |s| {
      out.push(s.clone());
      true
    },
  );
  out.reverse();
  out.extend(node.children().filter(|c| c.kind() == "decorator"));
  out
}

fn _decorator_texts<'a, D: Doc>(node: &Node<'a, D>) -> Vec<String> {
  let decorators = _decorators(node).into_iter();
  decorators.map(|d| collapse_ws(&d.text())).collect()
}

fn _signature_from_range<'a, D: Doc>(
  outer: &Node<'a, D>,
  src: &[u8],
  inner: &Node<'a, D>,
) -> String {
  let body = inner.field("body");
  let end = body.map(|b| b.range().start).unwrap_or(inner.range().end);
  let text = without_comments(outer, outer.range().start..end, src);
  let text = _strip_leading_decorators(&text);
  collapse_ws(&text)
    .trim_end_matches(&[' ', '{', ';'][..])
    .to_string()
}

fn _visibility_from_modifiers<'a, D: Doc>(node: &Node<'a, D>, _src: &[u8]) -> String {
  for c in node.children() {
    if c.kind() == "accessibility_modifier" {
      let t = c.text().trim().to_string();
      if t == "public" || t == "protected" || t == "private" {
        return t;
      }
    }
  }
  // JavaScript has the name of a field as `property`.
  let name = node.field("name").or_else(|| node.field("property"));
  match name.is_some_and(|n| n.kind() == "private_property_identifier") {
    true => "private".to_string(),
    false => String::new(),
  }
}

fn _visibility_for_name(name: &str) -> String {
  if name.starts_with('_') {
    "private".to_string()
  } else {
    String::new()
  }
}

fn _collect_docs<'a, D: Doc>(node: &Node<'a, D>) -> Vec<String> {
  let mut docs = Vec::new();
  walk_back(
    node,
    |k| k == "comment",
    |s| {
      docs.push(s.text().into_owned());
      true
    },
  );
  docs.reverse();
  docs
}

fn _leading_doc_start_byte<'a, D: Doc>(node: &Node<'a, D>) -> Option<usize> {
  let mut first = None;
  walk_back(
    node,
    |k| k == "comment",
    |s| {
      first = Some(s.range().start);
      true
    },
  );
  first
}

// ---------------------------------------------------------------------------
// Call-site extraction
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Receiver types (#277)
// ---------------------------------------------------------------------------

/// The types the syntax gives the names a function binds, for
/// `CallSite::receiver_type`: a parameter or a local with an annotation, a
/// local initialized with `new Foo(…)`, `this` in a class (the class), and
/// `this.f` for a field the class declares with a type or a `new`
/// initializer, or a constructor parameter property. Any other binding (a
/// callback parameter, a loop or `catch` variable, a local of another
/// value) binds the name with no type. `func` is the function node (a
/// declaration, a method, or the arrow a `const` holds).
///
/// What an inner function or a method of a local class or an object binds is its
/// own, on its lines.
fn _receiver_types<'a, D: Doc>(
  func: &Node<'a, D>,
  body: &Node<'a, D>,
) -> super::base::ReceiverTypes {
  let OwnTypes {
    types: mut out,
    mut nested,
    local_classes,
  } = _own_types(func, body);
  while let Some(f) = nested.pop() {
    let Some(body) = f.field("body") else {
      continue;
    };
    let mut inner = _own_types(&f, &body);
    match _ts_enclosing_class(&f) {
      // `settle` names the `this` of a local class so. What the class it
      // extends has, it has too.
      Some(class) => {
        inner.types.bind("(this)", _ts_base(&class));
        inner.types.bind("(super)", _ts_base(&class));
      }
      None => {
        inner.types.bind("this", None);
        inner.types.bind("(this)", None);
      }
    }
    inner.types.forget_heads(&inner.local_classes);
    out.nest(&f, inner.types);
    nested.extend(inner.nested);
  }
  out.forget_heads(&local_classes);
  out
}

/// What one function binds itself, with its callbacks.
struct OwnTypes<'a, D: Doc> {
  types: super::base::ReceiverTypes,
  /// The inner functions directly in it, and the methods of its classes and
  /// object literals.
  nested: Vec<Node<'a, D>>,
  /// The classes and functions its body declares, which name no type of the
  /// project.
  local_classes: Vec<String>,
}

/// [`_receiver_types`] of `func` alone.
fn _own_types<'a, D: Doc>(func: &Node<'a, D>, body: &Node<'a, D>) -> OwnTypes<'a, D> {
  let mut out = super::base::ReceiverTypes::default();
  let mut nested = Vec::new();
  let mut local_classes = Vec::new();
  let generics = _ts_generics(func);
  let ty = |t: &Node<'a, D>| _ts_type_name(t, &generics);
  if let Some(params) = func.field("parameters") {
    _ts_bind_params(&mut out, &params, &ty);
  } else if let Some(param) = func.field("parameter") {
    // An arrow's one unparenthesized parameter (`a => a.run()`).
    _ts_bind_pattern(&mut out, &param, None);
  }
  let outer = _ts_outer_names(func, body);
  // The first names of the classes the body constructs (`Make` of
  // `new Make()`).
  let mut called = HashSet::new();
  let mut plain = Vec::new();
  crate::adapters::base::walk_preorder(body, |n| {
    match n.kind().as_ref() {
      "class_declaration"
      | "interface_declaration"
      | "type_alias_declaration"
      | "enum_declaration" => {
        if let Some(name) = n.field("name") {
          local_classes.push(name.text().to_string());
          out.bind(&name.text(), None);
        }
        _functions_in(n, &mut nested);
        return false;
      }
      // A function the body declares binds its name again.
      "function_declaration" | "generator_function_declaration" => {
        if let Some(name) = n.field("name") {
          local_classes.push(name.text().to_string());
          out.bind(&name.text(), None);
        }
        nested.push(n.clone());
        return false;
      }
      "class" => {
        _functions_in(n, &mut nested);
        return false;
      }
      "module_declaration" => return false,
      "variable_declarator" => {
        let t = match n.field("type") {
          Some(t) => ty(&t),
          None => {
            let t = n.field("value").and_then(|v| _ts_new_type(&v));
            called.extend(
              t.as_ref()
                .and_then(|t| t.split('.').next())
                .map(str::to_string),
            );
            t
          }
        };
        if let Some(name) = n.field("name") {
          // A `let` or `const` in an inner block hides a name of an outer
          // scope in the block only: after the block the name is the
          // outer one, so it has no type. So does any declaration in a
          // nested function (`var x` in a callback), in that function.
          let hides = (_ts_block_local(n, body) || _ts_in_nested_function(n, body))
            && _ts_pattern_names(&name)
              .iter()
              .any(|x| outer.iter().any(|names| names.contains(x)));
          _ts_bind_pattern(&mut out, &name, if hides { None } else { t });
        }
      }
      // An object's method has a `this` of its own, and its own names.
      "method_definition" => {
        plain.push(n.clone());
        nested.push(n.clone());
        return false;
      }
      "arrow_function" | "function_expression" | "function" | "generator_function" => {
        // A plain function has a `this` of its own; an arrow keeps the one
        // around it.
        if n.kind() != "arrow_function" && !_ts_is_given_this(n) {
          plain.push(n.clone());
        }
        // A callback's parameters bind in its lines only.
        let params = n.field("parameters").or_else(|| n.field("parameter"));
        if let Some(params) = params {
          crate::adapters::base::walk_preorder(&params, |c| {
            if matches!(
              c.kind().as_ref(),
              "identifier" | "shorthand_property_identifier_pattern"
            ) {
              out.bind_in(n, &c.text(), None);
            }
            !matches!(c.kind().as_ref(), "type_annotation" | "default_value")
          });
        }
      }
      // A name assigned again is bound again (`x = other`), so a name of
      // two types has none. A destructuring assignment (`[x] = xs`,
      // `({ x } = o)`) binds each of its names with no type.
      "assignment_expression" => match n.field("left") {
        Some(left) if left.kind() == "identifier" => {
          let t = n.field("right").and_then(|v| _ts_new_type(&v));
          called.extend(
            t.as_ref()
              .and_then(|t| t.split('.').next())
              .map(str::to_string),
          );
          out.bind(&left.text(), t);
        }
        Some(left) if matches!(left.kind().as_ref(), "array_pattern" | "object_pattern") => {
          for name in _ts_pattern_names(&left) {
            out.bind(&name, None);
          }
        }
        _ => {}
      },
      // `x &&= y`, `x ??= y` and `x += y` may leave another value in `x`.
      "augmented_assignment_expression" => {
        if let Some(left) = n.field("left").filter(|l| l.kind() == "identifier") {
          out.bind(&left.text(), None);
        }
      }
      "for_in_statement" => {
        if let Some(left) = n.field("left") {
          _ts_bind_pattern(&mut out, &left, None);
        }
      }
      "catch_clause" => {
        if let Some(p) = n.field("parameter") {
          _ts_bind_pattern(&mut out, &p, None);
        }
      }
      _ => {}
    }
    true
  });
  if let Some(class) = _ts_enclosing_class(func) {
    out.bind("this", class.field("name").map(|n| n.text().to_string()));
    let class_generics = _ts_generics(&class);
    for (field, t) in _ts_class_fields_once(&class, &class_generics) {
      out.bind(&format!("this.{field}"), t);
    }
    for f in &plain {
      out.bind_in(f, "this", None);
      out.bind_in(f, "(this)", None);
    }
  }
  // A class name the function constructs and binds again (`const Make =
  // factory`, a parameter `Make`, a callback's parameter `Make`) may hold
  // anything, so `new Make()` constructs no known type.
  local_classes.extend(
    out
      .all_names()
      .filter(|n| called.contains(*n))
      .map(str::to_string),
  );
  OwnTypes {
    types: out,
    nested,
    local_classes,
  }
}

/// The functions at or below `node` that no other one is around.
fn _functions_in<'a, D: Doc>(node: &Node<'a, D>, out: &mut Vec<Node<'a, D>>) {
  crate::adapters::base::walk_preorder(node, |n| {
    let is_function = n.kind() == "arrow_function" || _ts_binds_this(&n.kind());
    out.extend(is_function.then(|| n.clone()));
    !is_function
  });
}

/// The class that `class` extends, as written.
fn _ts_base<'a, D: Doc>(class: &Node<'a, D>) -> Option<String> {
  let heritage = class.children().find(|c| c.kind() == "class_heritage")?;
  let clause = heritage.children().find(|c| c.kind() == "extends_clause");
  // JavaScript has the base right in the heritage.
  let names = clause.unwrap_or(heritage);
  let base = names
    .children()
    .find(|c| matches!(c.kind().as_ref(), "identifier" | "member_expression"))?;
  Some(collapse_ws(&base.text()).to_string())
}

fn _ts_bind_params<'a, D: Doc>(
  out: &mut super::base::ReceiverTypes,
  params: &Node<'a, D>,
  ty: &dyn Fn(&Node<'a, D>) -> Option<String>,
) {
  for p in params.children() {
    if matches!(
      p.kind().as_ref(),
      "required_parameter" | "optional_parameter"
    ) {
      let t = p.field("type").and_then(|t| ty(&t));
      if let Some(pat) = p.field("pattern") {
        _ts_bind_pattern(out, &pat, t);
      }
    } else if matches!(
      p.kind().as_ref(),
      "identifier" | "object_pattern" | "array_pattern" | "rest_pattern"
    ) {
      // JavaScript writes a parameter with no `required_parameter` around it.
      _ts_bind_pattern(out, &p, None);
    } else if p.kind() == "assignment_pattern" {
      if let Some(left) = p.field("left") {
        _ts_bind_pattern(out, &left, None);
      }
    }
  }
}

/// Whether the declarator `n` is a `let` or `const` of an inner block of
/// `body`, not of the function's own scope.
fn _ts_block_local<'a, D: Doc>(n: &Node<'a, D>, body: &Node<'a, D>) -> bool {
  n.parent().is_some_and(|d| {
    d.kind() == "lexical_declaration" && d.parent().is_none_or(|b| b.range() != body.range())
  })
}

/// Whether the declarator `n` sits in a function nested in `body` (a
/// callback), whose scope its `var`, `let` or `const` binds.
fn _ts_in_nested_function<'a, D: Doc>(n: &Node<'a, D>, body: &Node<'a, D>) -> bool {
  let mut cur = n.parent();
  while let Some(p) = cur {
    if p.range() == body.range() {
      return false;
    }
    if matches!(
      p.kind().as_ref(),
      "arrow_function" | "function_expression" | "function" | "generator_function"
    ) {
      return true;
    }
    cur = p.parent();
  }
  false
}

/// The names that the pattern or the parameters `pat` bind or assign: not the object of
/// a member target (`a` of `[a.b] = xs`), a computed key, a type, a decorator, or a name
/// that a default reads (`d` of `[x = d] = xs`).
fn _ts_pattern_names<'a, D: Doc>(pat: &Node<'a, D>) -> Vec<String> {
  let (mut out, mut defaults) = (Vec::new(), Vec::new());
  crate::adapters::base::walk_preorder(pat, |n| {
    let is_in = |r: &std::ops::Range<usize>| r.contains(&n.range().start);
    if defaults.iter().any(is_in) {
      return false;
    }
    let default = match n.kind().as_ref() {
      "identifier" | "shorthand_property_identifier_pattern" => {
        out.push(n.text().to_string());
        return false;
      }
      "member_expression"
      | "subscript_expression"
      | "computed_property_name"
      | "type_annotation"
      | "decorator" => return false,
      "assignment_pattern" | "object_assignment_pattern" => n.field("right"),
      "required_parameter" | "optional_parameter" => n.field("value"),
      _ => None,
    };
    defaults.extend(default.map(|d| d.range()));
    true
  });
  out
}

/// The names bound outside the inner blocks of `func`'s `body`: its
/// parameters, the declarations of its own scope, and those of the
/// functions, blocks and module around it.
fn _ts_outer_names<'a, D: Doc>(func: &Node<'a, D>, body: &Node<'a, D>) -> Vec<Names> {
  let scope = |s: &Node<'a, D>, out: &mut HashSet<String>| {
    for p in ["parameters", "parameter"] {
      if let Some(p) = s.field(p) {
        out.extend(_ts_pattern_names(&p));
      }
    }
    for c in s.children() {
      let c = match c.kind().as_ref() {
        "export_statement" => match c.field("declaration") {
          Some(d) => d,
          None => continue,
        },
        _ => c,
      };
      match c.kind().as_ref() {
        "lexical_declaration" | "variable_declaration" => {
          for d in c.children().filter(|d| d.kind() == "variable_declarator") {
            if let Some(name) = d.field("name") {
              out.extend(_ts_pattern_names(&name));
            }
          }
        }
        "import_statement" => {
          if let Some(clause) = c.children().find(|k| k.kind() == "import_clause") {
            out.extend(_ts_pattern_names(&clause));
          }
        }
        _ => {
          if let Some(name) = c.field("name").filter(|n| {
            n.kind() == "identifier"
              || (n.kind() == "type_identifier"
                && matches!(
                  c.kind().as_ref(),
                  "class_declaration" | "abstract_class_declaration"
                ))
          }) {
            out.insert(name.text().to_string());
          }
        }
      }
    }
  };
  let mut own = HashSet::new();
  scope(func, &mut own);
  scope(body, &mut own);
  let mut out = vec![Names::new(own)];
  let mut n = func.parent();
  while let Some(cur) = n {
    // An enclosing scope gives each function in it the same names, so it
    // is read once per file: a read per function was quadratic in the
    // functions of a class or a module.
    let range = cur.range();
    let id = (range.start, range.end, cur.kind().to_string());
    let found = OUTER_NAMES.with(|c| c.borrow().get(&id).cloned());
    let names = found.unwrap_or_else(|| {
      #[cfg(test)]
      SCOPE_READS.with(|r| r.set(r.get() + 1));
      let mut names = HashSet::new();
      scope(&cur, &mut names);
      let names = Names::new(names);
      OUTER_NAMES.with(|c| c.borrow_mut().insert(id, names.clone()));
      names
    });
    out.push(names);
    n = cur.parent();
  }
  out
}

/// Bind the names a binding pattern binds: `t` for a plain name, none for
/// each name of a destructuring pattern.
fn _ts_bind_pattern<'a, D: Doc>(
  out: &mut super::base::ReceiverTypes,
  pat: &Node<'a, D>,
  t: Option<String>,
) {
  if pat.kind() == "identifier" {
    out.bind(&pat.text(), t);
    return;
  }
  crate::adapters::base::walk_preorder(pat, |n| {
    if matches!(
      n.kind().as_ref(),
      "identifier" | "shorthand_property_identifier_pattern"
    ) {
      out.bind(&n.text(), None);
    }
    true
  });
}

/// `Foo` for `new Foo(…)`, and `mod.Foo` for `new mod.Foo(…)`: the module
/// stays, so its import decides the type.
fn _ts_new_type<'a, D: Doc>(value: &Node<'a, D>) -> Option<String> {
  if value.kind() != "new_expression" {
    return None;
  }
  let c = value.field("constructor")?;
  match c.kind().as_ref() {
    "identifier" => Some(c.text().to_string()),
    "member_expression" => Some(collapse_ws(&c.text()).to_string()),
    _ => None,
  }
}

/// The class whose instance the `this` of a function is: a method, a field's
/// arrow, or a callback in one. An inner `function` has another, and so has the
/// method of an object literal.
fn _ts_enclosing_class<'a, D: Doc>(func: &Node<'a, D>) -> Option<Node<'a, D>> {
  let mut n = func.parent();
  let of_object = n.as_ref().is_some_and(|p| p.kind() == "object");
  if func.kind().ends_with("function_declaration") || of_object {
    return None;
  }
  while let Some(cur) = n {
    match cur.kind().as_ref() {
      "class_declaration" | "abstract_class_declaration" | "class" => return Some(cur),
      // `this` in a nested function or an object's method is not the class's.
      "function_declaration" | "function_expression" | "function" | "object" | "program" => {
        return None
      }
      _ => n = cur.parent(),
    }
  }
  None
}

/// The generic parameters of a function or a class.
fn _ts_generics<'a, D: Doc>(node: &Node<'a, D>) -> Vec<String> {
  let mut out = Vec::new();
  let mut n = Some(node.clone());
  while let Some(cur) = n {
    if let Some(tp) = cur.field("type_parameters") {
      for p in tp.children().filter(|c| c.kind() == "type_parameter") {
        if let Some(name) = p.field("name") {
          out.push(name.text().to_string());
        }
      }
    }
    n = cur.parent();
  }
  out
}

/// A class's fields with their types, by the class's byte range.
type ClassFields = std::collections::HashMap<(usize, usize), Vec<(String, Option<String>)>>;

thread_local! {
  /// [`_ts_class_fields`] of each class of the file being parsed. Every
  /// method of a class reads them, and a walk of the class per method was
  /// quadratic in its size. `parse` empties it before and after each file.
  static CLASS_FIELDS: std::cell::RefCell<ClassFields> = std::cell::RefCell::default();
  /// How many classes [`_ts_class_fields`] walked, which a test reads.
  #[cfg(test)]
  static CLASS_WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
  /// The names each enclosing scope of the file being parsed gives
  /// [`_ts_outer_names`], by the scope's byte range and kind. `parse`
  /// empties it before and after each file.
  static OUTER_NAMES: std::cell::RefCell<ScopeNames> = std::cell::RefCell::default();
  /// What the top of the file being parsed binds ([`_ts_file_names`]).
  static FILE_NAMES: std::cell::RefCell<FileNames> = std::cell::RefCell::default();
  /// How many enclosing scopes [`_ts_outer_names`] read, which a test
  /// reads.
  #[cfg(test)]
  static SCOPE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The names that one scope binds, shared by all in it.
type Names = std::rc::Rc<HashSet<String>>;

/// The names a scope binds, by the scope's byte range and kind.
type ScopeNames = HashMap<(usize, usize, String), Names>;

/// [`_ts_class_fields`], walked once per class of the file. The generics
/// are the class's own, so the class decides them.
fn _ts_class_fields_once<'a, D: Doc>(
  class: &Node<'a, D>,
  generics: &[String],
) -> Vec<(String, Option<String>)> {
  let range = class.range();
  let id = (range.start, range.end);
  if let Some(found) = CLASS_FIELDS.with(|c| c.borrow().get(&id).cloned()) {
    return found;
  }
  let found = _ts_class_fields(class, generics);
  CLASS_FIELDS.with(|c| c.borrow_mut().insert(id, found.clone()));
  found
}

/// The fields of `class` with their types: a field with an annotation or
/// a `new` initializer, and a constructor parameter property.
fn _ts_class_fields<'a, D: Doc>(
  class: &Node<'a, D>,
  generics: &[String],
) -> Vec<(String, Option<String>)> {
  #[cfg(test)]
  CLASS_WALKS.with(|w| w.set(w.get() + 1));
  let mut out = Vec::new();
  let Some(body) = class.field("body") else {
    return out;
  };
  for m in body.children() {
    match m.kind().as_ref() {
      // JavaScript's field is a `field_definition` with a `property`.
      "public_field_definition" | "field_definition" => {
        let Some(name) = m.field("name").or_else(|| m.field("property")) else {
          continue;
        };
        let t = match m.field("type") {
          Some(t) => _ts_type_name(&t, generics),
          None => m.field("value").and_then(|v| _ts_new_type(&v)),
        };
        out.push((name.text().to_string(), t));
      }
      "method_definition" if m.field("name").is_some_and(|n| n.text() == "constructor") => {
        let Some(params) = m.field("parameters") else {
          continue;
        };
        for p in params.children() {
          let property = p
            .children()
            .any(|c| matches!(c.kind().as_ref(), "accessibility_modifier" | "readonly"));
          if !property {
            continue;
          }
          if let Some(pat) = p.field("pattern").filter(|p| p.kind() == "identifier") {
            let t = p.field("type").and_then(|t| _ts_type_name(&t, generics));
            out.push((pat.text().to_string(), t));
          }
        }
      }
      _ => {}
    }
  }
  // A method that assigns a typed field again (`this.conn = new Bar()`)
  // binds it once more, so a field of two types has none. An assignment
  // gives no field a type of its own.
  let typed: Vec<String> = out.iter().map(|(n, _)| n.clone()).collect();
  let mut again = Vec::new();
  // The names each member binds, by its byte range: a class name it binds
  // again (`reset(Client) { this.f = new Client(); }`) may hold any class,
  // so `new Client()` there gives the field no type.
  let mut bound: std::collections::HashMap<(usize, usize), Vec<String>> =
    std::collections::HashMap::new();
  let mut rebinds = |n: &Node<'a, D>, t: &str| {
    let head = t.split('.').next().unwrap_or(t);
    let mut member = n.clone();
    while let Some(p) = member.parent() {
      if p.range() == body.range() {
        break;
      }
      member = p;
    }
    let range = member.range();
    bound
      .entry((range.start, range.end))
      .or_insert_with(|| _ts_bound_names(&member))
      .iter()
      .any(|b| b == head)
  };
  crate::adapters::base::walk_preorder(&body, |n| {
    match n.kind().as_ref() {
      "class" | "class_declaration" | "function_declaration" | "function_expression" => {
        return n.range() == body.range();
      }
      // `for (this.f of xs)` writes each element to the field, also
      // through a destructuring (`for ([this.f] of xs)`): no known type.
      "for_in_statement" => {
        if let Some(left) = n.field("left") {
          crate::adapters::base::walk_preorder(&left, |m| {
            _ts_this_field_written(m, &typed, None, &mut again);
            true
          });
        }
      }
      "assignment_expression" | "augmented_assignment_expression" => {
        let Some(left) = n.field("left") else {
          return true;
        };
        // `this.f &&= …` may leave another value in `f`, and a
        // destructuring (`[this.f] = …`) gives it a value of no known
        // type: neither gives a type.
        if matches!(left.kind().as_ref(), "array_pattern" | "object_pattern") {
          crate::adapters::base::walk_preorder(&left, |m| {
            _ts_this_field_written(m, &typed, None, &mut again);
            true
          });
        } else {
          let t = (n.kind() == "assignment_expression")
            .then(|| n.field("right").and_then(|v| _ts_new_type(&v)))
            .flatten()
            .filter(|t| !rebinds(n, t));
          _ts_this_field_written(&left, &typed, t, &mut again);
        }
      }
      _ => {}
    }
    true
  });
  out.extend(again);
  out
}

/// The names a class member binds anywhere in it, its nested functions
/// included: parameters, declarations, `catch` and loop variables, and a
/// name it assigns (`Make = other`).
fn _ts_bound_names<'a, D: Doc>(member: &Node<'a, D>) -> Vec<String> {
  let mut out = Vec::new();
  crate::adapters::base::walk_preorder(member, |n| {
    match n.kind().as_ref() {
      "formal_parameters" => {
        out.extend(_ts_pattern_names(n));
        return false;
      }
      "arrow_function" => {
        if let Some(p) = n.field("parameter") {
          out.extend(_ts_pattern_names(&p));
        }
      }
      "variable_declarator" => {
        if let Some(name) = n.field("name") {
          out.extend(_ts_pattern_names(&name));
        }
      }
      "function_declaration"
      | "generator_function_declaration"
      | "function_expression"
      | "generator_function"
      | "class_declaration"
      | "class" => {
        if let Some(name) = n.field("name") {
          out.push(name.text().to_string());
        }
      }
      "catch_clause" => {
        if let Some(p) = n.field("parameter") {
          out.extend(_ts_pattern_names(&p));
        }
      }
      "for_in_statement" => {
        if let Some(left) = n.field("left") {
          out.extend(_ts_pattern_names(&left));
        }
      }
      "assignment_expression" => {
        if let Some(left) = n.field("left").filter(|l| l.kind() == "identifier") {
          out.push(left.text().to_string());
        }
      }
      _ => {}
    }
    true
  });
  out
}

/// A field of `typed` that the assignment target `left` writes, with the
/// type `t` it then has: `f` of `this.f`, and of `this['f']`. A key the
/// syntax does not name may write any field.
fn _ts_this_field_written<'a, D: Doc>(
  left: &Node<'a, D>,
  typed: &[String],
  t: Option<String>,
  again: &mut Vec<(String, Option<String>)>,
) {
  if !left.field("object").is_some_and(|o| _ts_is_this(&o)) {
    return;
  }
  match left.kind().as_ref() {
    "member_expression" => {
      let field = left.field("property").map(|p| p.text().to_string());
      if let Some(f) = field.filter(|f| typed.contains(f)) {
        again.push((f, t));
      }
    }
    "subscript_expression" => match left.field("index").and_then(|i| _ts_string(&i)) {
      Some(f) if typed.contains(&f) => again.push((f, t)),
      Some(_) => {}
      None => again.extend(typed.iter().map(|f| (f.clone(), None))),
    },
    _ => {}
  }
}

/// Whether `n` is `this`, past parentheses and a cast (`(this as any)`).
fn _ts_is_this<'a, D: Doc>(n: &Node<'a, D>) -> bool {
  let mut n = n.clone();
  loop {
    match n.kind().as_ref() {
      "this" => return true,
      "parenthesized_expression"
      | "as_expression"
      | "non_null_expression"
      | "satisfies_expression" => {
        let inner = n.children().find(|c| c.is_named());
        match inner {
          Some(c) => n = c,
          None => return false,
        }
      }
      _ => return false,
    }
  }
}

/// The text of a string literal with no substitution and no escape: a
/// key with an escape (`'\x66'`) is one the syntax does not name.
fn _ts_string<'a, D: Doc>(n: &Node<'a, D>) -> Option<String> {
  if n.kind() != "string" {
    return None;
  }
  let t = n.text();
  if t.contains('\\') {
    return None;
  }
  Some(t.get(1..t.len().saturating_sub(1))?.to_string())
}

/// Types whose value is no class instance with project methods of its own,
/// or may be any type: a call on one has no type here.
const TS_UNTYPED: &[&str] = &[
  "any", "never", "object", "Object", "Partial", "Pick", "Omit", "Readonly", "Record", "Required",
  "unknown",
];

/// An annotation as a type name: `Foo` for `Foo`, `mod.Foo` and
/// `Foo<T>`; `Array` for `T[]`; `string` and `number` for a primitive.
/// `None` for a union, a generic parameter (`generics`), `any`, an object
/// type and the other forms.
fn _ts_type_name<'a, D: Doc>(ty: &Node<'a, D>, generics: &[String]) -> Option<String> {
  // Peel in a loop: a frame per level overflowed the stack on deeply
  // nested annotations (#161).
  let mut ty = ty.clone();
  let name = loop {
    match ty.kind().as_ref() {
      "type_annotation" | "parenthesized_type" => {
        let inner = ty.children().find(|c| c.is_named());
        ty = inner?;
      }
      "type_identifier" | "predefined_type" => break ty.text().to_string(),
      "nested_type_identifier" => break collapse_ws(&ty.text()).to_string(),
      "generic_type" => ty = ty.field("name")?,
      "array_type" => break "Array".to_string(),
      _ => return None,
    }
  };
  (!TS_UNTYPED.contains(&name.as_str()) && !generics.contains(&name)).then_some(name)
}

/// JavaScript's own globals that have methods of their own, and `console`. Left out are the
/// DOM's and Node's, which differ by runtime, and `Map` and `Symbol`, as a script without
/// imports may declare a class of that name for the project's other scripts.
const TS_GLOBALS: &[&str] = &[
  "Array", "Date", "Error", "Function", "Intl", "JSON", "Math", "Number", "Object", "Promise",
  "Reflect", "RegExp", "String", "console",
];

/// Whether `call` is on one of [`TS_GLOBALS`] that nothing around it binds, or on a
/// part of one: `JSON.parse()`, `Object.prototype.toString.call()`. What a global
/// returns may be the project's: `Object.values(carts)[0].total()`.
fn _ts_on_global<'a, D: Doc>(own: &mut OwnNames, call: &Node<'a, D>) -> bool {
  let callee = call.field("function").or_else(|| call.field("constructor"));
  let Some(mut n) = callee.map(|c| _ts_bare(&c, false)) else {
    return false;
  };
  if n.kind() != "member_expression" {
    return false;
  }
  while n.kind() == "member_expression" {
    match n.field("object") {
      Some(object) => n = _ts_bare(&object, false),
      None => return false,
    }
  }
  let name = n.text();
  n.kind() == "identifier"
    && TS_GLOBALS.contains(&name.as_ref())
    && own.at(&name, call.range().start).is_none()
}

/// The calls in the `body` of the function `func`.
fn _calls_of<'a, D: Doc>(func: &Node<'a, D>, body: &Node<'a, D>, src: &[u8]) -> Vec<CallSite> {
  let mut calls = Vec::new();
  // The defaults of its parameters stand outside of it (#333).
  for part in func.field("parameters").iter().chain([body]) {
    _walk_calls_in_body(func, part, src, &mut calls);
  }
  let on_value = calls.iter_mut().filter(|c| c.receiver.is_some());
  _receiver_types(func, body).fill(on_value);
  // The `this` of an object or of a `function`, and of a class that extends none.
  let is_unknown = |c: &&mut CallSite| {
    let on_object = matches!(c.receiver.as_deref(), Some("(this)" | "(super)"));
    on_object && c.receiver_type.is_none()
  };
  for cs in calls.iter_mut().filter(is_unknown) {
    cs.receiver_scope = ReceiverScope::Own;
  }
  calls
}

/// What the top of the file `root` binds.
fn _ts_file_names<'a, D: Doc>(root: &Node<'a, D>) -> FileNames {
  let mut own = OwnNames::default();
  // Every way to give the file a global's name, for `_ts_on_global`. What is bound below
  // comes after it and so counts for the other calls.
  crate::adapters::base::walk_preorder(root, |n| {
    let kind = n.kind();
    let name = match kind.as_ref() {
      "internal_module"
      | "module"
      | "class_declaration"
      | "abstract_class_declaration"
      | "enum_declaration"
      | "variable_declarator" => n.field("name"),
      "import_alias" => n.children().find(|c| c.kind() == "identifier"),
      "assignment_expression" => n.field("left"),
      _ => None,
    };
    let name = name.map(|n| n.text().to_string()).unwrap_or_default();
    let of_global = ["globalThis.", "global.", "window."];
    let name = of_global
      .iter()
      .find_map(|g| name.strip_prefix(g))
      .unwrap_or(&name);
    if TS_GLOBALS.contains(&name) {
      own.bind(name, root.range(), Bound::Open);
    }
    !kind.contains("function") && kind != "class_body"
  });
  // An import is there from the start, wherever it stands.
  let is_import = |s: &Node<'a, D>| s.kind() == "import_statement";
  let (imports, others): (Vec<_>, Vec<_>) = root.children().partition(is_import);
  for statement in imports.iter().chain(&others) {
    _ts_declared(&mut own, root.range(), statement, Bound::Open);
  }
  // `let total;` or `let total = null;`, and `total = require("./cart").total` in a test's
  // `beforeEach`.
  let is_empty = |v: Node<'a, D>| {
    let value = v.field("value");
    let is_empty = value.is_none_or(|v| matches!(v.kind().as_ref(), "null" | "undefined"));
    v.kind() == "variable_declarator" && is_empty
  };
  let has_empty = |s: Node<'a, D>| {
    let declared = s.field("declaration").unwrap_or(s);
    let has_one = declared.children().any(is_empty);
    has_one
  };
  let has_one = root.children().any(has_empty);
  for statement in root.children().filter(|_| has_one) {
    let statement = statement.field("declaration").unwrap_or(statement);
    if statement.kind() == "ambient_declaration" {
      continue;
    }
    crate::adapters::base::walk_preorder(&statement, |n| {
      // Its own names are bound already, and a `var` is no function's here.
      if n.kind() != "variable_declaration" || n.node_id() != statement.node_id() {
        _ts_open_scope(&mut own, n);
      }
      true
    });
  }
  own.into_file(root.range())
}

/// Notes in `own` the names that `node` binds for the code in it, if it is a scope: a
/// function its parameters, a block what it declares.
fn _ts_open_scope<'a, D: Doc>(own: &mut OwnNames, node: &Node<'a, D>) {
  let (kind, mut holds) = (node.kind(), node.range());
  let given = match kind.as_ref() {
    "arrow_function"
    | "function"
    | "function_declaration"
    | "function_expression"
    | "generator_function"
    | "generator_function_declaration"
    | "method_definition" => {
      own.enter_function(holds.clone());
      // `const f = function total() { total(); }` has a name for itself, unless it is the
      // variable's too.
      let is_value = !kind.ends_with("_declaration") && kind != "method_definition";
      let variable = node.parent().and_then(|p| p.field("name"));
      let is_other = |name: &Node<'a, D>| variable.is_none_or(|v| v.text() != name.text());
      if let Some(name) = node.field("name").filter(|n| is_value && is_other(n)) {
        own.bind(&name.text(), holds.clone(), Bound::Inner);
      }
      node.field("parameters").or_else(|| node.field("parameter"))
    }
    "catch_clause" => node.field("parameter"),
    "for_in_statement" => {
      let kind = node.field("kind");
      if kind.as_ref().is_some_and(|k| k.text() == "var") {
        holds = own.function_at(holds.start);
      }
      kind.and_then(|_| node.field("left"))
    }
    "for_statement" | "statement_block" => {
      for c in node.children() {
        _ts_declared(own, holds.clone(), &c, Bound::Inner);
      }
      return;
    }
    "switch_body" => {
      for case in node.children() {
        for c in case.children() {
          _ts_declared(own, holds.clone(), &c, Bound::Inner);
        }
      }
      return;
    }
    // A `var` is the function's, in whatever block of it.
    "variable_declaration" => {
      let function = own.function_at(holds.start);
      return _ts_declared(own, function, node, Bound::Inner);
    }
    _ => return _ts_assigned(own, node),
  };
  let is_pattern = given.as_ref().is_some_and(|g| g.text().contains('{'));
  let bound = match _ts_is_given_a_module(own, node) {
    true if is_pattern => Bound::Open,
    true => Bound::Module,
    false => Bound::Value,
  };
  for name in given.iter().flat_map(_ts_pattern_names) {
    own.bind(&name, holds.clone(), bound);
  }
}

/// Notes in `own` that `node` gives a name what an import does, if it is such an
/// assignment: `total = require("./cart").total`.
fn _ts_assigned<'a, D: Doc>(own: &mut OwnNames, node: &Node<'a, D>) {
  if node.kind() != "assignment_expression" {
    return;
  }
  let (Some(left), Some(right)) = (node.field("left"), node.field("right")) else {
    return;
  };
  let name = (left.kind() == "identifier").then(|| left.text());
  let is_target = name.is_some() || left.kind() == "object_pattern";
  let bound = _ts_given(own, &right, name.as_deref(), false);
  if is_target && bound != Bound::Value {
    for name in _ts_pattern_names(&left) {
      own.assign(&name, node.range().start, bound);
    }
  }
}

/// Notes in `own` the names that the `statement` declares for the code in the bytes
/// `scope`, where a function or a class is `declared`.
fn _ts_declared<'a, D: Doc>(
  own: &mut OwnNames,
  scope: std::ops::Range<usize>,
  statement: &Node<'a, D>,
  declared: Bound,
) {
  // `export const total = …` and `declare const total: …`, which is defined elsewhere.
  let is_elsewhere = statement.kind() == "ambient_declaration";
  let inner = match statement.kind().as_ref() {
    "export_statement" => statement.field("declaration"),
    "ambient_declaration" => statement
      .children()
      .find(|c| c.kind().ends_with("_declaration")),
    _ => None,
  };
  let statement = inner.as_ref().unwrap_or(statement);
  let kind = statement.kind();
  if kind == "import_statement" {
    // `import cart = require("./cart")`
    let whole = |c: &Node<'a, D>| c.kind() == "import_require_clause";
    if let Some(clause) = statement.children().find(whole) {
      for name in clause.children().filter(|c| c.kind() == "identifier") {
        own.bind(&name.text(), scope.clone(), Bound::Module);
      }
    }
    let clause = statement.children().find(|c| c.kind() == "import_clause");
    for part in clause.iter().flat_map(|c| c.children()) {
      let bound = match part.kind() == "namespace_import" {
        true => Bound::Module,
        false => Bound::Open,
      };
      for name in _ts_pattern_names(&part) {
        own.bind(&name, scope.clone(), bound);
      }
    }
  }
  let is_declared = kind.ends_with("function_declaration")
    || kind.ends_with("class_declaration")
    || kind == "enum_declaration";
  if let Some(name) = statement.field("name").filter(|_| is_declared) {
    own.bind(&name.text(), scope.clone(), declared);
  }
  let is_variable = matches!(
    kind.as_ref(),
    "lexical_declaration" | "variable_declaration"
  );
  let variables = statement
    .children()
    .filter(|c| is_variable && c.kind() == "variable_declarator");
  for v in variables {
    let (Some(name), value) = (v.field("name"), v.field("value")) else {
      continue;
    };
    let alone = (name.kind() == "identifier").then(|| name.text());
    let bound = match &value {
      Some(v) if alone.is_some() && _ts_function(v).is_some() => declared,
      Some(v) => _ts_given(own, v, alone.as_deref(), declared == Bound::Open),
      None if is_elsewhere => Bound::Open,
      None => Bound::Value,
    };
    for name in _ts_pattern_names(&name) {
      own.bind(&name, scope.clone(), bound);
    }
  }
}

/// What `value` gives the variable `name`, or, without one, each name of a pattern: of `a ||
/// b` and `c ? a : b` either.
fn _ts_given<'a, D: Doc>(
  own: &mut OwnNames,
  value: &Node<'a, D>,
  name: Option<&str>,
  is_top: bool,
) -> Bound {
  let mut values = vec![value.clone()];
  while let Some(value) = values.pop() {
    let value = _ts_bare(&value, true);
    let parts = match value.kind().as_ref() {
      "ternary_expression" => ["consequence", "alternative"],
      "binary_expression" => ["left", "right"],
      _ => match _ts_given_by(own, &value, name, is_top) {
        Bound::Value => continue,
        bound => return bound,
      },
    };
    let operator = value.field("operator").map(|o| o.text().to_string());
    if matches!(operator.as_deref(), None | Some("||" | "??")) {
      values.extend(parts.iter().filter_map(|part| value.field(part)));
    }
  }
  Bound::Value
}

/// What the one `value` gives; see [`_ts_given`]. A part of what an import gave is the
/// project's under its own name alone: `const total = cart.total`.
fn _ts_given_by<'a, D: Doc>(
  own: &mut OwnNames,
  value: &Node<'a, D>,
  name: Option<&str>,
  is_top: bool,
) -> Bound {
  let (of, part) = match value.kind() == "member_expression" {
    true => (value.field("object"), value.field("property")),
    false => (None, None),
  };
  let is_part = match (name, &part) {
    (Some(name), Some(part)) => part.text() == name,
    (name, _) => name.is_none(),
  };
  let held = _ts_held(own, of.as_ref().unwrap_or(value), is_top);
  match held {
    Bound::Module | Bound::Open if is_part => Bound::Open,
    Bound::Module if part.is_none() => Bound::Module,
    _ => Bound::Value,
  }
}

/// What `value` is: a whole module, or a part of one that can have parts, as `await
/// import("./cart")`, `vi.importActual<Cart>("./cart")`, `cart.utils` after `import * as cart
/// from "./cart"`, `import("./cart").catch(…)` and `await Promise.all([import("./cart"),
/// load()])`; what an import gave, or a part of it; or any other value, as a package is
/// (`import("vite")`). Of the `require` at the top (`is_top`) the resolver knows whose it is.
fn _ts_held<'a, D: Doc>(own: &mut OwnNames, value: &Node<'a, D>, is_top: bool) -> Bound {
  let mut n = _ts_bare(value, true);
  loop {
    let of = match n.kind().as_ref() {
      "member_expression" | "subscript_expression" => n.field("object"),
      "identifier" => {
        let bound = own.at(&n.text(), n.range().start);
        return bound.unwrap_or(Bound::Value);
      }
      "call_expression" => {
        let callee = n.field("function");
        let text = callee.as_ref().map(|f| f.text().to_string());
        let text = text.unwrap_or_default();
        let is_module = match text.rsplit('.').next() {
          Some("import" | "require" | "importActual" | "requireActual") => {
            let is_text = |c: &Node<'a, D>| c.kind().contains("string");
            let path = n.field("arguments").and_then(|a| {
              let path = a.children().find(is_text);
              path
            });
            // `./cart`, `@/cart`, `@acme/cart`
            let is_package = path.is_some_and(|p| {
              let path = p.text();
              path.chars().nth(1).is_some_and(char::is_alphanumeric)
            });
            Some(!is_package || is_top && text == "require")
          }
          Some("catch") => None,
          _ => Some(text == "Promise.all" && n.text().contains("import(")),
        };
        match is_module {
          None => callee.and_then(|c| c.field("object")),
          Some(true) => return Bound::Module,
          Some(false) => return Bound::Value,
        }
      }
      _ => None,
    };
    match of {
      Some(of) => n = _ts_bare(&of, true),
      None => return Bound::Value,
    }
  }
}

/// The node `n` past parentheses and casts, and past `await` if `past_await`.
fn _ts_bare<'a, D: Doc>(n: &Node<'a, D>, past_await: bool) -> Node<'a, D> {
  let mut n = n.clone();
  loop {
    match n.kind().as_ref() {
      "parenthesized_expression"
      | "as_expression"
      | "satisfies_expression"
      | "non_null_expression" => {}
      "await_expression" if past_await => {}
      _ => return n,
    }
    let inner = n.children().find(|c| c.is_named() && c.kind() != "comment");
    match inner {
      Some(inner) => n = inner,
      None => return n,
    }
  }
}

/// Whether the function `node` is given a module: `import("./cart").then(({ total }) =>
/// total())`.
fn _ts_is_given_a_module<'a, D: Doc>(own: &mut OwnNames, node: &Node<'a, D>) -> bool {
  let arguments = node.parent().filter(|p| p.kind() == "arguments");
  let is_first = |a: &Node<'a, D>| {
    let first = a.children().find(|c| c.is_named() && c.kind() != "comment");
    first.is_some_and(|f| f.node_id() == node.node_id())
  };
  let call = arguments.filter(is_first).and_then(|a| a.parent());
  let callee = call.and_then(|c| c.field("function"));
  let then = callee.filter(|f| {
    let property = f.field("property");
    property.is_some_and(|p| p.text() == "then")
  });
  let object = then.and_then(|f| f.field("object"));
  object.is_some_and(|o| _ts_held(own, &o, false) == Bound::Module)
}

/// Every call below `body`. Nothing in there is a declaration of its own, so the calls in a
/// nested function (`a => b => f()`, `xs.map(x => f(x))`, an inner `function`) and in the
/// methods of a class or an object are those of the declaration around it (#330).
fn _walk_calls_in_body<'a, D: Doc>(
  func: &Node<'a, D>,
  body: &Node<'a, D>,
  src: &[u8],
  out: &mut Vec<CallSite>,
) {
  let mut own = OwnNames::of_file(FILE_NAMES.with(|c| c.borrow().clone()));
  _ts_open_scope(&mut own, func);
  let mut around = super::base::Around::default();
  let mut methods = HashMap::new();
  crate::adapters::base::walk_preorder(body, |node| {
    let kind = node.kind();
    let kind: &str = kind.as_ref();
    if matches!(
      kind,
      "interface_declaration" | "type_alias_declaration" | "module_declaration"
    ) {
      return false;
    }
    around.reach(node);
    _ts_open_scope(&mut own, node);
    if kind == "class_body" {
      around.enter(node, Some(("this", Rc::new(_method_names(node)))));
    } else if _ts_binds_this(kind) {
      around.enter(node, _own_object(node, &mut methods));
    } else if matches!(kind, "call_expression" | "new_expression" | "decorator") {
      let mut call = match kind {
        "decorator" => _call_site_from_decorator(node, src),
        _ => _call_site_from_call(node, src, kind == "new_expression"),
      };
      if let Some(cs) = call.as_mut().filter(|_| _ts_on_global(&mut own, node)) {
        cs.receiver_scope = ReceiverScope::Runtime;
      }
      let call = call.and_then(|cs| around.settle(cs, false));
      out.extend(call.and_then(|cs| own.mark(cs, node.range().start)));
    }
    true
  });
}

/// Whether a function of this `kind` has a `this` of its own. An arrow sees the
/// one around it.
fn _ts_binds_this(kind: &str) -> bool {
  matches!(
    kind,
    "function_declaration"
      | "generator_function_declaration"
      | "function_expression"
      | "function"
      | "generator_function"
      | "method_definition"
  )
}

/// Whether the function `f` gets the `this` around it: `function () { … }.bind(this)` or
/// `xs.forEach(function () { … }, this)`.
fn _ts_is_given_this<'a, D: Doc>(f: &Node<'a, D>) -> bool {
  let is_this = |n: Node<'a, D>| n.kind() == "this";
  let is_wrapper = |n: &Node<'a, D>| n.kind() == "parenthesized_expression";
  let Some(around) = f.ancestors().find(|n| !is_wrapper(n)) else {
    return false;
  };
  if around.kind() == "arguments" {
    // Not `setTimeout(f, 0, this)` or `on(this, f)`.
    let is_behind =
      |a: &Node<'a, D>| a.is_named() && a.kind() != "comment" && a.range().start >= f.range().end;
    return around.children().find(is_behind).is_some_and(is_this);
  }
  let method = around
    .field("property")
    .filter(|_| around.kind() == "member_expression");
  let binds = method.is_some_and(|m| matches!(m.text().as_ref(), "bind" | "call" | "apply"));
  let given = around.parent().and_then(|call| call.field("arguments"));
  let first = given.and_then(|given| given.children().find(|c| c.is_named()));
  binds && first.is_some_and(is_this)
}

/// The `this` of the function `f`: the object literal it is a method of, or one
/// whose methods are not known. In a class it is that of the class body around
/// it, and so it is for one that gets it. `methods` holds those of each object
/// literal already read.
fn _own_object<'a, D: Doc>(
  f: &Node<'a, D>,
  methods: &mut HashMap<usize, Rc<HashSet<String>>>,
) -> Option<super::base::Object> {
  if _ts_is_given_this(f) {
    return None;
  }
  let holder = f.parent()?;
  let holder = match holder.kind().as_ref() {
    "pair" => holder.parent()?,
    "class_body" | "public_field_definition" | "field_definition" => return None,
    _ => holder,
  };
  if holder.kind() != "object" {
    return Some(("this", Rc::default()));
  }
  let read = methods.entry(holder.range().start);
  let methods = read.or_insert_with(|| Rc::new(_method_names(&holder)));
  Some(("this", methods.clone()))
}

/// The names of the methods in `body`, that of a class or an object literal, and
/// of its fields that hold a function.
fn _method_names<'a, D: Doc>(body: &Node<'a, D>) -> HashSet<String> {
  let holds_function = |m: &Node<'a, D>| {
    let value = m.field("value");
    value.is_some_and(|v| v.kind() == "arrow_function" || _ts_binds_this(&v.kind()))
  };
  let methods = body
    .children()
    .filter(|m| m.kind() == "method_definition" || holds_function(m));
  let name = |m: &Node<'a, D>| {
    let names = ["name", "property", "key"];
    names.into_iter().find_map(|n| field_text(m, n))
  };
  methods.filter_map(|m| name(&m)).collect()
}

/// The call of `sealed` that `@sealed` makes. `@Get("/")` holds a call already.
fn _call_site_from_decorator<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<CallSite> {
  let mut named = node.children().filter(|c| c.is_named());
  let func = named.find(|c| matches!(c.kind().as_ref(), "identifier" | "member_expression"))?;
  _call_site(&func, src, func.start_pos().line(), false)
}

fn _call_site_from_call<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  is_construct: bool,
) -> Option<CallSite> {
  // tree-sitter-typescript exposes the callee as the `function` field on
  // call_expression and `constructor` on new_expression.
  let func = node
    .field("function")
    .or_else(|| node.field("constructor"))?;
  _call_site(&func, src, node.start_pos().line(), is_construct)
}

/// A call on `line` (from 0) of what the expression `func` names.
fn _call_site<'a, D: Doc>(
  func: &Node<'a, D>,
  src: &[u8],
  line: usize,
  is_construct: bool,
) -> Option<CallSite> {
  let (name, receiver) = _extract_callee_name_ts(func, src)?;
  let line = line as u32 + 1;
  let kind = if is_construct {
    CallKind::Construct
  } else {
    CallKind::Call
  };
  Some(CallSite {
    name,
    receiver: crate::core::bounded_receiver(receiver),
    line,
    kind,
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

fn _extract_callee_name_ts<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
) -> Option<(String, Option<String>)> {
  // `(total)()`, `total!()`, and not `(await total)()`.
  let (whole, node) = (node, &_ts_bare(node, false));
  let kind = node.kind();
  let kind: &str = kind.as_ref();
  match kind {
    "identifier" | "property_identifier" => Some((
      String::from_utf8_lossy(&src[node.range()]).to_string(),
      None,
    )),
    "member_expression" => {
      let object = node.field("object");
      let property = node.field("property")?;
      let name = String::from_utf8_lossy(&src[property.range()]).to_string();
      let recv = object.map(|o| String::from_utf8_lossy(&src[o.range()]).to_string());
      Some((name, recv))
    }
    // `(() => { … })()` calls no name.
    "arrow_function" | "function_expression" | "function" | "class" => None,
    _ => {
      let text = String::from_utf8_lossy(&src[whole.range()]).to_string();
      (!text.contains('\n')).then_some((text, None))
    }
  }
}

// ---------------------------------------------------------------------------
// Import extraction
//
// Handles:
//   import foo from './x';
//   import { a, b as c } from './x';
//   import * as ns from './x';
//   import './side-effect';
//   const x = require('./y');               (CommonJS — best-effort)
// ---------------------------------------------------------------------------

fn _walk_imports<'a, D: Doc>(node: &Node<'a, D>, src: &[u8], out: &mut Vec<ImportBinding>) {
  for child in node.children() {
    let kind = child.kind();
    let kind: &str = kind.as_ref();
    let line = child.start_pos().line() as u32 + 1;
    if kind == "import_statement" {
      _handle_import_stmt(&child, src, line, out);
    } else if matches!(kind, "lexical_declaration" | "variable_declaration") {
      _handle_require_decl(&child, src, line, out);
    }
  }
}

/// `const x = require('./m')` binds `x` to the whole module, as
/// `import * as x` does; `const { a, b: c } = require('./m')` binds each
/// name, as `import { a, b as c }` does (#153).
fn _handle_require_decl<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  line: u32,
  out: &mut Vec<ImportBinding>,
) {
  let text = |n: &Node<'a, D>| String::from_utf8_lossy(&src[n.range()]).to_string();
  for decl in node.children() {
    if decl.kind() != "variable_declarator" {
      continue;
    }
    let Some(module) = decl
      .field("value")
      .and_then(|v| crate::deps::extract::ts_require_spec(&v))
    else {
      continue;
    };
    let Some(name) = decl.field("name") else {
      continue;
    };
    match name.kind().as_ref() {
      "identifier" => out.push(ImportBinding {
        local: text(&name),
        module,
        imported: None,
        line,
        // `require` gives the module object.
        whole_module: true,
        require: true,
      }),
      "object_pattern" => {
        for prop in name.children() {
          let (local, imported) = match prop.kind().as_ref() {
            "shorthand_property_identifier_pattern" => (text(&prop), text(&prop)),
            // A quoted key (`{ "parse": p }`) names what it quotes, and a
            // computed one (`{ [k]: v }`) names nothing we can read.
            "pair_pattern" => match (prop.field("key"), prop.field("value")) {
              (Some(k), Some(v)) if v.kind() == "identifier" => match k.kind().as_ref() {
                "property_identifier" => (text(&v), text(&k)),
                "string" => (text(&v), _unquote(&text(&k))),
                _ => continue,
              },
              _ => continue,
            },
            _ => continue,
          };
          out.push(ImportBinding {
            local,
            module: module.clone(),
            imported: Some(imported),
            line,
            whole_module: false,
            require: true,
          });
        }
      }
      _ => {}
    }
  }
}

fn _handle_import_stmt<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  line: u32,
  out: &mut Vec<ImportBinding>,
) {
  // The `source` field carries the module specifier as a string literal —
  // strip the surrounding quotes.
  let source = match node.field("source") {
    Some(s) => _unquote(&String::from_utf8_lossy(&src[s.range()])),
    None => return,
  };

  // The `import_clause` (if present) describes which bindings get pulled
  // in. It can hold:
  //   - identifier (default import: `import Foo from ...`)
  //   - namespace_import (`import * as ns from ...`)
  //   - named_imports (`import { a, b as c } from ...`)
  let mut found_clause = false;
  for child in node.children() {
    let k = child.kind();
    let k: &str = k.as_ref();
    if k == "import_clause" {
      found_clause = true;
      for inner in child.children() {
        let ik = inner.kind();
        let ik: &str = ik.as_ref();
        match ik {
          "identifier" => {
            let local = String::from_utf8_lossy(&src[inner.range()]).to_string();
            out.push(ImportBinding {
              local,
              module: source.clone(),
              imported: None,
              line,
              whole_module: false,
              require: false,
            });
          }
          "namespace_import" => {
            // namespace_import has children including `* as ident`
            for ns in inner.children() {
              if matches!(ns.kind().as_ref(), "identifier") {
                let local = String::from_utf8_lossy(&src[ns.range()]).to_string();
                out.push(ImportBinding {
                  local,
                  module: source.clone(),
                  imported: None,
                  line,
                  whole_module: true,
                  require: false,
                });
              }
            }
          }
          "named_imports" => {
            for spec in inner.children() {
              let sk = spec.kind();
              let sk: &str = sk.as_ref();
              if sk == "import_specifier" {
                let name = spec.field("name");
                let alias = spec.field("alias");
                let local = alias
                  .as_ref()
                  .or(name.as_ref())
                  .map(|n| String::from_utf8_lossy(&src[n.range()]).to_string());
                // `{ default as x }` is the default export, which has no
                // declared name to look up, as for `import x from`. A
                // quoted name (`{ "real" as x }`, ES2022) is the name it
                // quotes.
                let imported = name
                  .as_ref()
                  .map(|n| {
                    let text = String::from_utf8_lossy(&src[n.range()]).to_string();
                    match text.get(1..text.len().saturating_sub(1)) {
                      Some(inner) if n.kind().as_ref() as &str == "string" => inner.to_string(),
                      _ => text,
                    }
                  })
                  .filter(|n| n != "default");
                if let Some(local) = local {
                  out.push(ImportBinding {
                    local,
                    module: source.clone(),
                    imported,
                    line,
                    whole_module: false,
                    require: false,
                  });
                }
              }
            }
          }
          _ => {}
        }
      }
    }
  }

  if !found_clause {
    // `import './side-effect'` — no binding to record, but we still
    // emit a synthetic entry so resolvers know the file references it.
    // (Local name = empty — the resolver will ignore empty-local entries.)
    let _ = source;
  }
}

// ---------------------------------------------------------------------------
// Module-level objects
//
// `const api = { fetchUser, get: load };` holds `fetchUser` and `load`, so
// `api.get()` calls `load`. See `ObjectProperty`.
// ---------------------------------------------------------------------------

fn _walk_object_properties<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  out: &mut Vec<ObjectProperty>,
) {
  for child in node.children() {
    let decl = match child.kind().as_ref() {
      "lexical_declaration" => Some(child.clone()),
      "export_statement" => child
        .field("declaration")
        .filter(|d| d.kind() == "lexical_declaration"),
      _ => None,
    };
    // A `let` object can be assigned another object.
    let Some(decl) = decl.filter(|d| d.field("kind").is_some_and(|k| k.text() == "const")) else {
      continue;
    };
    for declarator in decl
      .children()
      .filter(|c| c.kind() == "variable_declarator")
    {
      let (Some(name), Some(value)) = (declarator.field("name"), declarator.field("value")) else {
        continue;
      };
      if name.kind() != "identifier" || value.kind() != "object" {
        continue;
      }
      let object = String::from_utf8_lossy(&src[name.range()]).to_string();
      for (property, value) in _object_names(&value, src) {
        out.push(ObjectProperty {
          object: object.clone(),
          property,
          value,
        });
      }
    }
  }
}

/// The functions at the top of a module that it keeps to itself, each as an `ObjectProperty`
/// without an object. It hands on one that is a value in a statement at the top, or that a
/// function gives to a property: `export { run }`, `export const api = { run }`,
/// `module.exports = run`, `window.run = run`. A file with no import and no export is a
/// script, whose functions every other one sees.
fn _kept_functions<'a, D: Doc>(
  root: &Node<'a, D>,
  decls: &[Declaration],
  has_require: bool,
  is_stub: bool,
) -> Vec<ObjectProperty> {
  let functions = decls.iter().filter(|d| d.kind == DeclarationKind::Function);
  let own = functions.filter(|d| !d.signature.starts_with("export "));
  let mut kept: HashSet<&str> = own.map(|d| d.name.as_str()).collect();
  let is_module = |c: Node<'a, D>| match c.kind().as_ref() {
    "import_statement" | "export_statement" => true,
    "expression_statement" => ["module.exports", "exports."]
      .iter()
      .any(|e| c.text().starts_with(e)),
    _ => false,
  };
  if kept.is_empty() || !has_require && !root.children().any(is_module) {
    return Vec::new();
  }
  // Nothing in a `.d.ts` is global beside an import or an export.
  if !is_stub {
    _drop_handed_on(root, &mut kept);
  }
  let property = |name: &str| ObjectProperty {
    object: String::new(),
    property: String::new(),
    value: name.to_string(),
  };
  kept.into_iter().map(property).collect()
}

/// Drops of `kept` the functions that the module `root` hands on.
fn _drop_handed_on<'a, D: Doc>(root: &Node<'a, D>, kept: &mut HashSet<&str>) {
  // What is called or declared is no value, and nor is `run` in `run.title = "Run"`.
  let mut others = HashSet::new();
  // The bodies of functions and the values that a property is given, from the next one that
  // ends on, and whether each is such a value.
  let mut around: Vec<(std::ops::Range<usize>, bool)> = Vec::new();
  crate::adapters::base::walk_preorder(root, |n| {
    let at = n.range().start;
    while around.last().is_some_and(|(bytes, _)| bytes.end <= at) {
      around.pop();
    }
    let kind = n.kind();
    match kind.as_ref() {
      // `typeof run` as a type
      "import_statement" | "formal_parameters" | "type_query" => return false,
      "export_statement" if n.field("source").is_some() => return false,
      "assignment_expression" => {
        let (left, right) = (n.field("left"), n.field("right"));
        let mut object = left.as_ref().and_then(|l| l.field("object"));
        if let Some(right) = right.filter(|_| object.is_some()) {
          around.push((right.range(), true));
        }
        while let Some(of) = object {
          object = of.field("object");
          others.insert(of.node_id());
        }
      }
      "call_expression" => {
        let callee = n.field("function").map(|f| _ts_bare(&f, false));
        others.extend(callee.map(|f| f.node_id()));
      }
      // `typeof run`
      "unary_expression" => others.extend(n.field("argument").map(|a| a.node_id())),
      "variable_declarator" => others.extend(n.field("name").map(|name| name.node_id())),
      "identifier" | "shorthand_property_identifier" => {
        let mut around = around.iter().rev();
        let nearest = around.find(|(bytes, _)| bytes.contains(&at));
        let is_value = nearest.is_none_or(|(_, is_given)| *is_given);
        if is_value && !others.contains(&n.node_id()) {
          kept.remove(&*n.text());
        }
      }
      kind if kind.contains("function") || kind == "method_definition" => {
        // `run => run + 1`
        let names = [n.field("name"), n.field("parameter")];
        others.extend(names.into_iter().flatten().map(|name| name.node_id()));
        around.extend(n.field("body").map(|b| (b.range(), false)));
      }
      _ => {}
    }
    true
  });
}

/// The properties of an object literal whose value is a name, as
/// `(property, name)`: what the object holds once every member has run. A
/// later member of the same key replaces the property, and a spread or a
/// computed key may replace any property before it.
fn _object_names<'a, D: Doc>(object: &Node<'a, D>, src: &[u8]) -> Vec<(String, String)> {
  enum Key {
    /// A key a dot can name: `get` and `"get"`.
    Name(String),
    /// A number key, which no name key is: `404`.
    Number,
    /// A key whose name the source does not spell out: `[get]`, or one
    /// with an escape (`"\u0067et"` and `\u0067et` are `get`).
    Unknown,
  }
  let text = |n: &Node<'a, D>| String::from_utf8_lossy(&src[n.range()]).to_string();
  let key = |n: Option<Node<'a, D>>| {
    let Some(n) = n else {
      return Key::Unknown;
    };
    let t = text(&n);
    match n.kind().as_ref() {
      _ if t.contains('\\') => Key::Unknown,
      "property_identifier" => Key::Name(t),
      "string" => Key::Name(_unquote(&t)),
      "number" => Key::Number,
      _ => Key::Unknown,
    }
  };
  // `None` for a key whose value is no name: it replaces the property.
  let mut props: HashMap<String, Option<String>> = HashMap::new();
  for member in object.children() {
    match member.kind().as_ref() {
      // An escaped name (`\u0067et`) is a key the source does not spell
      // out, as in a pair.
      "shorthand_property_identifier" if text(&member).contains('\\') => props.clear(),
      "shorthand_property_identifier" => {
        props.insert(text(&member), Some(text(&member)));
      }
      "pair" | "method_definition" => {
        let pair = member.kind() == "pair";
        match key(member.field("key").or_else(|| member.field("name"))) {
          // `__proto__: x` sets the prototype; it holds no property.
          Key::Name(k) if pair && k == "__proto__" => {}
          Key::Name(k) => {
            let v = member
              .field("value")
              .filter(|v| v.kind() == "identifier")
              .map(|v| text(&v));
            props.insert(k, v);
          }
          Key::Number => {}
          Key::Unknown => props.clear(),
        }
      }
      "spread_element" => props.clear(),
      _ => {}
    }
  }
  let mut names: Vec<(String, String)> = props
    .into_iter()
    .filter_map(|(k, v)| Some((k, v?)))
    .collect();
  names.sort();
  names
}

fn _unquote(s: &str) -> String {
  let s = s.trim();
  let s = s
    .strip_prefix('\'')
    .or_else(|| s.strip_prefix('"'))
    .unwrap_or(s);
  let s = s
    .strip_suffix('\'')
    .or_else(|| s.strip_suffix('"'))
    .unwrap_or(s);
  s.to_string()
}

#[cfg(test)]
mod tests {
  #[test]
  fn a_class_s_fields_are_read_once_for_all_its_methods() {
    // Each method's `this.f` reads the class's fields. A walk of the
    // class per method was quadratic in the class's size.
    let mut src =
      String::from("export class A { work() {} }\nexport class Big {\n  f: A = new A();\n");
    for i in 0..30 {
      src.push_str(&format!(
        "  m{i}() {{ this.g{i} = new A(); this.f.work(); }}\n"
      ));
    }
    src.push_str("}\n");
    super::CLASS_WALKS.with(|w| w.set(0));
    let parsed = crate::main_helpers::parse_source(std::path::Path::new("big.ts"), src).unwrap();
    assert_eq!(parsed.declarations.len(), 2);
    // One walk for `A`, whose `work` is a method too, and one for `Big`.
    assert_eq!(super::CLASS_WALKS.with(|w| w.get()), 2);
  }

  #[test]
  fn an_enclosing_scope_is_read_once_for_all_its_functions() {
    // Each function reads the names its enclosing scopes bind: the class,
    // the module. A read per function was quadratic in their number.
    let reads = |n: usize| {
      let mut src = String::from("export class Big {\n");
      for i in 0..n {
        src.push_str(&format!("  m{i}(x: Big) {{ x.m0(x); }}\n"));
      }
      src.push_str("}\n");
      for i in 0..n {
        src.push_str(&format!("function f{i}(x: Big) {{ x.m0(x); }}\n"));
      }
      super::SCOPE_READS.with(|r| r.set(0));
      crate::main_helpers::parse_source(std::path::Path::new("big.ts"), src).unwrap();
      super::SCOPE_READS.with(|r| r.get())
    };
    assert_eq!(reads(30), reads(3));
  }
}
