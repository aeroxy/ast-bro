use super::base::{collapse_ws, count_parse_errors, field_text, LanguageAdapter};
use crate::core::{
  CallKind, CallSite, Declaration, DeclarationKind, ImportBinding, ParseResult, ReceiverScope,
};
use ast_grep_core::{Doc, Node};
use std::path::Path;

pub struct PythonAdapter;

impl LanguageAdapter for PythonAdapter {
  fn language_name(&self) -> &'static str {
    "python"
  }

  fn parse<'a, D: Doc>(&self, path: &Path, source: &[u8], root: Node<'a, D>) -> ParseResult {
    let mut decls = Vec::new();
    _walk_module(&root, source, &mut decls);
    let mut imports = Vec::new();
    _walk_imports(&root, source, &mut imports);
    ParseResult {
      path: path.to_path_buf(),
      language: self.language_name(),
      source: source.to_vec(),
      line_count: source.iter().filter(|&&b| b == b'\n').count() + 1,
      declarations: decls,
      error_count: count_parse_errors(root.clone()),
      imports,
      object_properties: Vec::new(),
    }
  }
}

fn _walk_module<'a, D: Doc>(node: &Node<'a, D>, src: &[u8], out: &mut Vec<Declaration>) {
  for child in node.children() {
    if !child.is_named() {
      continue;
    }
    if let Some(decl) = _node_to_decl(&child, src, false) {
      out.push(decl);
    }
  }
}

fn _walk_class_body<'a, D: Doc>(block: &Node<'a, D>, src: &[u8]) -> Vec<Declaration> {
  let mut children = Vec::new();
  for c in block.children() {
    if !c.is_named() {
      continue;
    }
    if let Some(decl) = _node_to_decl(&c, src, true) {
      children.push(decl);
    }
  }
  children
}

fn _node_to_decl<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  inside_class: bool,
) -> Option<Declaration> {
  let kind = node.kind();

  if kind == "decorated_definition" {
    let mut decorators = Vec::new();
    for c in node.children() {
      if c.kind() == "decorator" {
        decorators.push(collapse_ws(&c.text()));
      }
    }
    let definition = node.field("definition")?;
    let mut decl = _node_to_decl(&definition, src, inside_class)?;

    let mut new_attrs = decorators.clone();
    new_attrs.extend(decl.attrs);
    decl.attrs = new_attrs;

    decl.start_line = node.start_pos().line() + 1;
    decl.start_byte = node.range().start;
    let ds_byte = if decl.doc_start_byte > 0 {
      std::cmp::min(decl.doc_start_byte, node.range().start)
    } else {
      node.range().start
    };
    decl.doc_start_byte = ds_byte;

    if inside_class
      && decl.kind == DeclarationKind::Method
      && decorators.iter().any(|d| _is_property_decorator(d))
    {
      decl.kind = DeclarationKind::Property;
    }
    return Some(decl);
  }

  if kind == "class_definition" {
    return Some(_class_to_decl(node, src));
  }

  if kind == "function_definition" {
    return Some(_function_to_decl(node, src, inside_class));
  }

  if kind == "expression_statement" {
    for inner in node.children() {
      if inner.kind() == "assignment" {
        return _assignment_to_decl(&inner, src);
      }
    }
    return None;
  }

  if kind == "assignment" {
    return _assignment_to_decl(node, src);
  }

  None
}

/// Whether a decorator makes the method it decorates part of a property.
///
/// That is `@property` itself, and the `@<name>.setter`, `@<name>.deleter`,
/// and `@<name>.getter` accessors that the resulting property object exposes,
/// so the setter of a property is a property member exactly as its getter is.
fn _is_property_decorator(decorator: &str) -> bool {
  _decorator_name(decorator) == Some("@property") || accessor_target(decorator).is_some()
}

/// Returns the property a decorator adds an accessor to: `size` for
/// `@size.setter`, `@size.deleter`, and `@size.getter`, and `None` for any
/// other decorator.
pub(crate) fn accessor_target(decorator: &str) -> Option<&str> {
  let name = _decorator_name(decorator)?.strip_prefix('@')?;
  [".setter", ".deleter", ".getter"]
    .iter()
    .find_map(|accessor| name.strip_suffix(accessor))
    .filter(|prefix| !prefix.is_empty())
}

/// Returns the first word of a decorator, ignoring a comment on the same line,
/// as in `@size.setter  # validates` or `@size.setter#validates`.
fn _decorator_name(decorator: &str) -> Option<&str> {
  decorator
    .split('#')
    .next()
    .unwrap_or_default()
    .split_whitespace()
    .next()
}

fn _class_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Declaration {
  let name = field_text(node, "name").unwrap_or_else(|| "?".to_string());
  let bases = _class_bases(node, src);
  let body = node.field("body");

  let docs = body
    .as_ref()
    .map(|b| _docstring(b, src))
    .unwrap_or_default();
  let children = body
    .as_ref()
    .map(|b| _walk_class_body(b, src))
    .unwrap_or_default();

  let mut sig = format!("class {}", name);
  if !bases.is_empty() {
    sig.push('(');
    sig.push_str(&bases.join(", "));
    sig.push(')');
  }

  let range = node.range();
  Declaration {
    kind: DeclarationKind::Class,
    name: name.clone(),
    signature: sig,
    bases,
    attrs: Vec::new(),
    docs,
    docs_inside: true,
    group: None,
    visibility: _visibility_for_name(&name),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: range.start,
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children,
    calls: Vec::new(),
  }
}

fn _function_to_decl<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  inside_class: bool,
) -> Declaration {
  let name = field_text(node, "name").unwrap_or_else(|| "?".to_string());
  let body = node.field("body");

  let docs = body
    .as_ref()
    .map(|b| _docstring(b, src))
    .unwrap_or_default();
  let sig = _function_signature(node, src);

  let kind = if inside_class && name == "__init__" {
    DeclarationKind::Constructor
  } else if inside_class {
    DeclarationKind::Method
  } else {
    DeclarationKind::Function
  };

  let range = node.range();
  let mut calls = Vec::new();
  if let Some(b) = body.as_ref() {
    _walk_calls_in_body(b, src, &mut calls);
    _receiver_types(node, b).fill(&mut calls);
  }
  Declaration {
    kind,
    name: name.clone(),
    signature: sig,
    bases: Vec::new(),
    attrs: Vec::new(),
    docs,
    docs_inside: true,
    group: None,
    visibility: _visibility_for_name(&name),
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

fn _assignment_to_decl<'a, D: Doc>(node: &Node<'a, D>, _src: &[u8]) -> Option<Declaration> {
  let left = node.field("left")?;
  if left.kind() != "identifier" {
    return None;
  }
  let name = left.text().into_owned();

  let type_str = node
    .field("type")
    .map(|t| t.text().trim_start_matches(':').trim().to_string());

  let sig = if let Some(t) = type_str {
    format!("{}: {}", name, t)
  } else {
    name.clone()
  };

  let range = node.range();
  Some(Declaration {
    kind: DeclarationKind::Field,
    name: name.clone(),
    signature: sig,
    bases: Vec::new(),
    attrs: Vec::new(),
    docs: Vec::new(),
    docs_inside: false,
    group: None,
    visibility: _visibility_for_name(&name),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: 0,
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls: Vec::new(),
  })
}

fn _function_signature<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> String {
  let body = node.field("body");
  let end_byte = body.map(|b| b.range().start).unwrap_or(node.range().end);
  let start_byte = node.range().start;

  let text = String::from_utf8_lossy(&src[start_byte..end_byte]).to_string();
  let text = collapse_ws(&text);
  text.trim_end_matches(&[' ', ':'][..]).to_string()
}

fn _class_bases<'a, D: Doc>(node: &Node<'a, D>, _src: &[u8]) -> Vec<String> {
  let sup = node.field("superclasses");
  let mut out = Vec::new();
  if let Some(s) = sup {
    for c in s.children() {
      if !c.is_named() {
        continue;
      }
      // A metaclass keyword is no base, and a comment between the bases
      // is a named node too: SQLAlchemy writes one inside a base list (#79).
      if matches!(c.kind().as_ref(), "keyword_argument" | "comment") {
        continue;
      }
      let t = collapse_ws(&c.text());
      if !t.is_empty() {
        out.push(t);
      }
    }
  }
  out
}

fn _docstring<'a, D: Doc>(block: &Node<'a, D>, _src: &[u8]) -> Vec<String> {
  for c in block.children() {
    if !c.is_named() {
      continue;
    }
    if c.kind() == "expression_statement" {
      let mut inner = c.children().filter(|child| child.is_named());
      if let Some(i) = inner.next() {
        if i.kind() == "string" || i.kind() == "concatenated_string" {
          let text = i.text().into_owned();
          return text.lines().map(|s| s.to_string()).collect();
        }
      }
    }
    break;
  }
  Vec::new()
}

fn _visibility_for_name(name: &str) -> String {
  if name.starts_with("__") && name.ends_with("__") {
    String::new()
  } else if name.starts_with('_') {
    "private".to_string()
  } else {
    String::new()
  }
}

// ---------------------------------------------------------------------------
// Call-site extraction
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Receiver types (#277)
// ---------------------------------------------------------------------------

/// The types the syntax gives the names a function binds, for
/// `CallSite::receiver_type`: a parameter or a local with an annotation, a
/// local assigned a class call (`x = Foo()`, `x = mod.Foo()`), `self` in a
/// method (its class), and `self.f` for an attribute the class annotates
/// (`f: Foo` in its body) or assigns in a method (`self.f: Foo = …`,
/// `self.f = Foo()`). Any other binding (a loop, `with` or `except` target,
/// an assignment of another value) binds the name with no type.
fn _receiver_types<'a, D: Doc>(
  func: &Node<'a, D>,
  body: &Node<'a, D>,
) -> super::base::ReceiverTypes {
  let mut out = super::base::ReceiverTypes::default();
  let mut local_classes = Vec::new();
  let class = _enclosing_class(func);
  if let Some(params) = func.field("parameters") {
    for (i, p) in params.children().filter(|c| c.is_named()).enumerate() {
      let (name, ty) = match p.kind().as_ref() {
        "identifier" => (Some(p.clone()), None),
        // `*a` and `**a`: a tuple and a dict, of no type the syntax names.
        "list_splat_pattern" | "dictionary_splat_pattern" => {
          (p.children().find(|c| c.kind() == "identifier"), None)
        }
        "typed_parameter" => match p.children().find(|c| c.kind() == "identifier") {
          Some(name) => (Some(name), p.field("type").and_then(|t| _py_type_name(&t))),
          // `*a: int` annotates each element, not `a`.
          None => (
            p.children()
              .find(|c| c.kind().ends_with("splat_pattern"))
              .and_then(|s| s.children().find(|c| c.kind() == "identifier")),
            None,
          ),
        },
        "default_parameter" => (p.field("name"), None),
        "typed_default_parameter" => (
          p.field("name"),
          p.field("type").and_then(|t| _py_type_name(&t)),
        ),
        _ => (None, None),
      };
      let Some(name) = name else { continue };
      let name = name.text().to_string();
      // `self` is the class's instance.
      let ty = match (&class, i, name.as_str()) {
        (Some(c), 0, "self") => c.field("name").map(|n| n.text().to_string()),
        _ => ty,
      };
      out.bind(&name, ty);
    }
  }
  crate::adapters::base::walk_preorder(body, |n| {
    match n.kind().as_ref() {
      // A local class or function binds its name in the body.
      "class_definition" => {
        if let Some(name) = n.field("name") {
          local_classes.push(name.text().to_string());
          out.bind(&name.text(), None);
        }
        return false;
      }
      "function_definition" | "lambda" | "decorated_definition" => {
        let def = n.field("definition").unwrap_or_else(|| n.clone());
        if let Some(name) = def.field("name") {
          // A decorated class is a class of the body too.
          if def.kind() == "class_definition" {
            local_classes.push(name.text().to_string());
          }
          out.bind(&name.text(), None);
        }
        return false;
      }
      // `import other as a` in the body binds `a` to another module.
      "aliased_import" => {
        if let Some(alias) = n.field("alias") {
          out.bind(&alias.text(), None);
        }
      }
      // `from other import a` and `import a.b` bind `a` in the body too.
      "import_from_statement" => {
        let module = n.field("module_name");
        for c in n.children().filter(|c| c.kind() == "dotted_name") {
          if module.as_ref().is_none_or(|m| m.range() != c.range()) {
            out.bind(&c.text(), None);
          }
        }
      }
      "import_statement" => {
        for c in n.children().filter(|c| c.kind() == "dotted_name") {
          if let Some(first) = c.children().find(|x| x.kind() == "identifier") {
            out.bind(&first.text(), None);
          }
        }
      }
      // A capture in a `case` pattern (`case [a, b]`, `case Foo(y=a)`): a
      // single name, where a dotted name (`Color.RED`) is a value.
      "case_pattern" | "keyword_pattern" => {
        let value = match n.kind().as_ref() {
          "keyword_pattern" => n.children().filter(|c| c.is_named()).last(),
          _ => {
            let mut named = n.children().filter(|c| c.is_named());
            match (named.next(), named.next()) {
              (Some(only), None) => Some(only),
              _ => None,
            }
          }
        };
        if let Some(value) = value.filter(|v| v.kind() == "dotted_name") {
          let mut parts = value.children().filter(|c| c.is_named());
          if let (Some(name), None) = (parts.next(), parts.next()) {
            if name.text() != "_" {
              out.bind(&name.text(), None);
            }
          }
        }
      }
      "assignment" => {
        let ty = match n.field("type") {
          Some(t) => _py_type_name(&t),
          None => n.field("right").and_then(|r| _py_class_call(&r)),
        };
        if let Some(left) = n.field("left") {
          _py_bind_target(&mut out, &left, ty);
        }
      }
      "augmented_assignment" | "for_statement" | "for_in_clause" => {
        if let Some(left) = n.field("left") {
          _py_bind_target(&mut out, &left, None);
        }
      }
      "as_pattern" | "named_expression" => {
        // A `case … as a` names `a` with no field: it is the last name.
        let alias = n.field("alias").or_else(|| n.field("name")).or_else(|| {
          (n.kind() == "as_pattern")
            .then(|| n.children().filter(|c| c.kind() == "identifier").last())
            .flatten()
        });
        if let Some(alias) = alias {
          _py_bind_target(&mut out, &alias, None);
        }
      }
      _ => {}
    }
    true
  });
  if let Some(class) = class {
    for (attr, ty) in _class_attribute_types(&class) {
      out.bind(&format!("self.{attr}"), ty);
    }
  }
  out.forget(&local_classes);
  out
}

/// Bind the names an assignment target binds: `ty` for a plain name, none
/// for each name of a tuple or list target.
fn _py_bind_target<'a, D: Doc>(
  out: &mut super::base::ReceiverTypes,
  target: &Node<'a, D>,
  ty: Option<String>,
) {
  if target.kind() == "identifier" {
    out.bind(&target.text(), ty);
  } else {
    _py_target_names(target, &mut |name| out.bind(name, None));
  }
}

/// Each name an assignment, `for`, `with` or `as` target binds: a plain
/// name, and each name of a tuple or list target, also behind a `*`
/// (`first, *rest = xs`) or in parentheses (`with f() as (a, b)`). An
/// attribute or a subscript binds no name.
fn _py_target_names<'a, D: Doc>(target: &Node<'a, D>, f: &mut impl FnMut(&str)) {
  match target.kind().as_ref() {
    "identifier" => f(&target.text()),
    "pattern_list"
    | "tuple_pattern"
    | "list_pattern"
    | "as_pattern_target"
    | "tuple"
    | "list"
    | "list_splat_pattern"
    | "list_splat"
    | "parenthesized_expression" => {
      for c in target.children().filter(|c| c.is_named()) {
        _py_target_names(&c, f);
      }
    }
    _ => {}
  }
}

/// The names the module-level statements of a Python source bind, also
/// inside `if`, `try`, `for`, `while` and `with`: each import (`a` for
/// `import a.b`), each assignment, `for`, `with`, `except` or walrus
/// target, and each `def` and `class`, whose bodies are not walked. A star
/// import, which may bind any name, gives `*`. `CallGraph::package_names`
/// holds them for a package's `__init__.py`.
pub fn module_names(source: &[u8]) -> Vec<String> {
  let Ok(text) = std::str::from_utf8(source) else {
    return Vec::new();
  };
  let Some(ast) = crate::parse::ast_grep(ast_grep_language::SupportLang::Python, text) else {
    return Vec::new();
  };
  let mut out = Vec::new();
  let mut add = |name: &str| out.push(name.to_string());
  crate::adapters::base::walk_preorder(&ast.root(), |n| {
    match n.kind().as_ref() {
      "function_definition" | "class_definition" => {
        if let Some(name) = n.field("name") {
          add(&name.text());
        }
        return false;
      }
      "lambda" => return false,
      "import_statement" => {
        for c in n.children().filter(|c| c.is_named()) {
          match c.kind().as_ref() {
            "dotted_name" => {
              if let Some(first) = c.children().find(|x| x.kind() == "identifier") {
                add(&first.text());
              }
            }
            "aliased_import" => {
              if let Some(alias) = c.field("alias") {
                add(&alias.text());
              }
            }
            _ => {}
          }
        }
        return false;
      }
      "import_from_statement" => {
        let module = n.field("module_name");
        for c in n.children().filter(|c| c.is_named()) {
          if module.as_ref().is_some_and(|m| m.range() == c.range()) {
            continue;
          }
          match c.kind().as_ref() {
            "dotted_name" => add(&c.text()),
            "aliased_import" => {
              if let Some(alias) = c.field("alias") {
                add(&alias.text());
              }
            }
            "wildcard_import" => add("*"),
            _ => {}
          }
        }
        return false;
      }
      "assignment" | "augmented_assignment" | "for_statement" => {
        if let Some(left) = n.field("left") {
          _py_target_names(&left, &mut add);
        }
      }
      "named_expression" => {
        if let Some(name) = n.field("name") {
          _py_target_names(&name, &mut add);
        }
      }
      "as_pattern" => {
        if let Some(alias) = n.field("alias") {
          _py_target_names(&alias, &mut add);
        }
      }
      _ => {}
    }
    true
  });
  out
}

/// The class around a method, past a decorator.
fn _enclosing_class<'a, D: Doc>(func: &Node<'a, D>) -> Option<Node<'a, D>> {
  let mut n = func.parent();
  while let Some(cur) = n {
    match cur.kind().as_ref() {
      "block" | "decorated_definition" => n = cur.parent(),
      "class_definition" => return Some(cur),
      _ => return None,
    }
  }
  None
}

/// The attributes of `class` with their types: an annotation in its body
/// (`f: Foo`), and an assignment to `self.f` in any of its methods. An
/// attribute assigned twice with another type, or with none, has none.
fn _class_attribute_types<'a, D: Doc>(class: &Node<'a, D>) -> Vec<(String, Option<String>)> {
  let mut types = super::base::ReceiverTypes::default();
  let mut names = Vec::new();
  let Some(body) = class.field("body") else {
    return Vec::new();
  };
  crate::adapters::base::walk_preorder(&body, |n| match n.kind().as_ref() {
    "class_definition" | "lambda" => false,
    "assignment" => {
      let Some(left) = n.field("left") else {
        return true;
      };
      let ty = match n.field("type") {
        Some(t) => _py_type_name(&t),
        None => n.field("right").and_then(|r| _py_class_call(&r)),
      };
      let attr = match left.kind().as_ref() {
        // `f: Foo` in the class body itself.
        "identifier" if n.field("type").is_some() && _directly_in(n, &body) => {
          Some(left.text().to_string())
        }
        "attribute" if left.field("object").is_some_and(|o| o.text() == "self") => {
          left.field("attribute").map(|a| a.text().to_string())
        }
        _ => None,
      };
      if let Some(attr) = attr {
        types.bind(&attr, ty);
        names.push(attr);
      }
      true
    }
    _ => true,
  });
  names.sort();
  names.dedup();
  names
    .into_iter()
    .map(|n| {
      let t = types.get(&n).map(str::to_string);
      (n, t)
    })
    .collect()
}

/// Whether the statement `n` sits directly in the class body `body`.
fn _directly_in<'a, D: Doc>(n: &Node<'a, D>, body: &Node<'a, D>) -> bool {
  n.parent()
    .and_then(|p| p.parent())
    .is_some_and(|b| b.range() == body.range())
}

/// The class a call constructs, by Python's naming convention: `Foo` for
/// `Foo(…)` and `mod.Foo` for `mod.Foo(…)`, a capitalised name that is not
/// all capitals. The module stays, so its import decides the type.
fn _py_class_call<'a, D: Doc>(value: &Node<'a, D>) -> Option<String> {
  if value.kind() != "call" {
    return None;
  }
  let func = value.field("function")?;
  let name = match func.kind().as_ref() {
    "identifier" => func.text().to_string(),
    "attribute" => func.field("attribute")?.text().to_string(),
    _ => return None,
  };
  let capital = name.chars().next().is_some_and(|c| c.is_ascii_uppercase());
  let all_caps = !name.chars().any(|c| c.is_ascii_lowercase());
  (capital && !all_caps).then(|| func.text().to_string())
}

/// Wrappers whose value may be another type than the one they name.
const PY_WRAPPERS: &[&str] = &[
  "Annotated",
  "ClassVar",
  "Final",
  "Optional",
  "Type",
  "Union",
  "type",
];

/// An annotation as a type name: `Foo` for `Foo` and `Foo[int]`, `mod.Foo`
/// for `mod.Foo` (the module's import decides the type);
/// `list` for `list[str]`. `None` for a string annotation, a union
/// (`Foo | None`), `Optional[Foo]` and the other wrappers.
fn _py_type_name<'a, D: Doc>(ty: &Node<'a, D>) -> Option<String> {
  match ty.kind().as_ref() {
    "type" => _py_type_name(&ty.children().find(|c| c.is_named())?),
    "identifier" => {
      let name = ty.text().to_string();
      (!PY_WRAPPERS.contains(&name.as_str())).then_some(name)
    }
    "attribute" => {
      let name = ty.field("attribute")?.text().to_string();
      (!PY_WRAPPERS.contains(&name.as_str())).then(|| ty.text().to_string())
    }
    "generic_type" | "subscript" => {
      let base = ty
        .field("value")
        .or_else(|| ty.children().find(|c| c.is_named()))?;
      _py_type_name(&base)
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
      "function_definition" | "class_definition" | "lambda" | "decorated_definition"
    ) {
      return false;
    }

    if kind == "call" {
      if let Some(cs) = _call_site_from_call(node, src) {
        out.push(cs);
      }
    }
    true
  });
}

fn _call_site_from_call<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<CallSite> {
  let func = node.field("function")?;
  let (name, receiver) = _extract_callee_name(&func, src)?;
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
  })
}

fn _extract_callee_name<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
) -> Option<(String, Option<String>)> {
  let kind = node.kind();
  let kind: &str = kind.as_ref();
  match kind {
    "identifier" => Some((
      String::from_utf8_lossy(&src[node.range()]).to_string(),
      None,
    )),
    "attribute" => {
      // obj.method or pkg.mod.fn — last attribute is the name, prefix is receiver.
      let object = node.field("object");
      let attr = node.field("attribute")?;
      let name = String::from_utf8_lossy(&src[attr.range()]).to_string();
      let recv = object.map(|o| String::from_utf8_lossy(&src[o.range()]).to_string());
      Some((name, recv))
    }
    _ => Some((
      String::from_utf8_lossy(&src[node.range()]).to_string(),
      None,
    )),
  }
}

// ---------------------------------------------------------------------------
// Import extraction
//
// Handles:
//   import foo
//   import foo as bar
//   import foo.bar
//   from foo import bar
//   from foo import bar as baz
//   from foo import a, b
//   from . import x
// ---------------------------------------------------------------------------

fn _walk_imports<'a, D: Doc>(node: &Node<'a, D>, src: &[u8], out: &mut Vec<ImportBinding>) {
  for child in node.children() {
    let kind = child.kind();
    let kind: &str = kind.as_ref();
    let line = child.start_pos().line() as u32 + 1;
    match kind {
      "import_statement" => _handle_import_statement(&child, src, line, out),
      "import_from_statement" => _handle_import_from(&child, src, line, out),
      _ => {}
    }
  }
}

fn _handle_import_statement<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  line: u32,
  out: &mut Vec<ImportBinding>,
) {
  for child in node.children() {
    let k = child.kind();
    let k: &str = k.as_ref();
    match k {
      "dotted_name" => {
        let module = String::from_utf8_lossy(&src[child.range()]).to_string();
        // `import pkg.utils` binds `pkg`, not `utils`: only `import utils`
        // binds the module under the name the binding records.
        let whole_module = !module.contains('.');
        let local = module.split('.').next_back().unwrap_or(&module).to_string();
        out.push(ImportBinding {
          local,
          module,
          imported: None,
          line,
          whole_module,
        });
      }
      "aliased_import" => {
        let name = child.field("name");
        let alias = child.field("alias");
        if let (Some(n), Some(a)) = (name, alias) {
          let module = String::from_utf8_lossy(&src[n.range()]).to_string();
          let local = String::from_utf8_lossy(&src[a.range()]).to_string();
          out.push(ImportBinding {
            local,
            module,
            imported: None,
            line,
            whole_module: true,
          });
        }
      }
      _ => {}
    }
  }
}

/// The module a `from <prefix> import <name>` binding names. A prefix of dots
/// alone (`from . import util`, `from .. import x`) takes the name with no
/// dot between: `from . import util` is `.util`, a sibling, where joining
/// with a dot made `..util`, the parent package's.
fn joined_module(prefix: &str, name: &str) -> String {
  if prefix.is_empty() {
    name.to_string()
  } else if prefix.ends_with('.') {
    format!("{prefix}{name}")
  } else {
    format!("{prefix}.{name}")
  }
}

fn _handle_import_from<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  line: u32,
  out: &mut Vec<ImportBinding>,
) {
  let module_node = node.field("module_name");
  let module_prefix = module_node
    .as_ref()
    .map(|m| String::from_utf8_lossy(&src[m.range()]).to_string())
    .unwrap_or_default();
  let module_range = module_node.as_ref().map(|m| m.range());

  // The `name` field is repeated (multiple names imported); iterate
  // children for `dotted_name` / `aliased_import` after the module.
  let mut past_module = module_range.is_none();
  for child in node.children() {
    let k = child.kind();
    let k: &str = k.as_ref();
    if !past_module {
      if Some(child.range()) == module_range {
        past_module = true;
      }
      continue;
    }
    match k {
      "dotted_name" => {
        let bare = String::from_utf8_lossy(&src[child.range()]).to_string();
        let module = joined_module(&module_prefix, &bare);
        out.push(ImportBinding {
          imported: Some(bare.clone()),
          local: bare,
          module,
          line,
          whole_module: false,
        });
      }
      "aliased_import" => {
        let name = child.field("name");
        let alias = child.field("alias");
        if let (Some(n), Some(a)) = (name, alias) {
          let bare = String::from_utf8_lossy(&src[n.range()]).to_string();
          let module = joined_module(&module_prefix, &bare);
          let local = String::from_utf8_lossy(&src[a.range()]).to_string();
          out.push(ImportBinding {
            local,
            module,
            imported: Some(bare),
            line,
            whole_module: false,
          });
        }
      }
      "wildcard_import" => { /* `from X import *` — no specific local */ }
      _ => {}
    }
  }
}

#[cfg(test)]
mod tests {
  use super::_is_property_decorator;

  #[test]
  fn property_accessor_decorators_are_recognized_by_their_name() {
    for (decorator, expected) in [
      ("@property", true),
      ("@size.setter", true),
      ("@size.deleter", true),
      ("@size.getter", true),
      ("@Base.size.getter", true),
      ("@size.setter  # validates", true),
      ("@size.setter#validates", true),
      ("@.setter", false),
      ("@size.setterish", false),
      ("@app.route(\"/a#b.setter\")", false),
      ("@staticmethod", false),
    ] {
      assert_eq!(_is_property_decorator(decorator), expected, "{decorator}");
    }
  }
}
