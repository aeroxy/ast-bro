use super::base::{collapse_ws, count_parse_errors, field_text, LanguageAdapter};
use crate::core::{CallKind, CallSite, Declaration, DeclarationKind, ParseResult, ReceiverScope};
use ast_grep_core::{Doc, Node};
use std::path::Path;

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
  let kind = node.kind();

  if kind == "module" {
    return _module_to_decl(node, src);
  } else if kind == "class" {
    return _class_to_decl(node, src);
  } else if kind == "method" {
    return _method_to_decl(node, src);
  } else if kind == "singleton_method" {
    return _singleton_method_to_decl(node, src);
  } else if kind == "call" {
    return _call_to_decl(node, src);
  } else if kind == "assignment" {
    // tree-sitter-ruby uses one `assignment` kind for both regular and
    // constant assignments — distinguish by the LHS shape.
    if node.field("left").is_some_and(|l| l.kind() == "constant") {
      return _constant_to_decl(node, src);
    }
    return _assignment_to_decl(node, src);
  }

  None
}

fn _module_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  let name = _module_name(node, src)?;
  let body = node.field("body");
  let mut children = Vec::new();

  if let Some(b) = body {
    for child in b.children() {
      if !child.is_named() {
        continue;
      }
      if child.kind() == "singleton_class" {
        children.extend(_singleton_class_decls(&child, src));
        continue;
      }
      if let Some(decl) = _node_to_decl(&child, src) {
        children.push(decl);
      }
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
    calls: Vec::new(),
  })
}

fn _class_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  let name = field_text(node, "name").unwrap_or_else(|| "?".to_string());
  let superclass = node
    .field("superclass")
    .map(|s| collapse_ws(&s.text()).trim().to_string())
    .unwrap_or_default();

  let body = node.field("body");
  let mut children = Vec::new();

  if let Some(b) = body {
    // Ruby's `private` / `protected` / `public` are bare identifiers that
    // change the visibility scope for every method definition that
    // follows in the same body. Track the running state.
    let mut current_vis = String::new();
    for child in b.children() {
      if !child.is_named() {
        continue;
      }
      // A `class << self` block keeps its own visibility scope: the class
      // body's `private` does not reach the methods inside it.
      if child.kind() == "singleton_class" {
        children.extend(_singleton_class_decls(&child, src));
        continue;
      }
      if child.kind() == "identifier" {
        let text = collapse_ws(&child.text()).trim().to_string();
        if matches!(text.as_str(), "private" | "protected" | "public") {
          current_vis = if text == "public" {
            String::new()
          } else {
            text
          };
          continue;
        }
      }
      if let Some(mut decl) = _node_to_decl(&child, src) {
        if decl.visibility.is_empty()
          && matches!(decl.kind, DeclarationKind::Method)
          && !current_vis.is_empty()
        {
          decl.visibility = current_vis.clone();
          // Reflect the visibility in the rendered signature so it
          // shows up in outline/digest output.
          decl.signature = format!("{} {}", current_vis, decl.signature);
        }
        children.push(decl);
      }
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
    calls: Vec::new(),
  })
}

/// The declarations of a `class << self` block, as the enclosing class's or
/// module's own (#85). A `def` inside it defines the same method as
/// `def self.name`, so it reads the same in the outline and joins the call
/// graph under the same qualified name; `attr_*` and the rest are read as in
/// any body. `private` / `protected` / `public` set the visibility of the
/// methods that follow, as in a class body. `class << other` opens another
/// object's singleton class, and a `def self.x` inside the block defines a
/// method on the singleton class itself: both are left out, as before.
fn _singleton_class_decls<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Vec<Declaration> {
  let mut out = Vec::new();
  if node.field("value").is_none_or(|v| v.kind() != "self") {
    return out;
  }
  let Some(body) = node.field("body") else {
    return out;
  };
  let mut current_vis = String::new();
  for child in body.children() {
    if !child.is_named() {
      continue;
    }
    if child.kind() == "identifier" {
      let text = collapse_ws(&child.text()).trim().to_string();
      if matches!(text.as_str(), "private" | "protected" | "public") {
        current_vis = if text == "public" {
          String::new()
        } else {
          text
        };
        continue;
      }
    }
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
        d
      })
    } else {
      _node_to_decl(&child, src)
    };
    if let Some(mut decl) = decl {
      if matches!(decl.kind, DeclarationKind::Method) && !current_vis.is_empty() {
        decl.visibility = current_vis.clone();
        decl.signature = format!("{} {}", current_vis, decl.signature);
      }
      out.push(decl);
    }
  }
  out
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
      .map(|a| collapse_ws(&a.text()).trim().to_string())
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
      .map(|a| collapse_ws(&a.text()).trim().to_string())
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

/// The types the syntax gives the local variables of a method, for
/// `CallSite::receiver_type`: `x = Foo.new(…)` gives `Foo`, and
/// `x = A::Foo.new(…)` gives `A::Foo`. Any other binding (a parameter, a
/// block parameter, an assignment of another value) binds the name with no
/// type. Ruby names
/// no other types, and `self` may reach a method a module mixes in, which
/// the call graph does not record as a base.
fn _receiver_types<'a, D: Doc>(
  func: &Node<'a, D>,
  body: &Node<'a, D>,
) -> super::base::ReceiverTypes {
  let mut out = super::base::ReceiverTypes::default();
  let bind_params = |out: &mut super::base::ReceiverTypes, params: &Node<'a, D>| {
    crate::adapters::base::walk_preorder(params, |c| {
      if c.kind() == "identifier" {
        out.bind(&c.text(), None);
      }
      // A default value is no binding.
      !matches!(
        c.kind().as_ref(),
        "optional_parameter" | "keyword_parameter"
      ) || {
        if let Some(name) = c.field("name") {
          out.bind(&name.text(), None);
        }
        false
      }
    });
  };
  if let Some(params) = func.field("parameters") {
    bind_params(&mut out, &params);
  }
  crate::adapters::base::walk_preorder(body, |n| {
    match n.kind().as_ref() {
      "method" | "singleton_method" | "class" | "module" => return false,
      "assignment" | "operator_assignment" => {
        if let Some(left) = n.field("left").filter(|l| l.kind() == "identifier") {
          let t = if n.kind() == "assignment" {
            n.field("right").and_then(|r| _rb_constructed_type(&r))
          } else {
            None
          };
          out.bind(&left.text(), t);
        }
      }
      "block_parameters" | "lambda_parameters" => bind_params(&mut out, n),
      "for" => {
        if let Some(pattern) = n.field("pattern") {
          bind_params(&mut out, &pattern);
        }
      }
      _ => {}
    }
    true
  });
  out
}

/// `Foo` for `Foo.new(…)`, `A::Foo` for `A::Foo.new(…)`: the path's first
/// name says whether the type is the project's.
fn _rb_constructed_type<'a, D: Doc>(value: &Node<'a, D>) -> Option<String> {
  if value.kind() != "call" || value.field("method").is_none_or(|m| m.text() != "new") {
    return None;
  }
  let recv = value.field("receiver")?;
  match recv.kind().as_ref() {
    "constant" => Some(recv.text().to_string()),
    "scope_resolution" => Some(recv.text().trim_start_matches("::").to_string()),
    _ => None,
  }
}

fn _walk_calls_in_body<'a, D: Doc>(node: &Node<'a, D>, src: &[u8], out: &mut Vec<CallSite>) {
  crate::adapters::base::walk_preorder(node, |node| {
    let kind = node.kind();
    let kind: &str = kind.as_ref();
    // A nested definition is its own scope. A `-> { }` lambda literal is
    // not: like a `lambda { }` or `proc { }` block it is a closure over the
    // enclosing method, so its calls count for that method (#88).
    if matches!(kind, "method" | "singleton_method" | "class" | "module") {
      return false;
    }

    if kind == "call" {
      // The setter a write runs: `Conf.level = 3` runs `level=`, not the
      // getter (#87), and `Factory.new = x` runs `new=`, not a construction.
      let setter = || {
        _call_site_from_call_ruby(node, src, true).map(|cs| CallSite {
          name: format!("{}=", cs.name),
          ..cs
        })
      };
      match _attribute_write(node) {
        None => out.extend(_call_site_from_call_ruby(node, src, false)),
        Some(AttributeWrite::Set) => out.extend(setter()),
        // `Conf.level += 1` reads through the getter, then writes through
        // the setter; the read keeps its own reading, so
        // `Factory.new ||= x` still constructs a `Factory`.
        Some(AttributeWrite::Update) => {
          out.extend(_call_site_from_call_ruby(node, src, false));
          out.extend(setter());
        }
      }
    }
    true
  });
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
    expected_type: None,
    receiver_type: None,
    through_path: false,
    receiver_local: false,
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
