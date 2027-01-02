use super::base::{
  code_text, collapse_ws, field_text, without_comments, Bound, FileNames, LanguageAdapter,
};
use crate::core::{
  CallKind, CallSite, Declaration, DeclarationKind, ImportBinding, LocalClass, ParseResult,
  ReceiverScope,
};
use crate::deps::extract::UseScope;
use ast_grep_core::{Doc, Node};
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub struct PythonAdapter;

impl LanguageAdapter for PythonAdapter {
  fn language_name(&self) -> &'static str {
    "python"
  }

  fn parse<'a, D: Doc>(&self, path: &Path, source: &[u8], root: Node<'a, D>) -> ParseResult {
    CLASS_ATTRS.with(|c| c.borrow_mut().clear());
    let names = _py_names(&root, &HashMap::new(), Bound::Open);
    FILE_NAMES.with(|c| c.replace(FileNames::new(names)));
    let (decls, _) = _walk_scope(&root, source, false);
    let calls = super::base::loose_calls(&root, &decls, |part, calls| {
      calls.extend(_calls_of(part, part, source, true));
    });
    CLASS_ATTRS.with(|c| c.borrow_mut().clear());
    FILE_NAMES.with(|c| c.take());
    let mut imports = Vec::new();
    _walk_imports(&root, source, &mut imports);
    let local_classes = _local_classes(&root, source);
    ParseResult {
      path: path.to_path_buf(),
      language: self.language_name(),
      source: source.to_vec(),
      line_count: source.iter().filter(|&&b| b == b'\n').count() + 1,
      declarations: decls,
      error_count: 0,
      imports,
      object_properties: Vec::new(),
      local_classes,
      inner_imports: Vec::new(),
      self_types: Vec::new(),
      calls,
    }
  }
}

/// The classes with a base declared inside a function; see
/// `ParseResult::local_classes`. A base whose first name a function around
/// the class binds is followed where the function says what it is: a
/// class declared there stands for its own bases, and `from m import Base
/// as Parent` for `Base`. Any other such base (a parameter, a local, a
/// module import) is written `""`, and so is a base no class or
/// from-import of the functions binds when one of them has a star import
/// (`from reexp import *`), which may bind it.
fn _local_classes<'a, D: Doc>(root: &Node<'a, D>, src: &[u8]) -> Vec<LocalClass> {
  struct Found {
    name: String,
    /// The byte range of the outermost function around the class.
    scope: (usize, usize),
    bases: Vec<Base>,
    methods: Vec<String>,
  }
  enum Base {
    Written(String),
    Class(String),
    Unknown,
  }
  let mut bound: HashMap<(usize, usize), FunctionNames> = HashMap::new();
  let mut found: Vec<Found> = Vec::new();
  crate::adapters::base::walk_preorder(root, |c| {
    if c.kind() != "class_definition" {
      return true;
    }
    let mut functions = Vec::new();
    let mut up = c.parent();
    while let Some(p) = up {
      if p.kind() == "function_definition" {
        functions.push(p.clone());
      }
      up = p.parent();
    }
    let Some(outer) = functions.last() else {
      return true;
    };
    let scope = (outer.range().start, outer.range().end);
    let written: Vec<String> = c
      .field("superclasses")
      .map(|list| {
        list
          .children()
          .filter(|a| a.is_named() && !matches!(a.kind().as_ref(), "comment" | "keyword_argument"))
          .map(|a| a.text().to_string())
          .filter(|b| b != "object")
          .collect()
      })
      .unwrap_or_default();
    let bases = written
      .into_iter()
      .map(|b| {
        let head = b
          .split(['.', '[', '('])
          .next()
          .unwrap_or(&b)
          .trim()
          .to_string();
        let mut base = Base::Written(b.clone());
        // Whether a function nearer the class binds the name by a class or
        // a from-import.
        let mut settled = false;
        for f in &functions {
          let r = f.range();
          let names = bound
            .entry((r.start, r.end))
            .or_insert_with(|| _function_names(f, src));
          if names.other.contains(&head) {
            return Base::Unknown;
          }
          if names.classes.contains(&head) && head == b {
            base = Base::Class(head.clone());
            settled = true;
          } else if let Some(imported) = names.from_imports.get(&head) {
            if head == b {
              base = Base::Written(imported.clone());
              settled = true;
            } else {
              return Base::Unknown;
            }
          } else if names.classes.contains(&head) {
            return Base::Unknown;
          } else if names.star && !settled {
            // A star import of the function may bind the name.
            return Base::Unknown;
          }
        }
        base
      })
      .collect();
    let methods = c
      .field("body")
      .map(|body| {
        body
          .children()
          .filter_map(|m| {
            let m = if m.kind() == "decorated_definition" {
              m.field("definition").unwrap_or(m)
            } else {
              m
            };
            (m.kind() == "function_definition")
              .then(|| m.field("name").map(|n| n.text().to_string()))
              .flatten()
          })
          .collect()
      })
      .unwrap_or_default();
    let name = c
      .field("name")
      .map(|n| n.text().to_string())
      .unwrap_or_default();
    found.push(Found {
      name,
      scope,
      bases,
      methods,
    });
    true
  });
  // A base that is a class declared in the same function stands for that
  // class's bases, followed to the end.
  let resolve = |i: usize| -> Vec<String> {
    let mut out = Vec::new();
    let mut todo = vec![i];
    let mut seen = HashSet::new();
    while let Some(j) = todo.pop() {
      if !seen.insert(j) {
        continue;
      }
      for base in &found[j].bases {
        match base {
          Base::Written(w) => out.push(w.clone()),
          Base::Unknown => out.push(String::new()),
          Base::Class(name) => {
            let local: Vec<usize> = (0..found.len())
              .filter(|&k| found[k].name == *name && found[k].scope == found[j].scope)
              .collect();
            if local.is_empty() {
              out.push(String::new());
            }
            todo.extend(local);
          }
        }
      }
    }
    out.sort();
    out.dedup();
    out
  };
  (0..found.len())
    .filter(|&i| !found[i].bases.is_empty())
    .map(|i| LocalClass {
      bases: resolve(i),
      methods: found[i].methods.clone(),
      base_imports: Vec::new(),
    })
    .collect()
}

/// The names a Python function binds, by what binds them; see
/// [`_function_names`].
#[derive(Default)]
struct FunctionNames {
  /// The classes declared in it.
  classes: HashSet<String>,
  /// `Parent` → `Base` for `from m import Base as Parent` in it.
  from_imports: HashMap<String, String>,
  /// Every other name it binds: parameters, locals, module imports.
  other: HashSet<String>,
  /// Whether it has a star import (`from m import *`), which may bind any
  /// name.
  star: bool,
}

/// The names the function `f` binds, its nested functions included.
fn _function_names<'a, D: Doc>(f: &Node<'a, D>, src: &[u8]) -> FunctionNames {
  let mut out = FunctionNames::default();
  let Some(body) = f.field("body") else {
    return out;
  };
  out.other.extend(
    _receiver_types_with(f, &body, false)
      .all_names()
      .map(str::to_string),
  );
  crate::adapters::base::walk_preorder(&body, |n| {
    match n.kind().as_ref() {
      "class_definition" => {
        out
          .classes
          .extend(n.field("name").map(|x| x.text().to_string()));
      }
      "import_from_statement" => {
        out.star |= n.children().any(|c| c.kind() == "wildcard_import");
        let mut bindings = Vec::new();
        _handle_import_from(n, src, 0, &mut bindings);
        for b in bindings {
          if let Some(imported) = b.imported {
            out.from_imports.insert(b.local, imported);
          }
        }
      }
      _ => {}
    }
    true
  });
  // A name bound only as a class or a from-import is that, not "other".
  for name in out.classes.iter().chain(out.from_imports.keys()) {
    out.other.remove(name);
  }
  out
}

/// The declarations of `scope`, a module or the body of a class. Functions and
/// classes count in the blocks of its `if`, `try` and the like too, with one
/// declaration for each branch that has the name. With them, what the other
/// statements of a class call, which run with it.
fn _walk_scope<'a, D: Doc>(
  scope: &Node<'a, D>,
  src: &[u8],
  inside_class: bool,
) -> (Vec<Declaration>, Vec<CallSite>) {
  let mut out: Vec<Declaration> = Vec::new();
  let mut loose = Vec::new();
  // Whether each name that the class has bound so far is a method.
  let mut names = HashMap::new();
  let add = |n: &Node<'a, D>, names: &HashMap<String, bool>| {
    let mut decl = _node_to_decl(n, src, inside_class)?;
    let mut calls = _calls_outside(n, src, names);
    calls.append(&mut decl.calls);
    decl.calls = calls;
    Some(decl)
  };
  for child in scope.children().filter(|c| c.is_named()) {
    if child.kind() == "delete_statement" {
      for target in child.children().filter(|t| t.is_named()) {
        _py_target_names(&target, &mut |name| {
          names.remove(name);
        });
      }
    }
    let first = out.len();
    if _is_compound(&child.kind()) {
      _visit_definitions(&child, |n| out.extend(add(n, &names)));
    } else if let Some(mut decl) = add(&child, &names) {
      if inside_class && decl.kind == DeclarationKind::Field {
        _call_the_class(&child, src, &names, &mut decl.calls);
      }
      out.push(decl);
    }
    for decl in out[first..].iter().filter(|_| inside_class) {
      let is_field = decl.kind == DeclarationKind::Field;
      // `make: Maker` alone binds nothing.
      if !is_field || child.children().any(|a| a.field("right").is_some()) {
        names.insert(decl.name.clone(), decl.kind == DeclarationKind::Method);
      }
    }
    if inside_class {
      for part in super::base::loose(&child, &out[first..]) {
        let mut calls = _calls_of(&part, &part, src, false);
        _call_the_class(&part, src, &names, &mut calls);
        loose.append(&mut calls);
      }
    }
  }
  (out, loose)
}

/// Visits each function and class that the statements of `block` define in the
/// scope it stands in.
fn _visit_definitions<'a, D: Doc>(block: &Node<'a, D>, mut visit: impl FnMut(&Node<'a, D>)) {
  crate::adapters::base::walk_preorder(block, |n| {
    let kind = n.kind();
    if matches!(
      kind.as_ref(),
      "function_definition" | "class_definition" | "decorated_definition"
    ) {
      visit(n);
    }
    _is_compound(&kind)
  });
}

/// Whether a node of `kind` holds statements of the scope it stands in.
fn _is_compound(kind: &str) -> bool {
  matches!(
    kind,
    "block"
      | "if_statement"
      | "elif_clause"
      | "else_clause"
      | "try_statement"
      | "except_clause"
      | "except_group_clause"
      | "finally_clause"
      | "with_statement"
      | "for_statement"
      | "while_statement"
      | "match_statement"
      | "case_clause"
  )
}

/// The calls that the definition `n` makes where it stands (#333): in its decorators, its
/// parameters and the bases of a class. `names` are what the class around has bound above it.
fn _calls_outside<'a, D: Doc>(
  n: &Node<'a, D>,
  src: &[u8],
  names: &HashMap<String, bool>,
) -> Vec<CallSite> {
  let definition = n.field("definition").unwrap_or_else(|| n.clone());
  let mut out = Vec::new();
  if !definition.kind().ends_with("_definition") {
    return out;
  }
  let decorators = n.children().filter(|c| c.kind() == "decorator");
  let parts = ["parameters", "return_type", "superclasses"];
  let parts = parts.into_iter().filter_map(|p| definition.field(p));
  for part in decorators.chain(parts) {
    let mut calls = _calls_of(&part, &part, src, true);
    _call_the_class(&part, src, names, &mut calls);
    out.append(&mut calls);
  }
  out
}

/// `at = _make()` in the body of a class calls the `_make` above it, one of its `names`: a
/// method, which others reach through the class, or a value or a class, which hides the
/// file's `_make`.
/// A lambda or a comprehension in the field sees none of them ([`_py_outside`]).
fn _call_the_class<'a, D: Doc>(
  field: &Node<'a, D>,
  src: &[u8],
  names: &HashMap<String, bool>,
  calls: &mut [CallSite],
) {
  let is_one = |c: &CallSite| c.receiver.is_none() && names.contains_key(&c.name);
  if !calls.iter().any(is_one) {
    return;
  }
  // How many of a line's calls see them.
  let mut here: HashMap<(String, u32), usize> = HashMap::new();
  let mut parts = vec![field.clone()];
  while let Some(part) = parts.pop() {
    let (found, scopes) = _walk_calls_in_body(&part, src);
    parts.extend(scopes.iter().filter_map(_py_outside));
    for c in found.into_iter().filter(is_one) {
      *here.entry((c.name, c.line)).or_default() += 1;
    }
  }
  for c in calls.iter_mut().filter(|c| is_one(c) && !c.receiver_local) {
    let left = here.get_mut(&(c.name.clone(), c.line));
    let Some(left) = left.filter(|left| **left > 0) else {
      continue;
    };
    *left -= 1;
    if names[&c.name] {
      c.receiver = Some("cls".to_string());
      c.receiver_scope = ReceiverScope::None;
    } else {
      c.receiver_scope = ReceiverScope::Own;
    }
  }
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
  let (children, calls) = body
    .as_ref()
    .map(|b| _walk_scope(b, src, true))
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
    calls,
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
    calls = _calls_of(node, b, src, false);
    // `cls(..)` builds the class around the method, as `new` does elsewhere.
    if _py_takes_its_class(node) {
      let own = |c: &&mut CallSite| c.receiver.is_none() && c.name == "cls" && !c.receiver_local;
      calls
        .iter_mut()
        .filter(own)
        .for_each(|c| c.kind = CallKind::Construct);
    }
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

fn _assignment_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  let left = node.field("left")?;
  if left.kind() != "identifier" {
    return None;
  }
  let name = left.text().into_owned();

  let type_str = node
    .field("type")
    .map(|t| code_text(&t).trim_start_matches(':').trim().to_string());

  let sig = if let Some(t) = type_str {
    format!("{}: {}", name, t)
  } else {
    name.clone()
  };

  // The value runs with the module or the class body around it (#287).
  let value = node.field("right");
  let calls = value.map_or_else(Vec::new, |v| _calls_of(node, &v, src, false));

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
    calls,
  })
}

fn _function_signature<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> String {
  let body = node.field("body");
  let end_byte = body.map(|b| b.range().start).unwrap_or(node.range().end);
  let start_byte = node.range().start;

  let text = without_comments(node, start_byte..end_byte, src);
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
      let t = code_text(&c);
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
  _receiver_types_with(func, body, true)
}

/// [`_receiver_types`], with the class's attributes (`self.f`) when
/// `attributes`; [`_class_attribute_types`] reads a method's own bindings
/// without them.
fn _receiver_types_with<'a, D: Doc>(
  func: &Node<'a, D>,
  body: &Node<'a, D>,
  attributes: bool,
) -> super::base::ReceiverTypes {
  let mut out = super::base::ReceiverTypes::default();
  // A type parameter (`def f[T]`, `class C[T]`) names no type.
  let mut local_classes = _py_type_params(func);
  let class = _enclosing_class(func);
  if let Some(c) = &class {
    local_classes.extend(_py_type_params(c));
  }
  // A static method's first parameter is no instance of the class.
  let is_static = _py_is_static(func);
  let takes_its_class = _py_takes_its_class(func);
  // The first names of the classes the body calls (`Make` of `Make()`).
  let mut called = Vec::new();
  // A parameter `self`'s type, bound after the body, which shows whether
  // the body binds `self` again.
  let mut self_param = None;
  if let Some(params) = func.field("parameters") {
    for (i, p) in _py_parameters(&params).enumerate() {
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
        (Some(c), 0, "self") if !is_static => c.field("name").map(|n| n.text().to_string()),
        _ => ty,
      };
      if name == "self" {
        self_param = Some(ty);
        continue;
      }
      // A class method's `cls` is the class around it, so only a `cls` the
      // body binds again is a local.
      if i == 0 && takes_its_class {
        continue;
      }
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
          // A decorated class is a class of the body too, and a function
          // the body defines binds its name again.
          if matches!(
            def.kind().as_ref(),
            "class_definition" | "function_definition"
          ) {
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
      "assignment" => {
        let ty = match n.field("type") {
          Some(t) => _py_type_name(&t),
          None => {
            let ty = n.field("right").and_then(|r| _py_class_call(&r));
            called.extend(
              ty.as_ref()
                .and_then(|t| t.split('.').next())
                .map(str::to_string),
            );
            ty
          }
        };
        if let Some(left) = n.field("left") {
          _py_bind_target(&mut out, &left, ty);
        }
      }
      "augmented_assignment" | "for_statement" => {
        if let Some(left) = n.field("left") {
          _py_bind_target(&mut out, &left, None);
        }
      }
      "as_pattern" | "named_expression" => {
        if let Some(alias) = n.field("alias").or_else(|| n.field("name")) {
          _py_bind_target(&mut out, &alias, None);
        } else if let Some(alias) = n
          .children()
          .filter(|c| c.is_named())
          .last()
          .filter(|c| c.kind() == "identifier")
        {
          // `case Bar() as w`: the name after `as`.
          out.bind(&alias.text(), None);
        }
      }
      // A `case` pattern binds each capture: a plain name (`case [a, b]`,
      // a keyword's value in `case Foo(y=a)`), and the name behind `*` or
      // `**` (`case [x, *rest]`, `case {"k": v, **extra}`). A class's name
      // (`Foo` in `Foo(…)`) and a dotted value (`Color.RED`) bind none.
      "dotted_name"
        if n
          .parent()
          .is_some_and(|p| matches!(p.kind().as_ref(), "case_pattern" | "keyword_pattern")) =>
      {
        let mut parts = n.children().filter(|c| c.is_named());
        if let (Some(name), None) = (parts.next(), parts.next()) {
          if name.text() != "_" {
            out.bind(&name.text(), None);
          }
        }
        return false;
      }
      "splat_pattern" => {
        if let Some(name) = n.children().find(|c| c.kind() == "identifier") {
          out.bind(&name.text(), None);
        }
        return false;
      }
      _ => {}
    }
    true
  });
  // After `self = …`, of any value, `self` may be another object, so its
  // attributes have no type.
  let self_rebound = out.names().any(|n| n == "self");
  if let Some(ty) = self_param {
    out.bind("self", ty);
  }
  // A class name the function calls and binds again (`Make = factory`, a
  // parameter `Make`) may hold anything, so the call constructs no known
  // type.
  local_classes.extend(
    out
      .names()
      .filter(|n| called.iter().any(|c| c == n))
      .map(str::to_string),
  );
  if let Some(class) = class.filter(|_| attributes && !is_static && !self_rebound) {
    for (attr, ty) in _class_attributes_once(&class) {
      out.bind(&format!("self.{attr}"), ty);
    }
  }
  out.forget_heads(&local_classes);
  out
}

/// The calls in the `body` of the function `func`, or in a statement of no function, which is
/// both where it `is_top`. A lambda or a comprehension has names of its own, which hide the
/// others there. It is no declaration, so its calls are among them (#179), and so are those of
/// a function in the body (#330).
fn _calls_of<'a, D: Doc>(
  func: &Node<'a, D>,
  body: &Node<'a, D>,
  src: &[u8],
  is_top: bool,
) -> Vec<CallSite> {
  let mut out = Vec::new();
  // The function, and behind it the ones in its body, each with the one around it.
  let mut functions = vec![(func.clone(), body.clone(), 0)];
  let mut found = Vec::new();
  while let Some((func, body, _)) = functions.get(found.len()).cloned() {
    let (calls, inner) = _calls_in_scopes(&func, &body, src, &mut out);
    let around = found.len();
    let inner = inner.into_iter().filter(|_| !is_top);
    functions.extend(inner.filter_map(|f| f.field("body").map(|body| (f, body, around))));
    found.push(calls);
  }
  // What an inner one does not bind itself, the one around it may.
  while let (Some((func, body, around)), Some(mut calls)) = (functions.pop(), found.pop()) {
    let is_inner = !functions.is_empty();
    let mut types = _receiver_types(&func, &body);
    if is_inner {
      let base = _on_own_self(&func, &mut calls);
      types.bind("(self)", base.clone());
      types.bind("(super)", base);
    }
    types.fill(&mut calls);
    _mark_own_names(&body, &mut calls, is_top, is_inner);
    let names: HashSet<&str> = types.names().collect();
    let is_bound = |c: &CallSite| {
      let is_own = c.receiver_local || c.receiver_scope == ReceiverScope::Own;
      is_own || names.contains(c.first_name())
    };
    let (bound, free): (Vec<_>, Vec<_>) = calls.into_iter().partition(|c| !is_inner || is_bound(c));
    out.extend(bound);
    if let Some(calls) = found.get_mut(around) {
      calls.extend(free);
    }
  }
  out
}

/// The calls in the `body` of `func`, and the functions in it. The calls of what a lambda or a
/// comprehension binds itself go to `own`.
fn _calls_in_scopes<'a, D: Doc>(
  func: &Node<'a, D>,
  body: &Node<'a, D>,
  src: &[u8],
  own: &mut Vec<CallSite>,
) -> (Vec<CallSite>, Vec<Node<'a, D>>) {
  let statement = match func.kind().as_ref() {
    "assignment" => func.parent(),
    "decorator" => Some(func.clone()),
    _ => None,
  };
  let class_body = statement.and_then(|s| _enclosing_class(&s));
  let (mut calls, mut functions) = (Vec::new(), Vec::new());
  let mut parts = vec![(body.clone(), HashSet::new())];
  while let Some((part, given)) = parts.pop() {
    let (found, scopes) = _walk_calls_in_body(&part, src);
    for scope in scopes {
      if scope.kind() == "function_definition" {
        // Its defaults are read outside of it.
        parts.extend(scope.field("parameters").map(|ps| (ps, given.clone())));
        functions.push(scope);
      } else {
        parts.extend(_py_scope_parts(&scope, &given));
      }
    }
    for mut cs in found {
      if !given.contains(cs.first_name()) {
        calls.push(cs);
        continue;
      }
      cs.receiver_local = true;
      match cs.receiver.as_deref() {
        None => cs.receiver_scope = ReceiverScope::Own,
        // In a method, `lambda self: self.run()` is given another object than the method's.
        // In `at = property(lambda self: self.run())` it is the class's.
        Some(name @ ("self" | "cls")) => match &class_body {
          Some(class) if name == "self" => {
            cs.receiver_type = class.field("name").map(|n| n.text().to_string());
          }
          Some(_) => {}
          None => {
            cs.receiver = Some(format!("({name})"));
            cs.receiver_scope = ReceiverScope::Own;
          }
        },
        Some(_) => {}
      }
      own.push(cs);
    }
  }
  (calls, functions)
}

/// Names the `self` that the function `func` in a body takes `(self)`, as it is another object
/// than the one around, and the `super()` of a local class `(super)`, and leaves out the `calls` of a method that its local class has
/// itself. Returns the class's one base, whose methods it has too.
fn _on_own_self<'a, D: Doc>(func: &Node<'a, D>, calls: &mut Vec<CallSite>) -> Option<String> {
  let parameters = func.field("parameters")?;
  let first = parameters.children().find(|c| c.is_named())?;
  // `self: Cart` and `self=None` too.
  let is_name = |n: &Node<'a, D>| n.kind() == "identifier";
  let name = first.children().find(is_name).filter(|_| !is_name(&first));
  let first = name.unwrap_or(first).text().to_string();
  if !matches!(first.as_str(), "self" | "cls") {
    return None;
  }
  let class = _enclosing_class(func);
  let mut defined = HashSet::new();
  if let Some(body) = class.as_ref().and_then(|c| c.field("body")) {
    _visit_definitions(&body, |n| {
      let definition = n.field("definition").unwrap_or_else(|| n.clone());
      defined.extend(definition.field("name").map(|n| n.text().to_string()));
    });
  }
  calls.retain_mut(|c| {
    // `cls()` builds one of the local class.
    if c.receiver.is_none() && c.name == "cls" && first == "cls" {
      c.receiver_local = true;
      c.receiver_scope = ReceiverScope::Own;
    }
    let receiver = c.receiver.as_deref().unwrap_or_default();
    let is_own = receiver == first;
    if is_own {
      c.receiver = Some(format!("({first})"));
    } else if receiver.starts_with("super(") && class.is_some() {
      c.receiver = Some("(super)".to_string());
    }
    !(is_own && defined.contains(&c.name))
  });
  let mut bases = _class_bases(&class?, &[]);
  bases.pop().filter(|_| bases.is_empty())
}

/// What the lambda or the comprehension `scope` has that is read outside of it, its defaults
/// or its first iterable: `lambda total=total(): total`, `[total for total in total()]`.
fn _py_outside<'a, D: Doc>(scope: &Node<'a, D>) -> Option<Node<'a, D>> {
  scope.children().find_map(|c| match c.kind().as_ref() {
    "lambda_parameters" => Some(c),
    "for_in_clause" => c.field("right"),
    _ => None,
  })
}

/// The parts of the lambda or the comprehension `scope`, each with the names that the scopes
/// around it bind, `given` the ones around `scope`.
fn _py_scope_parts<'a, D: Doc>(
  scope: &Node<'a, D>,
  given: &HashSet<String>,
) -> Vec<(Node<'a, D>, HashSet<String>)> {
  let mut within = given.clone();
  if let Some(parameters) = scope.field("parameters") {
    let name = |p: Node<'a, D>| match p.kind().as_ref() {
      "identifier" => Some(p),
      "default_parameter" => p.field("name"),
      _ => p.children().find(|c| c.kind() == "identifier"),
    };
    let names = _py_parameters(&parameters).filter_map(name);
    within.extend(names.map(|name| name.text().to_string()));
  }
  // `lambda: (total := count())` binds it in the lambda.
  let body = scope.field("body").filter(|_| scope.kind() == "lambda");
  if let Some(body) = body {
    crate::adapters::base::walk_preorder(&body, |n| {
      let name = n.field("name").filter(|_| n.kind() == "named_expression");
      within.extend(name.map(|name| name.text().to_string()));
      n.kind() != "lambda"
    });
  }
  let clauses = scope.children().filter(|c| c.kind() == "for_in_clause");
  for target in clauses.filter_map(|c| c.field("left")) {
    _py_target_names(&target, &mut |name| {
      within.insert(name.to_string());
    });
  }
  let outside = _py_outside(scope).map(|o| o.range());
  let parts = scope.children().filter(|c| c.is_named());
  let parts = parts.filter_map(|c| match c.kind() == "for_in_clause" {
    true => c.field("right"),
    false => Some(c),
  });
  let with_names = parts.map(|part| match outside.as_ref() == Some(&part.range()) {
    true => (part, given.clone()),
    false => (part, within.clone()),
  });
  with_names.collect()
}

/// Notes the calls of a value that the function around them binds, in its `body`, or the
/// file ([`ReceiverScope::Own`]), and leaves out those of a function or a class that the
/// function declares, which the graph does not hold. What `body` binds is the file's if it
/// `is_top`, a statement of no function. Of one that `is_inner`, the names that it does not
/// bind are left to the function around it.
fn _mark_own_names<'a, D: Doc>(
  body: &Node<'a, D>,
  calls: &mut Vec<CallSite>,
  is_top: bool,
  is_inner: bool,
) {
  let file = FILE_NAMES.with(|c| c.borrow().clone());
  let has_own = calls
    .iter()
    .any(|c| c.receiver.is_none() && c.receiver_local);
  let own = match has_own {
    true => _py_names(body, &file, Bound::Inner),
    false => HashMap::new(),
  };
  calls.retain_mut(|c| {
    let of_file = file.get(&c.name).copied();
    let bound = match (own.get(&c.name), &c.receiver) {
      (_, Some(_)) => None,
      (Some(_), None) if is_top => of_file,
      (Some(bound), None) => Some(*bound),
      // A parameter, which no statement binds.
      (None, None) if c.receiver_local => Some(Bound::Value),
      (None, None) if is_inner => None,
      (None, None) => of_file,
    };
    if bound == Some(Bound::Value) {
      c.receiver_scope = ReceiverScope::Own;
    }
    bound != Some(Bound::Inner)
  });
}

/// What the statements of `scope`, in a file that binds `file`, give each name, where a
/// function or a class is `declared`. Whatever an import binds as well is the project's or
/// another one's, and a star import may bind any.
fn _py_names<'a, D: Doc>(
  scope: &Node<'a, D>,
  file: &HashMap<String, Bound>,
  declared: Bound,
) -> HashMap<String, Bound> {
  let (mut out, mut values, mut has_star) = (HashMap::new(), Vec::new(), false);
  _bound_names(scope, &mut |name, by| {
    let wrappers = ["decorated_definition", "expression_statement", "assignment"];
    let holder = by.ancestors().find(|a| !wrappers.contains(&&*a.kind()));
    let is_at_top = holder.is_some_and(|h| h.kind() == "module");
    let bound = match by.kind().as_ref() {
      "function_definition" | "class_definition" => declared,
      kind if kind.starts_with("import") => {
        // It may bind any name that has its value above it, or in a block.
        if name == "*" {
          has_star = true;
          values.clear();
        }
        Bound::Open
      }
      _ if has_star && !is_at_top => return,
      _ => return values.push((name.to_string(), by.field("right"))),
    };
    if out.get(name) != Some(&Bound::Open) {
      out.insert(name.to_string(), bound);
    }
  });
  for (name, value) in values {
    // `total = cart.total` after `import cart` gives the name as the import does.
    let path = value.map(|v| v.text().to_string()).unwrap_or_default();
    let (head, last) = (path.split('.').next(), path.rsplit('.').next());
    let head = head.and_then(|h| out.get(h).or_else(|| file.get(h)));
    let is_part = head == Some(&Bound::Open) && last == Some(name.as_str());
    let bound = out.entry(name).or_insert(Bound::Value);
    if is_part {
      *bound = Bound::Open;
    }
  }
  // `global total` makes the name the file's, unless an import here gives it.
  crate::adapters::base::walk_preorder(scope, |n| {
    if matches!(n.kind().as_ref(), "global_statement" | "nonlocal_statement") {
      for name in n.children().filter(|c| c.kind() == "identifier") {
        let bound = file.get(&*name.text()).copied().unwrap_or(Bound::Open);
        let here = out.entry(name.text().to_string()).or_insert(bound);
        if *here != Bound::Open {
          *here = bound;
        }
      }
    }
    !matches!(
      n.kind().as_ref(),
      "function_definition" | "class_definition" | "lambda"
    )
  });
  out
}

/// Bind the names an assignment target binds: `ty` for a plain name, none
/// for each name of a tuple or list target. It walks with its own stack,
/// as a frame per nested tuple overflowed it (#161).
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
  crate::adapters::base::walk_preorder(target, |n| match n.kind().as_ref() {
    "identifier" => {
      f(&n.text());
      false
    }
    "pattern_list"
    | "expression_list"
    | "tuple_pattern"
    | "list_pattern"
    | "as_pattern_target"
    | "tuple"
    | "list"
    | "list_splat_pattern"
    | "list_splat"
    | "parenthesized_expression" => true,
    _ => false,
  });
}

/// The names of the type parameters a function or a class declares
/// (`T` and `U` in `def f[T: Base, U]`).
fn _py_type_params<'a, D: Doc>(node: &Node<'a, D>) -> Vec<String> {
  let mut out = Vec::new();
  if let Some(params) = node.field("type_parameters") {
    for p in params.children().filter(|c| c.is_named()) {
      let mut first = None;
      crate::adapters::base::walk_preorder(&p, |n| {
        if first.is_none() && n.kind() == "identifier" {
          first = Some(n.text().to_string());
        }
        first.is_none()
      });
      out.extend(first);
    }
  }
  out
}

/// Whether `func` is decorated `@staticmethod`, or `@builtins.staticmethod`.
fn _py_is_static<'a, D: Doc>(func: &Node<'a, D>) -> bool {
  _py_has_decorator(func, |d| d.rsplit('.').next() == Some("staticmethod"))
}

fn _py_parameters<'a, 'p, D: Doc>(
  params: &'p Node<'a, D>,
) -> impl Iterator<Item = Node<'a, D>> + 'p {
  params
    .children()
    .filter(|c| c.is_named() && c.kind() != "comment")
}

/// Whether the first parameter of `func` is `cls`, the class around it. A
/// metaclass calls the first parameter of a plain method `cls` too, where it
/// is the class that the metaclass has made.
fn _py_takes_its_class<'a, D: Doc>(func: &Node<'a, D>) -> bool {
  let is_cls = |p: Node<'a, D>| match p.kind().as_ref() {
    "typed_parameter" => p.children().next().is_some_and(|n| n.text() == "cls"),
    _ => p.text() == "cls",
  };
  let name = func.field("name").map(|n| n.text().into_owned());
  let hooks = ["__init_subclass__", "__class_getitem__"];
  let implicit = |n: String| n == "__new__" || hooks.contains(&n.as_str()) && !_py_is_static(func);
  let is_classmethod = |d: &str| matches!(d, "classmethod" | "abstractclassmethod");
  func
    .field("parameters")
    .is_some_and(|ps| _py_parameters(&ps).next().is_some_and(is_cls))
    && _enclosing_class(func).is_some()
    && (name.is_some_and(implicit)
      || _py_has_decorator(func, |d| d.rsplit('.').next().is_some_and(is_classmethod)))
}

fn _py_has_decorator<'a, D: Doc>(func: &Node<'a, D>, is: impl Fn(&str) -> bool) -> bool {
  func
    .parent()
    .filter(|p| p.kind() == "decorated_definition")
    .is_some_and(|p| {
      p.children()
        .filter(|c| c.kind() == "decorator")
        .any(|d| is(d.text().trim_start_matches('@').trim()))
    })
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
  _bound_names(&ast.root(), &mut |name, _| out.push(name.to_string()));
  out
}

/// The names that the module `root` gives to something else than an import, or to a function
/// or a class of a block, which it may not run, or drops (`del Tax`), each with its line. An
/// assignment in an `except` is left out, as it stands in for what the `try` binds, and so is
/// `Tax = wrap(Tax)`, which still means the `Tax` above. Under `if __name__ == "__main__":`
/// only functions and classes count, in a scope of their own.
pub fn rebound_names<'a, D: Doc>(root: &Node<'a, D>) -> Vec<(String, u32, UseScope)> {
  let mut out = Vec::new();
  for statement in root.children() {
    let scope = match _is_script(&statement) {
      true => UseScope::Script,
      false => UseScope::default(),
    };
    _bound_names(&statement, &mut |name, by| {
      let kind = by.kind();
      if kind.starts_with("import") {
        return;
      }
      if kind.ends_with("_definition") {
        let decorated = by.parent();
        let decorated = decorated.filter(|p| p.kind() == "decorated_definition");
        let at = decorated.unwrap_or_else(|| by.clone());
        if at.parent().is_some_and(|p| p.kind() != "module") {
          out.push((name.to_string(), at.start_pos().line() as u32 + 1, scope));
        }
        return;
      }
      if scope == UseScope::Script {
        return;
      }
      let mut around = by.ancestors();
      let in_except = around.any(|a| a.kind().starts_with("except"));
      let value = by.field("right").filter(|_| kind == "assignment");
      // Not the `Tax` of `b.Tax` or of `make(Tax=1)`, nor that of `Tax()`,
      // `Tax.make()` or `Tax[int]()`, which give an object.
      let is_name = |n: &Node<'a, D>| {
        let parent = n.parent();
        let mut parts = ["attribute", "name", "function", "object"].into_iter();
        let part_of = |f| parent.as_ref().and_then(|p| p.field(f));
        let is_part = parts.any(|f| part_of(f).is_some_and(|part| part.range() == n.range()));
        n.kind() == "identifier" && n.text() == name && !is_part
      };
      let mut wraps = false;
      if let Some(value) = value {
        crate::adapters::base::walk_preorder(&value, |n| {
          wraps |= is_name(n);
          let is_called =
            |p: Node<'a, D>| p.field("function").is_some_and(|f| f.range() == n.range());
          n.kind() != "lambda" && !n.parent().is_some_and(is_called)
        });
      }
      if !in_except && !wraps {
        out.push((name.to_string(), by.start_pos().line() as u32 + 1, scope));
      }
    });
    if scope == UseScope::Script {
      continue;
    }
    crate::adapters::base::walk_preorder(&statement, |n| {
      if n.kind() == "delete_statement" {
        let line = n.start_pos().line() as u32 + 1;
        let mut drop = |name: &str| out.push((name.to_string(), line, scope));
        for target in n.children().filter(|c| c.is_named()) {
          _py_target_names(&target, &mut drop);
        }
      }
      !matches!(
        n.kind().as_ref(),
        "function_definition" | "class_definition" | "lambda"
      )
    });
  }
  out
}

/// The names that `node` binds in the scope it stands in, each with what binds
/// it.
fn _bound_names<'a, D: Doc>(node: &Node<'a, D>, found: &mut impl FnMut(&str, &Node<'a, D>)) {
  crate::adapters::base::walk_preorder(node, |n| {
    let mut add = |name: &str| found(name, n);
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
}

/// The class around a method, past a decorator.
fn _enclosing_class<'a, D: Doc>(func: &Node<'a, D>) -> Option<Node<'a, D>> {
  let mut n = func.parent();
  while let Some(cur) = n {
    match cur.kind().as_ref() {
      "class_definition" => return Some(cur),
      kind if kind == "decorated_definition" || _is_compound(kind) => n = cur.parent(),
      _ => return None,
    }
  }
  None
}

/// A class's attributes with their types, by the class's byte range.
type ClassAttrs = std::collections::HashMap<(usize, usize), Vec<(String, Option<String>)>>;

thread_local! {
  /// [`_class_attribute_types`] of each class of the file being parsed.
  /// Every method of a class reads them, and a walk of the class per
  /// method was quadratic in its size. `parse` empties it before and
  /// after each file.
  static CLASS_ATTRS: std::cell::RefCell<ClassAttrs> = std::cell::RefCell::default();
  /// What the top of the file being parsed binds ([`_py_names`]).
  static FILE_NAMES: std::cell::RefCell<FileNames> = std::cell::RefCell::default();
  /// How many classes [`_class_attribute_types`] walked, which a test reads.
  #[cfg(test)]
  static CLASS_WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// [`_class_attribute_types`], walked once per class of the file.
fn _class_attributes_once<'a, D: Doc>(class: &Node<'a, D>) -> Vec<(String, Option<String>)> {
  let range = class.range();
  let id = (range.start, range.end);
  if let Some(found) = CLASS_ATTRS.with(|c| c.borrow().get(&id).cloned()) {
    return found;
  }
  let found = _class_attribute_types(class);
  CLASS_ATTRS.with(|c| c.borrow_mut().insert(id, found.clone()));
  found
}

/// The attributes of `class` with their types: an annotation in its body
/// (`f: Foo`), and an assignment to `self.f` in any of its methods. An
/// attribute assigned twice with another type, or with none, has none.
fn _class_attribute_types<'a, D: Doc>(class: &Node<'a, D>) -> Vec<(String, Option<String>)> {
  #[cfg(test)]
  CLASS_WALKS.with(|w| w.set(w.get() + 1));
  let mut types = super::base::ReceiverTypes::default();
  let mut names = Vec::new();
  let mut annotated = Vec::new();
  let mut unannotated = Vec::new();
  // The names each method binds, by the method's byte range, read once.
  let mut bound: MethodBinds = std::collections::HashMap::new();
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
          annotated.push(left.text().to_string());
          Some(left.text().to_string())
        }
        // `f = …` in the class body binds the name again, with no type.
        "identifier" if _directly_in(n, &body) => {
          unannotated.push(left.text().to_string());
          None
        }
        "attribute" if left.field("object").is_some_and(|o| o.text() == "self") => {
          left.field("attribute").map(|a| a.text().to_string())
        }
        _ => None,
      };
      // `self.f = Client()` in a method that binds `Client` again (a
      // parameter, a local) may construct anything there.
      let ty = match ty {
        Some(t) if n.field("type").is_none() && attr.is_some() => {
          let head = t.split('.').next().unwrap_or(&t).to_string();
          (!_method_binds(n, &body, &head, &mut bound)).then_some(t)
        }
        ty => ty,
      };
      if let Some(attr) = attr {
        types.bind(&attr, ty);
        names.push(attr);
      }
      // `self.f, rest = …` and `[self.f] = …` write `f` with a value of no
      // known type.
      if left.kind() != "attribute" {
        for a in _self_attributes_written(&left) {
          types.bind(&a, None);
          names.push(a);
        }
      }
      true
    }
    // `for self.f in …`, `with … as self.f` and `self.f += …` write `f`
    // with a value of no known type too.
    "for_statement" | "for_in_clause" | "augmented_assignment" | "as_pattern_target" => {
      let target = match n.kind().as_ref() {
        "as_pattern_target" => Some(n.clone()),
        _ => n.field("left"),
      };
      for a in target.iter().flat_map(_self_attributes_written) {
        types.bind(&a, None);
        names.push(a);
      }
      true
    }
    _ => true,
  });
  // An annotated attribute the class body also assigns without the
  // annotation (`f: Foo` and `f = Bar()`) has no type.
  for attr in unannotated.iter().filter(|a| annotated.contains(a)) {
    types.bind(attr, None);
  }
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

/// The attributes of `self` the write target `target` names: `f` of
/// `self.f`, also inside a tuple or list target, behind `*` or in
/// parentheses.
fn _self_attributes_written<'a, D: Doc>(target: &Node<'a, D>) -> Vec<String> {
  let mut out = Vec::new();
  crate::adapters::base::walk_preorder(target, |m| match m.kind().as_ref() {
    "attribute" => {
      if m.field("object").is_some_and(|o| o.text() == "self") {
        out.extend(m.field("attribute").map(|a| a.text().to_string()));
      }
      false
    }
    "pattern_list"
    | "tuple_pattern"
    | "list_pattern"
    | "tuple"
    | "list"
    | "list_splat_pattern"
    | "list_splat"
    | "parenthesized_expression"
    | "as_pattern_target" => true,
    _ => false,
  });
  out
}

/// The names a method binds, by the method's byte range.
type MethodBinds = std::collections::HashMap<(usize, usize), Vec<String>>;

/// Whether a function of the class body `class_body` around the statement
/// `n` binds `name` (a parameter, a local, a local class or import): the
/// method, or a function inside it. Each function's names are read once
/// into `bound`. `false` for a statement in no method.
fn _method_binds<'a, D: Doc>(
  n: &Node<'a, D>,
  class_body: &Node<'a, D>,
  name: &str,
  bound: &mut MethodBinds,
) -> bool {
  let mut cur = n.parent();
  while let Some(p) = cur {
    if p.range() == class_body.range() {
      return false;
    }
    if p.kind() == "function_definition" {
      let r = p.range();
      let names = bound.entry((r.start, r.end)).or_insert_with(|| {
        p.field("body")
          .map(|b| {
            _receiver_types_with(&p, &b, false)
              .all_names()
              .map(str::to_string)
              .collect()
          })
          .unwrap_or_default()
      });
      if names.iter().any(|b| b == name) {
        return true;
      }
    }
    cur = p.parent();
  }
  false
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
/// `list` for `list[str]`, and all of these in quotes, as a file writes a name
/// that it imports for type checkers only. `None` for a union
/// (`Foo | None`), `Optional[Foo]` and the other wrappers.
fn _py_type_name<'a, D: Doc>(ty: &Node<'a, D>) -> Option<String> {
  // Peel in a loop: a frame per level overflowed the stack on deeply
  // nested annotations (#161).
  let mut ty = ty.clone();
  loop {
    match ty.kind().as_ref() {
      "type" => {
        let inner = ty.children().find(|c| c.is_named());
        ty = inner?;
      }
      "identifier" => {
        let name = ty.text().to_string();
        return (!PY_WRAPPERS.contains(&name.as_str())).then_some(name);
      }
      "attribute" => {
        let name = ty.field("attribute")?.text().to_string();
        return (!PY_WRAPPERS.contains(&name.as_str())).then(|| ty.text().to_string());
      }
      "string" => {
        let text = ty.text();
        let text = text.trim_matches(['"', '\'']).trim();
        let (name, given) = text.split_at(text.find('[').unwrap_or(text.len()));
        let name = name.trim();
        // `Box[int]`, and no `Box[int] | None`.
        let mut depth = 0;
        let closes = |(_, c): &(usize, char)| {
          depth += i32::from(*c == '[') - i32::from(*c == ']');
          depth == 0
        };
        let end = given.char_indices().find(closes);
        if end.map_or(!given.is_empty(), |(at, _)| at + 1 < given.len()) {
          return None;
        }
        let is_word = |part: &str| {
          let is_part = |c: char| c.is_alphanumeric() || c == '_';
          let is_number = part.starts_with(|c: char| c.is_ascii_digit());
          !part.is_empty() && !is_number && part.chars().all(is_part)
        };
        let is_wrapper = name
          .rsplit('.')
          .next()
          .is_some_and(|n| PY_WRAPPERS.contains(&n));
        return (name.split('.').all(is_word) && !is_wrapper).then(|| name.to_string());
      }
      "generic_type" | "subscript" => {
        let base = ty
          .field("value")
          .or_else(|| ty.children().find(|c| c.is_named()));
        ty = base?;
      }
      _ => return None,
    }
  }
}

/// The calls in `node`, and the functions, lambdas and comprehensions in it, whose calls are
/// not among them.
fn _walk_calls_in_body<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
) -> (Vec<CallSite>, Vec<Node<'a, D>>) {
  let (mut out, mut scopes) = (Vec::new(), Vec::new());
  crate::adapters::base::walk_preorder(node, |node| {
    match node.kind().as_ref() {
      "function_definition"
      | "lambda"
      | "list_comprehension"
      | "set_comprehension"
      | "dictionary_comprehension"
      | "generator_expression" => {
        scopes.push(node.clone());
        return false;
      }
      "call" => out.extend(_call_site_from_call(node, src)),
      "decorator" => out.extend(_call_site_from_decorator(node, src)),
      _ => {}
    }
    true
  });
  (out, scopes)
}

/// The call of `cached` that `@cached` makes. `@option("--url")` holds a call already, and
/// Python's own `@property` and the like are none to record.
fn _call_site_from_decorator<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<CallSite> {
  let text = node.text();
  let name = _decorator_name(&text).unwrap_or_default();
  let name = name.trim_start_matches('@').rsplit('.').next();
  let is_of_python = matches!(name, Some("staticmethod" | "classmethod" | "property"));
  if is_of_python || _is_property_decorator(&text) {
    return None;
  }
  let mut parts = node.children();
  let named = parts.find(|c| matches!(c.kind().as_ref(), "identifier" | "attribute"))?;
  _call_site(&named, src)
}

fn _call_site_from_call<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<CallSite> {
  _call_site(&node.field("function")?, src)
}

/// A call of what the expression `func` names.
fn _call_site<'a, D: Doc>(func: &Node<'a, D>, src: &[u8]) -> Option<CallSite> {
  let (name, receiver) = _extract_callee_name(func, src)?;
  let line = func.start_pos().line() as u32 + 1;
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

/// The names that the module `root` imports. One of a block that may not run
/// counts only where nothing above it binds the name (`UseScope::gives_way`), and
/// one that two branches of an `if` bind is left to the rules by name.
fn _walk_imports<'a, D: Doc>(root: &Node<'a, D>, src: &[u8], out: &mut Vec<ImportBinding>) {
  // Where `out` has the import of each name, if one of them is meant, and whether that
  // one gives way.
  let mut given: HashMap<String, Option<(usize, bool)>> = HashMap::new();
  visit_imports(root, &mut |statement, scope| {
    if !scope.is_of_module() {
      return;
    }
    let line = statement.start_pos().line() as u32 + 1;
    let mut found = Vec::new();
    match statement.kind().as_ref() {
      "import_statement" => _handle_import_statement(statement, src, line, &mut found),
      _ => _handle_import_from(statement, src, line, &mut found),
    }
    for binding in found {
      let of = |b: &ImportBinding| (b.module.clone(), b.imported.clone());
      match given.get(&binding.local).copied() {
        Some(_) if scope.gives_way() => continue,
        Some(Some((at, false))) if scope == UseScope::Branch => {
          if of(&out[at]) != of(&binding) {
            given.insert(binding.local, None);
          }
          continue;
        }
        Some(None) if scope == UseScope::Branch => continue,
        _ => {}
      }
      let at = (out.len(), scope.gives_way());
      given.insert(binding.local.clone(), Some(at));
      out.push(binding);
    }
  });
  out.retain(|binding| given.get(&binding.local) != Some(&None));
}

/// Whether the statement `node` is `if __name__ == "__main__":`.
fn _is_script<'a, D: Doc>(node: &Node<'a, D>) -> bool {
  let condition = node
    .field("condition")
    .filter(|_| node.kind() == "if_statement");
  let is_main = |c: &str| {
    let has_both = c.contains("__name__") && c.contains("__main__");
    has_both && !c.contains("!=")
  };
  condition.is_some_and(|c| is_main(&c.text()))
}

/// Visits the import statements of the module `root` in their order, each with
/// where it stands.
pub fn visit_imports<'a, D: Doc>(
  root: &Node<'a, D>,
  visit: &mut impl FnMut(&Node<'a, D>, UseScope),
) {
  let mut rest = vec![(root.clone(), UseScope::default())];
  while let Some((node, scope)) = rest.pop() {
    if matches!(
      node.kind().as_ref(),
      "import_statement" | "import_from_statement"
    ) {
      visit(&node, scope);
      continue;
    }
    let first = rest.len();
    let children = node.children().filter(|c| c.is_named());
    rest.extend(children.filter_map(|c| _scope_of_imports(&c, &node, scope).map(|s| (c, s))));
    rest[first..].reverse();
  }
}

/// The scope of the imports in `node`, if it can have any. `parent`, the node
/// around it, is in `scope`.
fn _scope_of_imports<'a, D: Doc>(
  node: &Node<'a, D>,
  parent: &Node<'a, D>,
  scope: UseScope,
) -> Option<UseScope> {
  // What is no import of the module's stays so.
  let below = |kind| match scope {
    UseScope::Fallback if kind == UseScope::Branch => scope,
    UseScope::Module(_) | UseScope::Branch | UseScope::Fallback => kind,
    UseScope::Inline if kind == UseScope::Skipped => UseScope::Function,
    _ => scope,
  };
  Some(match node.kind().as_ref() {
    "import_statement" | "import_from_statement" => scope,
    "function_definition" => UseScope::Function,
    "class_definition" => below(UseScope::Inline),
    "block" | "elif_clause" | "else_clause" if parent.kind() == "if_statement" => {
      let condition = parent.field("condition").map(|n| n.text().to_string());
      let condition = condition.unwrap_or_default();
      let is_typing = |c: &str| c == "TYPE_CHECKING" || c.ends_with(".TYPE_CHECKING");
      // The branch that other files do not come to.
      let (is_then, why) = match condition.strip_prefix("not ") {
        Some(c) if is_typing(c) => (false, UseScope::Skipped),
        _ if is_typing(&condition) => (true, UseScope::Skipped),
        _ if _is_script(parent) => (true, UseScope::Script),
        _ => return Some(below(UseScope::Branch)),
      };
      match is_then == (node.kind() == "block") {
        true => below(why),
        false => scope,
      }
    }
    "except_clause" | "except_group_clause" => below(UseScope::Fallback),
    "case_clause" => below(UseScope::Branch),
    kind if kind == "decorated_definition" || _is_compound(kind) => scope,
    _ => return None,
  })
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
          require: false,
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
            require: false,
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
          require: false,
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
            require: false,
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
  fn a_class_s_attributes_are_read_once_for_all_its_methods() {
    // Each method's `self.f` reads the class's attributes. A walk of the
    // class per method was quadratic in the class's size.
    let mut src = String::from("class Big:\n    f: int = 0\n");
    for i in 0..30 {
      src.push_str(&format!(
        "    def m{i}(self):\n        self.g{i} = Big()\n        self.f.bit_length()\n"
      ));
    }
    super::CLASS_WALKS.with(|w| w.set(0));
    let parsed = crate::main_helpers::parse_source(std::path::Path::new("big.py"), src).unwrap();
    assert_eq!(parsed.declarations[0].children.len(), 31);
    assert_eq!(super::CLASS_WALKS.with(|w| w.get()), 1);
  }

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
