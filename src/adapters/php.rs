use super::base::{collapse_ws, count_parse_errors, field_text, LanguageAdapter};
use crate::core::{CallKind, CallSite, Declaration, DeclarationKind, ParseResult, ReceiverScope};
use ast_grep_core::{Doc, Node};
use std::path::Path;

pub struct PhpAdapter;

impl LanguageAdapter for PhpAdapter {
  fn language_name(&self) -> &'static str {
    "php"
  }

  fn parse<'a, D: Doc>(&self, path: &Path, source: &[u8], root: Node<'a, D>) -> ParseResult {
    let mut decls = Vec::new();
    _walk_program(&root, source, &mut decls);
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

fn _walk_program<'a, D: Doc>(node: &Node<'a, D>, src: &[u8], out: &mut Vec<Declaration>) {
  for child in node.children() {
    if !child.is_named() {
      continue;
    }
    if let Some(decl) = _node_to_decl(&child, src, false) {
      out.push(decl);
    }
  }
}

fn _node_to_decl<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  inside_class: bool,
) -> Option<Declaration> {
  let kind = node.kind();

  if kind == "class_declaration" || kind == "interface_declaration" || kind == "trait_declaration" {
    return _class_to_decl(node, src);
  } else if kind == "function_definition" {
    return _function_to_decl(node, src, inside_class);
  } else if kind == "method_declaration" {
    return _method_to_decl(node, src);
  } else if kind == "namespace_definition" {
    return _namespace_to_decl(node, src);
  } else if kind == "const_declaration" || kind == "class_const_declaration" {
    return _const_to_decl(node, src);
  } else if kind == "property_declaration" {
    return _property_to_decl(node, src);
  }

  None
}

fn _class_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  let name = field_text(node, "name").unwrap_or_else(|| "?".to_string());

  let kind = node.kind();
  let kind_str = if kind == "interface_declaration" {
    "interface"
  } else if kind == "trait_declaration" {
    "trait"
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
      if let Some(decl) = _node_to_decl(&child, src, true) {
        children.push(decl);
      }
    }
  }

  let mut sig = format!("{} {}", kind_str, name);
  let mut bases = Vec::new();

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

fn _function_to_decl<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  _inside_class: bool,
) -> Option<Declaration> {
  let name = field_text(node, "name").unwrap_or_else(|| "?".to_string());
  let params = _function_params(node, src);

  let return_type = node
    .field("return_type")
    .map(|t| collapse_ws(&t.text()).trim().to_string());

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

  let return_type = node
    .field("return_type")
    .map(|t| collapse_ws(&t.text()).trim().to_string());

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

fn _namespace_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  let name = field_text(node, "name").unwrap_or_else(|| "?".to_string());
  let body = node.field("body");
  let mut children = Vec::new();

  if let Some(b) = body {
    for child in b.children() {
      if !child.is_named() {
        continue;
      }
      if let Some(decl) = _node_to_decl(&child, src, false) {
        children.push(decl);
      }
    }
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

fn _const_to_decl<'a, D: Doc>(node: &Node<'a, D>, _src: &[u8]) -> Option<Declaration> {
  let name = node
    .field("left")
    .or_else(|| node.field("name"))
    .map(|n| collapse_ws(&n.text()).trim().to_string())
    .unwrap_or_else(|| "?".to_string());

  let sig = format!("const {}", name);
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
    native_kind: Some("const".to_string()),
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls: Vec::new(),
  })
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
  let mut extends = Vec::new();
  let base_clause = node.field("extends");
  if let Some(bc) = base_clause {
    for child in bc.children() {
      if child.is_named() {
        let text = collapse_ws(&child.text()).trim().to_string();
        if !text.is_empty() {
          extends.push(text);
        }
      }
    }
  }
  extends
}

fn _class_implements<'a, D: Doc>(node: &Node<'a, D>) -> Vec<String> {
  let mut implements = Vec::new();
  let impl_clause = node.field("implements");
  if let Some(ic) = impl_clause {
    for child in ic.children() {
      if child.is_named() {
        let text = collapse_ws(&child.text()).trim().to_string();
        if !text.is_empty() {
          implements.push(text);
        }
      }
    }
  }
  implements
}

fn _function_params<'a, D: Doc>(node: &Node<'a, D>, _src: &[u8]) -> Vec<String> {
  let mut params = Vec::new();
  let param_list = node.field("parameters");
  if let Some(pl) = param_list {
    for child in pl.children() {
      if child.is_named() {
        let text = collapse_ws(&child.text()).trim().to_string();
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
  let body = node.field("body").unwrap_or_else(|| node.clone());
  _walk_calls_in_body(&body, src, &mut out);
  // Only a call with a receiver needs its type, and the lookup walks up
  // the tree, which costs a deep node its depth.
  if out.iter().any(|c| c.receiver.is_some()) {
    _receiver_types(node, &body).fill(&mut out);
  }
  out
}

// ---------------------------------------------------------------------------
// Receiver types (#277)
// ---------------------------------------------------------------------------

/// The types the syntax gives the variables a method binds, for
/// `CallSite::receiver_type`: its typed parameters, each `$x = new Foo()`,
/// `$this` (the class around it), and `$this->f` for a property the class
/// declares with a type or promotes from a typed constructor parameter.
/// Any other binding (`$x = f()`, a `foreach` variable, a closure
/// parameter) binds the variable with no type.
fn _receiver_types<'a, D: Doc>(
  func: &Node<'a, D>,
  body: &Node<'a, D>,
) -> super::base::ReceiverTypes {
  let mut out = super::base::ReceiverTypes::default();
  let class = _php_enclosing_class(func);
  let class_name = class
    .as_ref()
    .and_then(|c| c.field("name"))
    .map(|n| n.text().to_string());
  let ty = |t: &Node<'a, D>| _php_type_name(t, class_name.as_deref());
  if let Some(params) = func.field("parameters") {
    _php_bind_params(&mut out, &params, &ty);
  }
  crate::adapters::base::walk_preorder(body, |n| {
    match n.kind().as_ref() {
      "class_declaration" | "function_definition" | "method_declaration" => return false,
      "assignment_expression" => {
        if let Some(left) = n.field("left").filter(|l| l.kind() == "variable_name") {
          let t = n
            .field("right")
            .filter(|r| r.kind() == "object_creation_expression")
            .and_then(|r| {
              r.children()
                .find(|c| matches!(c.kind().as_ref(), "name" | "qualified_name"))
            })
            .and_then(|t| ty(&t));
          out.bind(&left.text(), t);
        }
      }
      "foreach_statement" => {
        for v in n.children().filter(|c| c.kind() == "variable_name").skip(1) {
          out.bind(&v.text(), None);
        }
        for p in n.children().filter(|c| c.kind() == "pair") {
          for v in p.children().filter(|c| c.kind() == "variable_name") {
            out.bind(&v.text(), None);
          }
        }
      }
      "anonymous_function" | "arrow_function" => {
        if let Some(params) = n.field("parameters") {
          for p in params.children() {
            if let Some(v) = p
              .field("name")
              .or_else(|| p.children().find(|c| c.kind() == "variable_name"))
            {
              out.bind_in(n, &v.text(), None);
            }
          }
        }
      }
      _ => {}
    }
    true
  });
  if let Some(class) = class {
    out.bind_outer("$this", class_name.clone());
    if let Some(body) = class.field("body") {
      for m in body.children() {
        match m.kind().as_ref() {
          "property_declaration" => {
            let t = m
              .children()
              .find_map(|c| _php_type_name(&c, class_name.as_deref()));
            for el in m.children().filter(|c| c.kind() == "property_element") {
              if let Some(v) = el.children().find(|c| c.kind() == "variable_name") {
                let name = v.text();
                let name = name.trim_start_matches('$');
                out.bind_outer(&format!("$this->{name}"), t.clone());
              }
            }
          }
          "method_declaration" if m.field("name").is_some_and(|n| n.text() == "__construct") => {
            let Some(params) = m.field("parameters") else {
              continue;
            };
            for p in params
              .children()
              .filter(|c| c.kind() == "property_promotion_parameter")
            {
              let t = p
                .field("type")
                .and_then(|t| _php_type_name(&t, class_name.as_deref()));
              if let Some(v) = p
                .field("name")
                .or_else(|| p.children().find(|c| c.kind() == "variable_name"))
              {
                let name = v.text();
                let name = name.trim_start_matches('$');
                out.bind_outer(&format!("$this->{name}"), t);
              }
            }
          }
          _ => {}
        }
      }
    }
  }
  out
}

fn _php_bind_params<'a, D: Doc>(
  out: &mut super::base::ReceiverTypes,
  params: &Node<'a, D>,
  ty: &dyn Fn(&Node<'a, D>) -> Option<String>,
) {
  for p in params.children() {
    if !matches!(
      p.kind().as_ref(),
      "simple_parameter" | "property_promotion_parameter" | "variadic_parameter"
    ) {
      continue;
    }
    let t = if p.kind() == "variadic_parameter" {
      None
    } else {
      p.field("type").and_then(|t| ty(&t))
    };
    if let Some(v) = p
      .field("name")
      .or_else(|| p.children().find(|c| c.kind() == "variable_name"))
    {
      out.bind(&v.text(), t);
    }
  }
}

/// The class, trait or enum around a method.
fn _php_enclosing_class<'a, D: Doc>(func: &Node<'a, D>) -> Option<Node<'a, D>> {
  let mut n = func.parent();
  while let Some(cur) = n {
    match cur.kind().as_ref() {
      "class_declaration" | "trait_declaration" | "enum_declaration" | "interface_declaration" => {
        return Some(cur)
      }
      "program" => return None,
      _ => n = cur.parent(),
    }
  }
  None
}

/// A declared type as a name: `Foo` for `Foo`, `\A\Foo` and `?Foo`, the
/// class for `self` and `static`, `array` and `string` for a primitive.
/// `None` for a union, `mixed` and any other form.
fn _php_type_name<'a, D: Doc>(ty: &Node<'a, D>, class: Option<&str>) -> Option<String> {
  let name = match ty.kind().as_ref() {
    "named_type" | "optional_type" => {
      return _php_type_name(&ty.children().find(|c| c.is_named())?, class)
    }
    "name" => ty.text().to_string(),
    "qualified_name" => ty
      .children()
      .filter(|c| c.kind() == "name")
      .last()?
      .text()
      .to_string(),
    "primitive_type" => ty.text().to_string(),
    _ => return None,
  };
  match name.to_ascii_lowercase().as_str() {
    "self" | "static" => class.map(str::to_string),
    "mixed" | "object" | "callable" | "iterable" => None,
    _ => Some(name),
  }
}

fn _walk_calls_in_body<'a, D: Doc>(node: &Node<'a, D>, src: &[u8], out: &mut Vec<CallSite>) {
  crate::adapters::base::walk_preorder(node, |node| {
    let kind = node.kind();
    let kind: &str = kind.as_ref();
    if matches!(
      kind,
      "function_definition"
        | "method_declaration"
        | "anonymous_function"
        | "arrow_function"
        | "class_declaration"
        | "interface_declaration"
        | "trait_declaration"
        | "enum_declaration"
    ) {
      return false;
    }

    match kind {
      "function_call_expression" => {
        if let Some(cs) = _call_site_from_function_call_php(node, src) {
          out.push(cs);
        }
      }
      "member_call_expression" | "nullsafe_member_call_expression" => {
        if let Some(cs) = _call_site_from_member_call_php(node, src) {
          out.push(cs);
        }
      }
      "scoped_call_expression" => {
        if let Some(cs) = _call_site_from_scoped_call_php(node, src) {
          out.push(cs);
        }
      }
      "object_creation_expression" => {
        if let Some(cs) = _call_site_from_object_creation_php(node, src) {
          out.push(cs);
        }
      }
      _ => {}
    }
    true
  });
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
    expected_type: None,
    receiver_type: None,
    through_path: false,
    receiver_local: false,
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
    expected_type: None,
    receiver_type: None,
    through_path: false,
    receiver_local: false,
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
  // sees them as two distinct receiver types. Also drop the late-binding
  // keywords (`self`, `static`, `parent`) — they aren't class names, so
  // the resolver should treat the call as having no receiver and let
  // pass B match the bare method name in the global symbol table.
  let receiver = scope.and_then(|s| {
    let text = collapse_ws(&String::from_utf8_lossy(&src[s.range()]))
      .trim_start_matches('\\')
      .to_string();
    // PHP keywords are case-insensitive: `SELF::` / `Static::` are the
    // same late-binding scopes as their lowercase forms.
    if matches!(
      text.to_ascii_lowercase().as_str(),
      "self" | "static" | "parent"
    ) {
      None
    } else {
      Some(text)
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
    expected_type: None,
    receiver_type: None,
    through_path: false,
    receiver_local: false,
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
    expected_type: None,
    receiver_type: None,
    through_path: false,
    receiver_local: false,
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
