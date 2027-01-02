use super::base::{code_text, collapse_ws, document, field_text, is_block_doc, LanguageAdapter};
use crate::core::{CallKind, CallSite, Declaration, DeclarationKind, ParseResult, ReceiverScope};
use ast_grep_core::{Doc, Node};
use std::collections::HashSet;
use std::path::Path;
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PhpAdapter {
  /// Map v1 keeps declarations following `namespace X;` at the top level.
  MapV1,
  /// Navigation groups declarations following `namespace X;` under that namespace.
  Scoped,
}

impl LanguageAdapter for PhpAdapter {
  fn language_name(&self) -> &'static str {
    "php"
  }

  fn parse<'a, D: Doc>(&self, path: &Path, source: &[u8], root: Node<'a, D>) -> ParseResult {
    let mut decls = Vec::new();
    _walk_program(&root, source, &mut decls, *self);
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

fn _walk_program<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  out: &mut Vec<Declaration>,
  adapter: PhpAdapter,
) {
  // The grammar puts declarations following `namespace X;` at the top level,
  // as map v1 renders them. Navigation groups them under their namespace.
  let mut open: Option<Declaration> = None;
  for child in node.children() {
    if !child.is_named() {
      continue;
    }
    let statement_namespace = adapter == PhpAdapter::Scoped
      && child.kind() == "namespace_definition"
      && child.field("body").is_none();
    let decls = _node_to_decls(&child, src, adapter);
    if statement_namespace {
      out.extend(open.take());
      open = decls.into_iter().next();
    } else if let Some(ns) = &mut open {
      // `return [...];` below the last declaration is the namespace's too.
      ns.end_line = child.end_pos().line() + 1;
      ns.end_byte = child.range().end;
      ns.children.extend(decls);
    } else {
      out.extend(decls);
    }
  }
  if let Some(ns) = open {
    out.push(ns);
  }
}

/// The declarations of the statement `node`: several for `const A = 1, B = 2;`. The first
/// has the comment above, but a namespace's is the file's.
fn _node_to_decls<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  adapter: PhpAdapter,
) -> Vec<Declaration> {
  if node.kind() == "if_statement" {
    return _branch_decls(node, src, adapter);
  }
  let mut decls = _undocumented_decls(node, src, adapter);
  let first = decls.first_mut();
  if let Some(first) = first.filter(|d| d.kind != DeclarationKind::Namespace) {
    document(first, node, src, is_block_doc);
  }
  decls
}

fn _undocumented_decls<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  adapter: PhpAdapter,
) -> Vec<Declaration> {
  let decl = match node.kind().as_ref() {
    "class_declaration" | "interface_declaration" | "trait_declaration" | "enum_declaration" => {
      _class_to_decl(node, src, adapter)
    }
    "enum_case" => _enum_case_to_decl(node),
    "function_definition" => _function_to_decl(node, src),
    "method_declaration" => _method_to_decl(node, src),
    "namespace_definition" => _namespace_to_decl(node, src, adapter),
    "const_declaration" => return _const_to_decls(node),
    "property_declaration" => _property_to_decl(node, src),
    _ => None,
  };
  decl.into_iter().collect()
}

/// The declarations in the branches of the `if` statement `node`: `if (! function_exists('app'))
/// { function app() { … } }`.
fn _branch_decls<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  adapter: PhpAdapter,
) -> Vec<Declaration> {
  let (mut out, mut rest) = (Vec::new(), vec![node.clone()]);
  while let Some(node) = rest.pop() {
    let is_branch = matches!(
      node.kind().as_ref(),
      "if_statement" | "else_if_clause" | "else_clause" | "compound_statement" | "colon_block"
    );
    if is_branch {
      let first = rest.len();
      rest.extend(node.children().filter(|c| c.is_named()));
      rest[first..].reverse();
    } else {
      out.extend(_node_to_decls(&node, src, adapter));
    }
  }
  out
}

fn _class_to_decl<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  adapter: PhpAdapter,
) -> Option<Declaration> {
  let name = field_text(node, "name").unwrap_or_else(|| "?".to_string());

  let kind = node.kind();
  let kind_str = if kind == "interface_declaration" {
    "interface"
  } else if kind == "trait_declaration" {
    "trait"
  } else if kind == "enum_declaration" {
    "enum"
  } else {
    "class"
  };

  let extends = _class_extends(node);
  let implements = _class_implements(node);

  let body = node.field("body");
  let mut children = Vec::new();

  if let Some(b) = body {
    for child in b.children() {
      if !child.is_named() {
        continue;
      }
      children.extend(_node_to_decls(&child, src, adapter));
    }
  }

  let mut sig = format!("{} {}", kind_str, name);
  let mut bases = Vec::new();
  // `enum Suit: string`
  if let Some(backing) = node.children().find(|c| c.kind() == "primitive_type") {
    sig.push_str(&format!(": {}", backing.text()));
  }

  if !extends.is_empty() {
    sig.push_str(" extends ");
    sig.push_str(&extends.join(", "));
    bases.extend(extends);
  }

  if !implements.is_empty() {
    sig.push_str(" implements ");
    sig.push_str(&implements.join(", "));
    bases.extend(implements);
  }

  let range = node.range();
  Some(Declaration {
    kind: match kind_str {
      "enum" => DeclarationKind::Enum,
      _ => DeclarationKind::Class,
    },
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

fn _function_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  let name = field_text(node, "name").unwrap_or_else(|| "?".to_string());
  let params = _function_params(node, src);

  let return_type = node.field("return_type").map(|t| code_text(&t));

  let mut sig = format!("function {}({})", name, params.join(", "));
  if let Some(rt) = return_type {
    sig.push_str(": ");
    sig.push_str(&rt);
  }

  let calls = _extract_calls(node, src);
  let range = node.range();
  Some(Declaration {
    kind: DeclarationKind::Function,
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
    native_kind: Some("function".to_string()),
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls,
  })
}

fn _method_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  let name = field_text(node, "name").unwrap_or_else(|| "?".to_string());
  let params = _function_params(node, src);

  let return_type = node.field("return_type").map(|t| code_text(&t));

  let (visibility, modifiers) = _php_modifiers(node);

  let mut sig = String::new();
  if !visibility.is_empty() {
    sig.push_str(&visibility);
    sig.push(' ');
  }
  for m in &modifiers {
    sig.push_str(m);
    sig.push(' ');
  }
  sig.push_str(&format!("function {}({})", name, params.join(", ")));
  if let Some(rt) = return_type {
    sig.push_str(": ");
    sig.push_str(&rt);
  }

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
    visibility,
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: range.start,
    native_kind: Some("method".to_string()),
    modifiers,
    deprecated: false,
    children: Vec::new(),
    calls,
  })
}

/// Pull `visibility_modifier` (public/private/protected) and other static/abstract/final
/// markers off a `method_declaration` or `property_declaration`. tree-sitter-php emits
/// these as direct children of the declaration, not as named fields.
fn _php_modifiers<'a, D: Doc>(node: &Node<'a, D>) -> (String, Vec<String>) {
  let mut visibility = String::new();
  let mut modifiers = Vec::new();
  for child in node.children() {
    let kind = child.kind();
    let kind_str: &str = kind.as_ref();
    if kind_str == "visibility_modifier" {
      visibility = collapse_ws(&child.text()).trim().to_lowercase();
    } else if matches!(
      kind_str,
      "static_modifier" | "abstract_modifier" | "final_modifier" | "readonly_modifier"
    ) {
      // tree-sitter-php names these `<keyword>_modifier`. Strip the suffix.
      modifiers.push(kind_str.trim_end_matches("_modifier").to_string());
    }
  }
  (visibility, modifiers)
}

fn _namespace_to_decl<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  adapter: PhpAdapter,
) -> Option<Declaration> {
  let name = field_text(node, "name").unwrap_or_else(|| match adapter {
    PhpAdapter::Scoped => String::new(),
    PhpAdapter::MapV1 => "?".to_string(),
  });
  let body = node.field("body");
  let mut children = Vec::new();

  if let Some(b) = body {
    for child in b.children() {
      if !child.is_named() {
        continue;
      }
      children.extend(_node_to_decls(&child, src, adapter));
    }
  }

  let sig = if name.is_empty() {
    "namespace".to_string()
  } else {
    format!("namespace {name}")
  };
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
    visibility: String::new(),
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

/// A declaration for each constant of `const MIN = 1, MAX = 9;`. One of several is
/// only its own part of the statement, so a change to another is none to it.
fn _const_to_decls<'a, D: Doc>(node: &Node<'a, D>) -> Vec<Declaration> {
  let (visibility, modifiers) = _php_modifiers(node);
  let elements = node.children().filter(|c| c.kind() == "const_element");
  let elements: Vec<_> = elements.collect();
  let is_only = elements.len() == 1;
  // `public const int`
  let head = node.children().take_while(|c| c.kind() != "const_element");
  let head = head.filter(|c| !matches!(c.kind().as_ref(), "comment" | "ERROR"));
  let (attributes, head): (Vec<_>, Vec<_>) = head.partition(|c| c.kind() == "attribute_list");
  let start = attributes.first().or(head.first());
  let start = start.map(|c| c.range().start);
  let head: Vec<_> = head.iter().map(|c| collapse_ws(&c.text())).collect();
  let head = head.join(" ");
  let to_decl = |element: &Node<'a, D>| {
    // The grammar gives `const TRUE = OTHER;` no name, and the value has one.
    let mut parts = element.children().take_while(|c| c.kind() != "=");
    let name = parts.find(|c| c.kind() == "name")?.text();
    let signature = format!("{head} {name}");
    let whole = if is_only { node } else { element };
    let kind = (DeclarationKind::Field, "const");
    let mut decl = _plain_decl(whole, kind, name.to_string(), signature);
    decl.visibility = visibility.clone();
    decl.modifiers = modifiers.clone();
    Some(decl)
  };
  let mut decls: Vec<_> = elements.iter().filter_map(to_decl).collect();
  // What several share, `#[Attribute] public const`, is no text of the class around them.
  if !is_only {
    for d in &mut decls {
      d.attrs = attributes.iter().map(|a| collapse_ws(&a.text())).collect();
    }
    if let (Some(first), Some(start)) = (decls.first_mut(), start) {
      first.doc_start_byte = start;
    }
  }
  decls
}

/// `case Hearts = "H";`
fn _enum_case_to_decl<'a, D: Doc>(node: &Node<'a, D>) -> Option<Declaration> {
  let start = node.children().find(|c| c.kind() == "case")?.range().start;
  let text = node.text();
  let text = collapse_ws(&text[start - node.range().start..]);
  let signature = text.trim_end_matches(';').trim().to_string();
  let kind = (DeclarationKind::EnumMember, "case");
  let name = field_text(node, "name")?;
  Some(_plain_decl(node, kind, name, signature))
}

/// A declaration with nothing but a name and a signature.
fn _plain_decl<D: Doc>(
  node: &Node<D>,
  (kind, native_kind): (DeclarationKind, &str),
  name: String,
  signature: String,
) -> Declaration {
  let range = node.range();
  Declaration {
    kind,
    name,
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
    native_kind: Some(native_kind.to_string()),
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls: Vec::new(),
  }
}

fn _property_to_decl<'a, D: Doc>(node: &Node<'a, D>, _src: &[u8]) -> Option<Declaration> {
  let mut names = Vec::new();
  for child in node.children() {
    if child.kind() == "property_element" {
      if let Some(name) = child.field("name") {
        names.push(collapse_ws(&name.text()).trim().to_string());
      }
    }
  }

  if names.is_empty() {
    return None;
  }

  let (visibility, modifiers) = _php_modifiers(node);

  // PHP property names from tree-sitter already include the `$` prefix.
  let mut sig = String::new();
  if !visibility.is_empty() {
    sig.push_str(&visibility);
    sig.push(' ');
  }
  for m in &modifiers {
    sig.push_str(m);
    sig.push(' ');
  }
  sig.push_str(&format!("{} ...", names[0]));
  let range = node.range();
  Some(Declaration {
    kind: DeclarationKind::Field,
    name: names.join(", "),
    signature: sig,
    bases: Vec::new(),
    attrs: Vec::new(),
    docs: Vec::new(),
    docs_inside: false,
    group: None,
    visibility,
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: range.start,
    native_kind: Some("property".to_string()),
    modifiers,
    deprecated: false,
    children: Vec::new(),
    calls: Vec::new(),
  })
}

fn _class_extends<'a, D: Doc>(node: &Node<'a, D>) -> Vec<String> {
  _clause_type_names(node, "base_clause")
}

/// Supertypes named by `implements`.
fn _class_implements<'a, D: Doc>(node: &Node<'a, D>) -> Vec<String> {
  _clause_type_names(node, "class_interface_clause")
}

/// The type names inside a `base_clause` or `class_interface_clause` child.
///
/// Both clauses are ordinary child nodes rather than named fields. Keywords
/// and commas are anonymous, so taking every named child other than `comment`
/// keeps all type-name forms (including `qualified_name` and `relative_name`)
/// without an allowlist that drops unfamiliar forms silently.
fn _clause_type_names<'a, D: Doc>(node: &Node<'a, D>, clause: &str) -> Vec<String> {
  let mut out = Vec::new();
  for c in node.children().filter(|c| c.kind() == clause) {
    for name in c.children() {
      if !name.is_named() || name.kind() == "comment" {
        continue;
      }
      let text = collapse_ws(&name.text()).trim().to_string();
      if !text.is_empty() {
        out.push(text);
      }
    }
  }
  out
}

fn _function_params<'a, D: Doc>(node: &Node<'a, D>, _src: &[u8]) -> Vec<String> {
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
  for part in super::base::calling_parts(node, node.field("body"), "formal_parameters") {
    _walk_calls_in_body(&part, src, &mut out);
  }
  out
}

/// Every call below `node`. Nothing in a body is a declaration of its own, so the
/// calls in a closure, an arrow function and the methods of an anonymous class
/// are the enclosing one's (#330).
fn _walk_calls_in_body<'a, D: Doc>(node: &Node<'a, D>, src: &[u8], out: &mut Vec<CallSite>) {
  let mut around = super::base::Around::default();
  crate::adapters::base::walk_preorder(node, |node| {
    around.reach(node);
    let call = match node.kind().as_ref() {
      "declaration_list" | "enum_declaration_list" => {
        around.enter(node, Some(("$this", _method_names(node))));
        None
      }
      "function_call_expression" => _call_site_from_function_call_php(node, src),
      "member_call_expression" | "nullsafe_member_call_expression" => {
        _call_site_from_member_call_php(node, src)
      }
      "scoped_call_expression" => _call_site_from_scoped_call_php(node, src).map(|mut cs| {
        // `self::` in an anonymous class is that one.
        if cs.receiver.as_deref() == Some("self") && around.is_in_object() {
          cs.receiver = Some("$this".to_string());
        }
        cs
      }),
      "object_creation_expression" => _call_site_from_object_creation_php(node, src),
      _ => None,
    };
    out.extend(call.and_then(|cs| around.settle(cs, false)));
    true
  });
}

/// The names of the methods in `body`, that of a class.
fn _method_names<'a, D: Doc>(body: &Node<'a, D>) -> Rc<HashSet<String>> {
  let methods = body.children().filter(|m| m.kind() == "method_declaration");
  Rc::new(methods.filter_map(|m| field_text(&m, "name")).collect())
}

fn _call_site_from_function_call_php<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
) -> Option<CallSite> {
  let func = node.field("function")?;
  let (name, receiver) = _split_callee_php(&func, src)?;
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

fn _call_site_from_member_call_php<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<CallSite> {
  let name_node = node.field("name")?;
  let object = node.field("object");
  let name = _bare_name_text_php(&name_node, src);
  if name.is_empty() {
    return None;
  }
  let receiver = object.map(|o| collapse_ws(&String::from_utf8_lossy(&src[o.range()])));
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

fn _call_site_from_scoped_call_php<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<CallSite> {
  let name_node = node.field("name")?;
  let scope = node.field("scope");
  let name = _bare_name_text_php(&name_node, src);
  if name.is_empty() {
    return None;
  }
  // Strip a leading `\` from the namespaced scope so `\Foo\Greeter` and
  // `Foo\Greeter` normalise to the same receiver — otherwise the resolver
  // sees them as two distinct receiver types. The late-binding keywords
  // (`self`, `static`) are no class names but the class around the call, and
  // `parent` is what other languages call `super`.
  let receiver = scope.map(|s| {
    let text = collapse_ws(&String::from_utf8_lossy(&src[s.range()]))
      .trim_start_matches('\\')
      .to_string();
    // PHP keywords are case-insensitive: `SELF::` / `Static::` are the
    // same late-binding scopes as their lowercase forms.
    match text.to_ascii_lowercase().as_str() {
      "parent" => "super".to_string(),
      "self" | "static" => "self".to_string(),
      _ => text,
    }
  });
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

fn _call_site_from_object_creation_php<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
) -> Option<CallSite> {
  // `object_creation_expression` has no fields; the class reference is the
  // first named child that isn't `arguments` or `anonymous_class`.
  let class_ref = node.children().find(|c| {
    if !c.is_named() {
      return false;
    }
    let k = c.kind();
    let k: &str = k.as_ref();
    !matches!(k, "arguments" | "anonymous_class")
  })?;
  // Unwrap `new (Class)()` — the class ref appears wrapped in a
  // parenthesized_expression. Drill once to find the inner reference.
  let class_ref = if class_ref.kind().as_ref() == "parenthesized_expression" {
    class_ref
      .clone()
      .children()
      .find(|c| c.is_named())
      .unwrap_or(class_ref)
  } else {
    class_ref
  };
  // Dynamic class instantiation (`new $cls()`, `new ${...}`) names a
  // runtime value, not a callable — skip rather than emit a `$cls` edge
  // that no resolver pass can ever match.
  let kind_str = class_ref.kind();
  let kind_str: &str = kind_str.as_ref();
  if matches!(kind_str, "variable_name" | "dynamic_variable_name") {
    return None;
  }
  let raw = String::from_utf8_lossy(&src[class_ref.range()]).to_string();
  let name = _last_php_name_segment(&raw);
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

fn _split_callee_php<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
) -> Option<(String, Option<String>)> {
  let kind = node.kind();
  let kind: &str = kind.as_ref();
  match kind {
    "name" => {
      let text = String::from_utf8_lossy(&src[node.range()]).to_string();
      Some((text, None))
    }
    "variable_name" | "dynamic_variable_name" => {
      // `$func()` calls a value, not a named function — no static
      // resolution is possible. Skip rather than emit a `$func` edge
      // that no resolver pass can ever match.
      None
    }
    "qualified_name" | "relative_name" => {
      // `\Foo\bar()` is a free-function call with a namespace prefix,
      // not a method call on `Foo`. Drop the namespace and emit the
      // bare function name with `receiver: None` so pass A/B in
      // resolve.rs can match it against the global symbol table —
      // the resolver gates pass B promotion on the absence of a
      // receiver, and PHP namespace-prefixed calls are still free
      // functions semantically.
      let raw = String::from_utf8_lossy(&src[node.range()]).to_string();
      let collapsed = collapse_ws(&raw);
      let name = collapsed
        .rsplit('\\')
        .next()
        .unwrap_or(&collapsed)
        .trim()
        .to_string();
      if name.is_empty() {
        return None;
      }
      Some((name, None))
    }
    "parenthesized_expression" => {
      let inner = node.children().find(|c| c.is_named())?;
      _split_callee_php(&inner, src)
    }
    _ => {
      let raw = String::from_utf8_lossy(&src[node.range()]).to_string();
      let collapsed = collapse_ws(&raw);
      if collapsed.is_empty() {
        return None;
      }
      Some((collapsed, None))
    }
  }
}

fn _bare_name_text_php<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> String {
  let raw = String::from_utf8_lossy(&src[node.range()]).to_string();
  collapse_ws(&raw).trim().to_string()
}

fn _last_php_name_segment(text: &str) -> String {
  let collapsed = collapse_ws(text);
  let trimmed = collapsed.trim();
  trimmed
    .rsplit('\\')
    .next()
    .unwrap_or(trimmed)
    .trim()
    .to_string()
}
