use super::base::{
  code_text, collapse_ws, field_text, walk_back, without_comments, LanguageAdapter,
};
use crate::core::{
  CallKind, CallSite, Declaration, DeclarationKind, ImportBinding, ParseResult, ReceiverScope,
};
use ast_grep_core::{Doc, Node};
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub struct RustAdapter;

impl LanguageAdapter for RustAdapter {
  fn language_name(&self) -> &'static str {
    "rust"
  }

  fn parse<'a, D: Doc>(&self, path: &Path, source: &[u8], root: Node<'a, D>) -> ParseResult {
    let _macros = MacroScope::enter(&root, source);
    SCOPE_USES.with(|c| c.borrow_mut().clear());
    SUPER_GLOBS.with(|c| c.borrow_mut().clear());
    MODULE_NAMES.with(|c| c.borrow_mut().clear());
    BODY_NAMES.with(|c| c.borrow_mut().clear());
    let mut decls = Vec::new();
    _walk_mod(&root, source, &mut decls);
    SCOPE_USES.with(|c| c.borrow_mut().clear());
    SUPER_GLOBS.with(|c| c.borrow_mut().clear());
    MODULE_NAMES.with(|c| c.borrow_mut().clear());
    BODY_NAMES.with(|c| c.borrow_mut().clear());
    let mut imports = Vec::new();
    _walk_imports(&root, source, &mut imports);
    let mut inner_imports = Vec::new();
    _walk_inner_imports(&root, source, &mut inner_imports);
    ParseResult {
      path: path.to_path_buf(),
      language: self.language_name(),
      source: source.to_vec(),
      line_count: source.iter().filter(|&&b| b == b'\n').count() + 1,
      declarations: decls,
      error_count: 0,
      imports,
      object_properties: Vec::new(),
      local_classes: Vec::new(),
      inner_imports,
      self_types: Vec::new(),
      calls: Vec::new(),
    }
  }
}

/// Walk a module (or the file root) in two passes:
/// 1. Emit every top-level decl as today, EXCEPT `impl_item` which is
///    held aside in `pending_impls`.
/// 2. Distribute each pending impl into its target type's `bases` /
///    `children`. Impls whose target isn't declared in this scope (e.g.
///    `impl Display for Foo` where Foo lives in another crate) fall
///    through as a synthesized top-level decl, matching the pre-rewrite
///    behaviour so we never lose info.
///
/// `ast-bro implements Trait` now finds the *struct*, not a
/// synthetic `impl_Foo` shadow.
fn _walk_mod<'a, D: Doc>(node: &Node<'a, D>, src: &[u8], out: &mut Vec<Declaration>) {
  let mut pending_impls: Vec<Declaration> = Vec::new();

  for child in node.children() {
    if !child.is_named() {
      continue;
    }
    if child.kind() == "impl_item" {
      pending_impls.push(_impl_to_decl(&child, src));
    } else if let Some(decl) = _node_to_decl(&child, src) {
      out.push(decl);
    }
  }

  for mut impl_decl in pending_impls {
    // A trait impl inherits its *trait's* reach: methods implementing
    // a locally-declared private trait are not public API even when
    // the implementing type is pub. Traits we can't see (other files,
    // std) keep the inherited "" — their modifier is unknowable here.
    let trait_private = impl_decl
      .bases
      .first()
      .map(|b| {
        let no_generics = b.split('<').next().unwrap_or(b).trim();
        _local_trait_is_private(no_generics, out)
      })
      .unwrap_or(false);
    if trait_private {
      for c in impl_decl.children.iter_mut() {
        if c.visibility.is_empty() {
          c.visibility = "private".to_string();
        }
      }
    }
    // `_impl_to_decl` synthesises a name like `impl_Foo`; the real
    // target is the suffix, without its generic arguments: `impl<T>
    // Foo<T>` and `impl Shape for Foo<u8>` are impls of `struct Foo<T>`,
    // which is declared under the name `Foo` (#98).
    let impl_type = impl_decl
      .name
      .strip_prefix("impl_")
      .unwrap_or(&impl_decl.name);
    let target_name = impl_type
      .split('<')
      .next()
      .unwrap_or(impl_type)
      .trim()
      .to_string();

    if let Some(target) = out
      .iter_mut()
      .find(|d| d.name == target_name && _is_regroup_target(&d.kind))
    {
      // A `#[cfg(test)] impl` builds its methods only under test. The impl
      // is gone once they join the type, so each keeps that mark itself,
      // and the type stays as it is (#186).
      let test_marks: Vec<String> = impl_decl
        .attrs
        .iter()
        .filter(|a| crate::changes::compare::attr_marks_test(a))
        .cloned()
        .collect();
      for c in impl_decl.children.iter_mut() {
        for (i, mark) in test_marks.iter().enumerate() {
          c.attrs.insert(i, mark.clone());
        }
      }
      // Trait impl: lift the trait into the target's `bases` so
      // `find_implementations` traverses Foo, not impl_Foo.
      for b in impl_decl.bases {
        if !target.bases.contains(&b) {
          target.bases.push(b);
        }
      }
      // Inherent or trait impl: methods become members of the type.
      target.children.extend(impl_decl.children);
    } else {
      // Target type lives elsewhere (cross-crate / foreign type).
      // Keep the synthesized decl so the methods aren't lost.
      out.push(impl_decl);
    }
  }
}

/// Does a (possibly path-qualified) trait reference resolve to a trait
/// declared `private` in the scope this walk can see? The path is
/// interpreted, never collapsed: `self::` names the current scope and is
/// stripped; `a::b::Trait` descends the scope's `mod` (Namespace) children
/// segment by segment; a lone `Trait` reads the current scope directly.
/// `crate::`/`super::`/absolute paths anchor outside this walk's view, and
/// a path whose segments don't resolve here names a trait we can't see —
/// in both cases the answer is `false`: never guess by bare name, a
/// same-named local trait is not the trait the impl qualified its way to.
fn _local_trait_is_private(path: &str, scope: &[Declaration]) -> bool {
  let path = path.strip_prefix("self::").unwrap_or(path);
  if path.starts_with("crate::") || path.starts_with("super::") || path.starts_with("::") {
    return false;
  }
  let mut segments = path.split("::").map(str::trim);
  let Some(mut name) = segments.next() else {
    return false;
  };
  let mut cur = scope;
  for seg in segments {
    let Some(ns) = cur
      .iter()
      .find(|d| d.kind == DeclarationKind::Namespace && d.name == name)
    else {
      return false;
    };
    cur = &ns.children;
    name = seg;
  }
  cur
    .iter()
    .any(|d| d.kind == DeclarationKind::Interface && d.name == name && d.visibility == "private")
}

fn _is_regroup_target(kind: &DeclarationKind) -> bool {
  matches!(
    kind,
    DeclarationKind::Struct
      | DeclarationKind::Enum
      | DeclarationKind::Interface
      | DeclarationKind::Class
      | DeclarationKind::Record
  )
}

fn _node_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  let kind = node.kind();

  if kind == "struct_item" {
    return Some(_struct_to_decl(node, src));
  }
  if kind == "enum_item" {
    return Some(_enum_to_decl(node, src));
  }
  if kind == "trait_item" {
    return Some(_trait_to_decl(node, src));
  }
  if kind == "function_item" {
    return Some(_function_to_decl(node, src, false, Vis::Owned, None));
  }
  if kind == "mod_item" {
    return Some(_mod_to_decl(node, src));
  }
  if kind == "macro_definition" {
    return Some(_macro_to_decl(node, src));
  }
  if kind == "foreign_mod_item" {
    return Some(_foreign_mod_to_decl(node, src));
  }
  if kind == "union_item" {
    // Treated as a struct for outline purposes — same shape as far
    // as users navigating an outline care.
    return Some(_struct_to_decl(node, src));
  }
  if kind == "const_item" || kind == "static_item" {
    // Module-level constants and statics, as fields: they stay out of
    // `digest` (`--no-fields`) the way the Go and TypeScript adapters'
    // constants do (#143).
    return _const_or_static_to_field(node, src, Vis::Owned);
  }
  if kind == "type_item" {
    return _type_item_to_decl(node, src);
  }

  None
}

fn _struct_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Declaration {
  let name = field_text(node, "name").unwrap_or_else(|| "?".to_string());

  let mut attrs = Vec::new();
  let mut docs = Vec::new();
  _extract_attrs_and_docs(node, src, &mut attrs, &mut docs);

  let mut children = Vec::new();
  if let Some(body) = node.field("body") {
    match body.kind().as_ref() {
      "field_declaration_list" => {
        for field in body.children() {
          if field.kind() == "field_declaration" {
            if let Some(fd) = _field_to_decl(&field, src) {
              children.push(fd);
            }
          }
        }
      }
      "ordered_field_declaration_list" => {
        // Tuple struct: tree-sitter renders the body as a flat
        // sequence of `visibility_modifier?` + type nodes (no
        // `field_declaration` wrapper). Track the running visibility
        // and emit one Field per type, with synthetic name "0", "1",…
        // so users can navigate `pair.0` style.
        let mut pending_vis = String::new();
        let mut pending_attrs: Vec<String> = Vec::new();
        let mut idx = 0usize;
        for c in body.children() {
          if !c.is_named() {
            continue;
          }
          let k = c.kind();
          if k == "visibility_modifier" {
            pending_vis = collapse_ws(&c.text());
            continue;
          }
          if k == "attribute_item" {
            pending_attrs.push(collapse_ws(&c.text()));
            continue;
          }
          children.push(_positional_field_to_decl(
            &c,
            src,
            idx,
            std::mem::take(&mut pending_vis),
            std::mem::take(&mut pending_attrs),
          ));
          idx += 1;
        }
      }
      _ => {}
    }
  }
  // Unit structs (`struct Foo;`) have no body field — children stays empty,
  // which is the correct outline.

  let sig_end = node
    .field("body")
    .map(|b| b.range().start)
    .unwrap_or(node.range().end);
  let mut sig = collapse_ws(&without_comments(node, node.range().start..sig_end, src))
    .trim_end_matches(&[' ', '{', ';'][..])
    .to_string();
  // `struct Foo();` has no field to show that `Foo()` builds it.
  let body = node.field("body").map(|b| b.kind().into_owned());
  if body.as_deref() == Some("ordered_field_declaration_list") && children.is_empty() {
    sig.push_str("()");
  }

  Declaration {
    kind: DeclarationKind::Struct,
    name,
    signature: sig,
    bases: Vec::new(),
    deprecated: false,
    attrs,
    docs,
    docs_inside: false,
    group: None,
    visibility: _visibility_or_private(node, src),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: node.range().start,
    end_byte: node.range().end,
    doc_start_byte: _doc_start(node),
    native_kind: None,
    modifiers: Vec::new(),
    children,
    calls: Vec::new(),
  }
}

fn _enum_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Declaration {
  let name = field_text(node, "name").unwrap_or_else(|| "?".to_string());

  let mut attrs = Vec::new();
  let mut docs = Vec::new();
  _extract_attrs_and_docs(node, src, &mut attrs, &mut docs);

  let mut children = Vec::new();
  if let Some(body) = node.field("body") {
    for variant in body.children() {
      if variant.kind() == "enum_variant" {
        let vname = field_text(&variant, "name").unwrap_or_else(|| "?".to_string());
        let vr = variant.range();
        children.push(Declaration {
          kind: DeclarationKind::EnumMember,
          name: vname.clone(),
          signature: vname,
          bases: Vec::new(),
          attrs: Vec::new(),
          docs: Vec::new(),
          docs_inside: false,
          group: None,
          visibility: String::new(),
          start_line: variant.start_pos().line() + 1,
          end_line: variant.end_pos().line() + 1,
          start_byte: vr.start,
          end_byte: vr.end,
          doc_start_byte: vr.start,
          native_kind: None,
          modifiers: Vec::new(),
          deprecated: false,
          children: Vec::new(),
          calls: Vec::new(),
        });
      }
    }
  }

  let sig_end = node
    .field("body")
    .map(|b| b.range().start)
    .unwrap_or(node.range().end);
  let sig = collapse_ws(&without_comments(node, node.range().start..sig_end, src))
    .trim_end_matches(&[' ', '{'][..])
    .to_string();

  Declaration {
    kind: DeclarationKind::Enum,
    name,
    signature: sig,
    bases: Vec::new(),
    deprecated: false,
    attrs,
    docs,
    docs_inside: false,
    group: None,
    visibility: _visibility_or_private(node, src),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: node.range().start,
    end_byte: node.range().end,
    doc_start_byte: _doc_start(node),
    native_kind: None,
    modifiers: Vec::new(),
    children,
    calls: Vec::new(),
  }
}

fn _trait_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Declaration {
  let name = field_text(node, "name").unwrap_or_else(|| "?".to_string());

  let mut attrs = Vec::new();
  let mut docs = Vec::new();
  _extract_attrs_and_docs(node, src, &mut attrs, &mut docs);

  let mut children = Vec::new();
  if let Some(body) = node.field("body") {
    let owner = SelfScope {
      self_type: Some(name.clone()),
      fields: Vec::new(),
    };
    for item in body.children() {
      match item.kind().as_ref() {
        "function_signature_item" | "function_item" => {
          children.push(_function_to_decl(
            &item,
            src,
            true,
            Vis::Inherited,
            Some(&owner),
          ));
        }
        "associated_type" => {
          if let Some(d) = _associated_type_to_decl(&item, src) {
            children.push(d);
          }
        }
        "const_item" => {
          if let Some(d) = _const_or_static_to_field(&item, src, Vis::Inherited) {
            children.push(d);
          }
        }
        _ => {}
      }
    }
  }

  let sig_end = node
    .field("body")
    .map(|b| b.range().start)
    .unwrap_or(node.range().end);
  let sig = collapse_ws(&without_comments(node, node.range().start..sig_end, src))
    .trim_end_matches(&[' ', '{'][..])
    .to_string();

  Declaration {
    kind: DeclarationKind::Interface,
    name,
    signature: sig,
    bases: Vec::new(),
    deprecated: false,
    attrs,
    docs,
    docs_inside: false,
    group: None,
    visibility: _visibility_or_private(node, src),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: node.range().start,
    end_byte: node.range().end,
    doc_start_byte: _doc_start(node),
    native_kind: None,
    modifiers: Vec::new(),
    children,
    calls: Vec::new(),
  }
}

fn _impl_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Declaration {
  let name = field_text(node, "type").unwrap_or_else(|| "?".to_string());
  let trait_node = node.field("trait");
  let trait_name = trait_node.as_ref().map(code_text);

  let mut attrs = Vec::new();
  let mut docs = Vec::new();
  _extract_attrs_and_docs(node, src, &mut attrs, &mut docs);

  let mut children = Vec::new();
  if let Some(body) = node.field("body") {
    // Trait-impl items carry no modifier of their own and inherit the
    // trait's reach; inherent-impl items without `pub` are module-private.
    let vis = if trait_node.is_some() {
      Vis::Inherited
    } else {
      Vis::Owned
    };
    let owner = SelfScope::of_impl(node, src);
    for item in body.children() {
      match item.kind().as_ref() {
        "function_item" => children.push(_function_to_decl(&item, src, true, vis, Some(&owner))),
        "const_item" => {
          if let Some(d) = _const_or_static_to_field(&item, src, vis) {
            children.push(d);
          }
        }
        _ => {}
      }
    }
  }

  let mut sig = "impl ".to_string();
  if let Some(t) = &trait_name {
    sig.push_str(t);
    sig.push_str(" for ");
  }
  sig.push_str(&name);

  Declaration {
    kind: DeclarationKind::Class,
    name: format!("impl_{}", name),
    signature: sig,
    bases: trait_name.into_iter().collect(),
    deprecated: false,
    attrs,
    docs,
    docs_inside: false,
    group: None,
    visibility: String::new(),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: node.range().start,
    end_byte: node.range().end,
    doc_start_byte: _doc_start(node),
    native_kind: None,
    modifiers: Vec::new(),
    children,
    calls: Vec::new(),
  }
}

fn _function_to_decl<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  is_method: bool,
  vis: Vis,
  owner: Option<&SelfScope<'a, D>>,
) -> Declaration {
  let name = field_text(node, "name").unwrap_or_else(|| "?".to_string());

  let mut attrs = Vec::new();
  let mut docs = Vec::new();
  _extract_attrs_and_docs(node, src, &mut attrs, &mut docs);

  let sig_end = node
    .field("body")
    .map(|b| b.range().start)
    .unwrap_or(node.range().end);
  let sig = collapse_ws(&without_comments(node, node.range().start..sig_end, src))
    .trim_end_matches(&[' ', '{', ';'][..])
    .to_string();

  let body = node.field("body");
  let calls = body.map_or_else(Vec::new, |b| _calls_of(node, &b, src, owner));

  Declaration {
    kind: if is_method {
      DeclarationKind::Method
    } else {
      DeclarationKind::Function
    },
    name,
    signature: sig,
    bases: Vec::new(),
    deprecated: false,
    attrs,
    docs,
    docs_inside: false,
    group: None,
    visibility: match vis {
      Vis::Inherited => _visibility(node, src),
      Vis::Owned => _visibility_or_private(node, src),
    },
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: node.range().start,
    end_byte: node.range().end,
    doc_start_byte: _doc_start(node),
    native_kind: None,
    modifiers: Vec::new(),
    children: Vec::new(),
    calls,
  }
}

// ---------------------------------------------------------------------------
// Call-site extraction
//
// Walks every descendant of a function body, emitting one `CallSite` per
// call/macro invocation. Nested items (`function_item`, `impl_item`, etc.)
// are named scopes of their own, so the walk stops at them; it goes through a
// closure, which is no declaration of its own, so the calls in
// `.map(|x| helper(x))` are the enclosing function's (#179).
// ---------------------------------------------------------------------------

fn _walk_calls_in_body<'a, D: Doc>(node: &Node<'a, D>, src: &[u8], out: &mut Vec<CallSite>) {
  _walk_calls(node, src, out, 0);
}

/// The standard macros whose arguments are ordinary Rust expressions. The
/// grammar leaves a macro's arguments as a flat token tree with no call nodes
/// in it, so for these the arguments are parsed again as an expression and
/// walked like any other code (#180): Rust tests call the code under test
/// inside `assert_eq!`, and a function used only inside `format!` would read as
/// unused. A project's own `macro_rules!`, `quote!` or `sqlx::query!` takes
/// input that need not be Rust expressions, and stays a call to the macro alone.
const EXPRESSION_MACROS: &[&str] = &[
  "assert",
  "assert_eq",
  "assert_ne",
  "dbg",
  "debug_assert",
  "debug_assert_eq",
  "debug_assert_ne",
  "eprint",
  "eprintln",
  "format",
  "format_args",
  "panic",
  "print",
  "println",
  "todo",
  "unimplemented",
  "unreachable",
  "vec",
  "write",
  "writeln",
];

/// How many of these macros deep their arguments are read inside one another's
/// (`format!("{}", vec![f()])`), each level one more parse.
const MACRO_DEPTH: usize = 8;

/// What reading macro arguments needs to know about the file being read.
struct MacroScope {
  /// The macros the file defines itself (`macro_rules! format`), whose names
  /// shadow the standard ones, so their arguments are not read.
  local: std::collections::HashSet<String>,
  /// When the file's argument parses, taken together, have had their time:
  /// one parse deadline for the file's size, however many macros it holds.
  deadline: std::time::Instant,
}

thread_local! {
  static MACRO_SCOPE: std::cell::RefCell<Option<MacroScope>> = const { std::cell::RefCell::new(None) };
}

/// The scope of one file's walk, which puts back the scope before it when
/// dropped.
struct MacroScopeGuard(Option<MacroScope>);

impl MacroScope {
  fn enter<'a, D: Doc>(root: &Node<'a, D>, source: &[u8]) -> MacroScopeGuard {
    let mut local = std::collections::HashSet::new();
    // Most files define no macro, and those skip the walk.
    if String::from_utf8_lossy(source).contains("macro_rules!") {
      crate::adapters::base::walk_preorder(root, |node| {
        if node.kind() == "macro_definition" {
          if let Some(name) = node.field("name") {
            local.insert(name.text().to_string());
          }
          return false;
        }
        true
      });
    }
    let scope = MacroScope {
      local,
      deadline: std::time::Instant::now() + crate::parse::deadline_for(source.len()),
    };
    MacroScopeGuard(MACRO_SCOPE.with(|s| s.borrow_mut().replace(scope)))
  }
}

impl Drop for MacroScopeGuard {
  fn drop(&mut self) {
    MACRO_SCOPE.with(|s| *s.borrow_mut() = self.0.take());
  }
}

/// How much of a macro's arguments are Rust expressions, if the macro is a
/// standard one: all of them, or for `matches!` the first alone, the rest
/// being a pattern. A macro reached through a path is standard only through
/// `std`, `core` or `alloc`, and always is through those. A bare name is not
/// when the file defines a macro of that name anywhere in it: the file's own
/// macro may be the one in scope, and a call left unread is the safer error
/// than one invented.
fn _expression_arguments(cs: &CallSite) -> Option<MacroArguments> {
  let standard = match cs.receiver.as_deref() {
    Some(path) => matches!(path.trim_start_matches("::"), "std" | "core" | "alloc"),
    None => !MACRO_SCOPE.with(|s| {
      s.borrow()
        .as_ref()
        .is_some_and(|s| s.local.contains(&cs.name))
    }),
  };
  if !standard {
    return None;
  }
  if cs.name == "matches" {
    Some(MacroArguments::First)
  } else if EXPRESSION_MACROS.contains(&cs.name.as_str()) {
    Some(MacroArguments::All)
  } else {
    None
  }
}

#[derive(Clone, Copy, PartialEq)]
enum MacroArguments {
  All,
  First,
}

/// [`_walk_calls_in_body`] at `depth` macros deep.
fn _walk_calls<'a, D: Doc>(node: &Node<'a, D>, src: &[u8], out: &mut Vec<CallSite>, depth: usize) {
  crate::adapters::base::walk_preorder(node, |node| {
    let kind = node.kind();
    let kind: &str = kind.as_ref();
    if matches!(
      kind,
      "function_item"
        | "impl_item"
        | "trait_item"
        | "struct_item"
        | "enum_item"
        | "mod_item"
        | "macro_definition"
    ) {
      // No part of this body's scope: `_calls_of` reads its functions.
      return false;
    }

    if kind == "call_expression" {
      if let Some(cs) = _call_site_from_call(node, src) {
        out.push(cs);
      }
    } else if kind == "struct_expression" {
      if let Some(cs) = _call_site_from_struct(node, src) {
        out.push(cs);
      }
    } else if kind == "macro_invocation" {
      if let Some(cs) = _call_site_from_macro(node, src) {
        let arguments = (depth < MACRO_DEPTH)
          .then(|| _expression_arguments(&cs))
          .flatten();
        out.push(cs);
        if let Some(arguments) = arguments {
          _calls_in_macro_arguments(node, arguments, out, depth + 1);
        }
      }
    }
    true
  });
}

/// The calls among the arguments of a standard expression macro, on the lines
/// they are written on.
///
/// The token tree is parsed as the value of a `let` in a function of its own,
/// opened on the tree's first line so a call's line in the parse is its line in
/// the file. Parentheses read as a tuple and brackets as an array, either form
/// of `vec!` included; braces read as a block, so they are swapped for
/// parentheses, one byte for one, and so are `matches!`'s brackets. For
/// `matches!` the whole list is parsed and only the tuple's first element
/// walked, past any comment before it: a comma in the tokens can belong to
/// a turbofish (`get::<A, B>(x)`), and a pattern after the scrutinee that does
/// not read as an expression (`Some(x) if x > 0`) leaves the first element
/// whole. A parse that gives up costs the arguments' calls and nothing else:
/// it is not taken for the file's own, and once the file's argument parses
/// have spent their shared deadline the rest are skipped.
fn _calls_in_macro_arguments<'a, D: Doc>(
  node: &Node<'a, D>,
  arguments: MacroArguments,
  out: &mut Vec<CallSite>,
  depth: usize,
) {
  use ast_grep_language::SupportLang;
  let Some(args) = node.children().find(|c| c.kind() == "token_tree") else {
    return;
  };
  let text = args.text().to_string();
  // Braces would read as a block. For `matches!` brackets would read as an
  // array, whose fallback walk would take in the pattern too; only `vec!`
  // needs its brackets, for `[x; n]`.
  let inside = |open, close| text.strip_prefix(open)?.strip_suffix(close);
  let inside = match arguments {
    MacroArguments::All => inside('{', '}'),
    MacroArguments::First => inside('{', '}').or_else(|| inside('[', ']')),
  };
  // Half-typed arguments have no end.
  let tokens = inside.map_or_else(|| text.clone(), |tokens| format!("({tokens})"));
  let snippet = format!("fn _f() {{ let _ = {tokens}; }}");
  let own = crate::parse::deadline_for(snippet.len());
  let limit = MACRO_SCOPE.with(|s| {
    s.borrow().as_ref().map_or(own, |s| {
      s.deadline
        .saturating_duration_since(std::time::Instant::now())
        .min(own)
    })
  });
  if limit.is_zero() {
    return;
  }
  let (grep, _) = crate::parse::gave_up_during(|| {
    crate::parse::ast_grep_within(SupportLang::Rust, &snippet, limit)
  });
  let Some(body) = grep.as_ref().and_then(|g| {
    g.root()
      .children()
      .find(|c| c.kind() == "function_item")
      .and_then(|f| f.field("body"))
  }) else {
    return;
  };
  let target = match arguments {
    MacroArguments::All => Some(body),
    MacroArguments::First => body
      .children()
      .find(|c| c.kind() == "let_declaration")
      .and_then(|l| l.field("value"))
      .and_then(|v| match v.kind().as_ref() {
        // The first element, past any comment before it.
        "tuple_expression" => v
          .children()
          .find(|c| c.is_named() && !c.kind().ends_with("comment")),
        _ => Some(v),
      }),
  };
  let Some(target) = target else {
    return;
  };
  let first_line = args.start_pos().line() as u32;
  let mut found = Vec::new();
  _walk_calls(&target, snippet.as_bytes(), &mut found, depth);
  for mut cs in found {
    cs.line += first_line;
    out.push(cs);
  }
}

fn _call_site_from_call<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<CallSite> {
  let func = node.field("function")?;
  let (name, receiver, kind) = _extract_callee_name(&func, src)?;
  Some(CallSite {
    name,
    receiver: crate::core::bounded_receiver(receiver),
    line: node.start_pos().line() as u32 + 1,
    kind,
    receiver_scope: ReceiverScope::None,
    imports: Vec::new(),
    arity: None,
    path_root: _path_root(&func, src),
    receiver_type: None,
    through_path: _through_path(&func),
    receiver_local: false,
    path_in_project: false,
  })
}

fn _call_site_from_struct<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<CallSite> {
  let name_node = node.field("name")?;
  let (name, receiver, _) = _extract_callee_name(&name_node, src)?;
  Some(CallSite {
    name,
    receiver: crate::core::bounded_receiver(receiver),
    line: node.start_pos().line() as u32 + 1,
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

fn _call_site_from_macro<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<CallSite> {
  let macro_name = node.field("macro")?;
  let (name, receiver, _) = _extract_callee_name(&macro_name, src)?;
  Some(CallSite {
    name,
    receiver: crate::core::bounded_receiver(receiver),
    line: node.start_pos().line() as u32 + 1,
    kind: CallKind::Macro,
    receiver_scope: ReceiverScope::None,
    imports: Vec::new(),
    arity: None,
    path_root: _path_root(&macro_name, src),
    receiver_type: None,
    through_path: _through_path(&macro_name),
    receiver_local: false,
    path_in_project: false,
  })
}

/// Whether a callee is written through a path (`T::parse`, `json::parse`,
/// `Vec::<u8>::new`), for `CallSite::through_path`.
fn _through_path<'a, D: Doc>(callee: &Node<'a, D>) -> bool {
  let callee = match callee.kind().as_ref() {
    "generic_function" => callee.field("function"),
    _ => Some(callee.clone()),
  };
  callee.is_some_and(|c| c.kind() == "scoped_identifier")
}

/// The first segment of the path a callee is written through, for
/// `CallSite::path_root`: `std` in `std::fs::read`, also written
/// `::std::fs::read`, and `Vec` in `Vec::<u8>::new`. `None` for a callee
/// that is no path, and for a path that starts at a keyword, at a raw
/// identifier (`r#type::f`) or at a qualified type (`<T as Trait>::f`). A generic parameter and an item the
/// function declares are ruled out by the function (`_local_type_names`).
fn _path_root<'a, D: Doc>(callee: &Node<'a, D>, src: &[u8]) -> Option<String> {
  let callee = match callee.kind().as_ref() {
    "generic_function" => callee.field("function")?,
    _ => callee.clone(),
  };
  if callee.kind() != "scoped_identifier" {
    return None;
  }
  // The first segment is the innermost `path` (`std` in `std::fs`, also
  // written `::std`), or the type of a generic one (`Vec` in
  // `Vec::<u8>`). Its text is the whole identifier, combining marks
  // included (`A` + U+0301).
  let mut head = callee.field("path")?;
  loop {
    head = match head.kind().as_ref() {
      "scoped_identifier" | "scoped_type_identifier" => match head.field("path") {
        Some(p) => p,
        None => head.field("name")?,
      },
      "generic_type" => head.field("type")?,
      "identifier" | "type_identifier" => break,
      _ => return None,
    };
  }
  let head = String::from_utf8_lossy(&src[head.range()]);
  // A raw identifier (`r#type`) is spelled `r#type` by an inline module
  // and `type` by a file module: neither can be checked, so the path is
  // decided as on main.
  if head.is_empty()
    || head.starts_with("r#")
    || matches!(head.as_ref(), "crate" | "self" | "super" | "Self")
  {
    return None;
  }
  Some(head.to_string())
}

/// The calls in the `body` of the function `node`, and those of the functions
/// that it declares, also in an `impl` in there. None of these is a declaration
/// of its own. They see no local of the function around them, and no `self`.
fn _calls_of<'a, D: Doc>(
  node: &Node<'a, D>,
  body: &Node<'a, D>,
  src: &[u8],
  owner: Option<&SelfScope<'a, D>>,
) -> Vec<CallSite> {
  let mut calls = _own_calls(node, body, src, owner);
  let mut bodies = vec![body.clone()];
  while let Some(body) = bodies.pop() {
    let nested = _functions_in(&body);
    let mut methods: HashMap<String, HashSet<String>> = HashMap::new();
    for f in &nested {
      if let (Some(ty), Some(name)) = (_self_type(f, src), field_text(f, "name")) {
        methods.entry(ty).or_default().insert(name);
      }
    }
    for f in nested {
      let Some(body) = f.field("body") else {
        continue;
      };
      let mut inner = _own_calls(&f, &body, src, None);
      let ty = _self_type(&f, src);
      if let Some((ty, methods)) = ty.as_ref().and_then(|ty| methods.get_key_value(ty)) {
        inner.retain_mut(|cs| _on_own_type(cs, ty, methods));
      }
      calls.append(&mut inner);
      bodies.push(body);
    }
  }
  calls.sort_by_key(|c| c.line);
  calls
}

/// The call `cs` in a method of `ty` in a body, where `self` and `Self` are not
/// those of the function around the body. Whether it is one to record: a call of
/// a method that the type has there itself stays within the body.
fn _on_own_type(cs: &mut CallSite, ty: &str, methods: &HashSet<String>) -> bool {
  let receiver = match cs.receiver.as_deref() {
    Some("self") => "(self)",
    Some("Self") => ty,
    None if cs.name == "Self" => {
      cs.name = ty.to_string();
      return true;
    }
    _ => return true,
  };
  cs.receiver = Some(receiver.to_string());
  !methods.contains(&cs.name)
}

/// The functions directly in `body`, also those of an `impl` or a `mod` there.
fn _functions_in<'a, D: Doc>(body: &Node<'a, D>) -> Vec<Node<'a, D>> {
  let mut out = Vec::new();
  crate::adapters::base::walk_preorder(body, |n| {
    let is_function = n.kind() == "function_item";
    out.extend(is_function.then(|| n.clone()));
    !is_function
  });
  out
}

fn _own_calls<'a, D: Doc>(
  node: &Node<'a, D>,
  body: &Node<'a, D>,
  src: &[u8],
  owner: Option<&SelfScope<'a, D>>,
) -> Vec<CallSite> {
  let mut calls = Vec::new();
  _walk_calls_in_body(body, src, &mut calls);
  _settle_path_roots(node, body, src, &mut calls);
  let local = _local_type_names(node, body, src);
  // A `use` in the body binds a name a type there may mean, which the
  // file's own `use`s do not say: such a type has none. So does a `use`
  // of an inline module around the function.
  let mut typed_local = local;
  typed_local.extend(_body_use_names(body, src));
  _mark_own_names(node, body, &typed_local, src, &mut calls);
  typed_local.extend(_inline_module_use_names(node, src));
  // No value of the function hides the struct that a literal builds.
  let is_literal = |cs: &CallSite| cs.kind == CallKind::Construct && cs.receiver.is_none();
  let rest = calls.iter_mut().filter(|cs| !is_literal(cs));
  _receiver_types(node, body, src, &typed_local, owner).fill(rest);
  let parameters = node.field("parameters");
  let names = parameters.iter().flat_map(|ps| ps.children());
  let given = names.filter_map(|p| p.field("pattern"));
  let given = given.flat_map(|p| _pattern_names(&p)).collect();
  super::base::mark_given(&mut calls, &given);
  calls
}

/// The path roots of a body's calls as the code around the body binds
/// them. A name the body declares rules its root out
/// (`_local_type_names`). A `use` in the inline module the body is in
/// (not the file's, which the resolver follows) binds the root to the
/// first segment of its path, followed on through the other such `use`s:
/// `C` after `use crate::Config as C;` in `mod client { … }` starts in the
/// project, so it has no root, and `F` after `use std::fs as F;` starts
/// at `std`. A root a `use` in a function body binds (this one's, or one
/// around it) is ruled out, so the call is decided as on main, and so is
/// one a `use` of a module around that inline module (the file's
/// included) binds: a `use` binds a name in its own module only.
fn _settle_path_roots<'a, D: Doc>(
  func: &Node<'a, D>,
  body: &Node<'a, D>,
  src: &[u8],
  calls: &mut [CallSite],
) {
  if calls.iter().all(|cs| cs.path_root.is_none()) {
    return;
  }
  let mut local = _local_type_names(func, body, src);
  crate::adapters::base::walk_preorder(body, |n| match n.kind().as_ref() {
    "use_declaration" => {
      if let Some(arg) = n.field("argument") {
        let mut bound = Vec::new();
        _expand_use_tree(&arg, src, &Vec::new(), 0, &mut bound);
        local.extend(bound.into_iter().map(|b| b.local));
      }
      false
    }
    "function_item" | "impl_item" | "trait_item" | "mod_item" => false,
    _ => true,
  });
  // The `use`s of the inline module the function is in, and the names the
  // modules around that one (the file included) bind: a `use` binds a
  // name in its own module only, so such a name may be an item of the
  // function's module, and the root is decided as on main. A `use
  // super::*;` brings the parent's names in, so the parent's `use`s bind
  // too, after the module's own and less the names its items shadow.
  let mut uses: Option<Vec<ImportBinding>> = None;
  let mut outer: Vec<String> = Vec::new();
  // The items of the modules the globs passed through, while each module
  // so far has `use super::*;`.
  let mut through: Option<Vec<String>> = None;
  let mut node = func.parent();
  while let Some(n) = node {
    // An `impl` or `trait` body holds no `use`.
    let module = match n.kind().as_ref() {
      "block" => {
        local.extend(_scope_uses_once(&n, src).into_iter().map(|b| b.local));
        false
      }
      "declaration_list" => n.parent().is_some_and(|p| p.kind() == "mod_item"),
      "source_file" => uses.is_some(),
      _ => false,
    };
    if module {
      let found = _scope_uses_once(&n, src);
      let first = uses.is_none();
      match (&mut uses, &through) {
        (None, _) => uses = Some(found),
        (Some(seen), Some(items)) => {
          let (shadowed, kept): (Vec<_>, Vec<_>) =
            found.into_iter().partition(|b| items.contains(&b.local));
          seen.extend(kept);
          outer.extend(shadowed.into_iter().map(|b| b.local));
        }
        (Some(_), None) => outer.extend(found.into_iter().map(|b| b.local)),
      }
      // The file has no parent module to glob.
      let glob = (n.kind() != "source_file")
        .then(|| _super_glob_items_once(&n, src))
        .flatten();
      through = match (first, through.take(), glob) {
        (true, _, glob) => glob,
        (false, Some(mut items), Some(more)) => {
          items.extend(more);
          Some(items)
        }
        _ => None,
      };
    }
    node = n.parent();
  }
  let uses = uses.unwrap_or_default();
  for cs in calls.iter_mut() {
    if cs.path_root.as_ref().is_some_and(|r| local.contains(r)) {
      cs.path_root = None;
    } else if !uses.is_empty() || !outer.is_empty() {
      let rooted = cs.path_root.is_some();
      let followed = crate::calls::resolve::path_root_through(cs.path_root.take(), |n| {
        uses.iter().find(|b| b.local == n)
      });
      // Followed into the project: no root, but still a path call.
      cs.path_in_project = rooted && !uses.is_empty() && followed.is_none();
      cs.path_root = followed.filter(|r| !outer.contains(r));
    }
  }
}

/// A type as written without its generics: `Opts` for `Opts` and
/// `Opts<u8>`, `crate::a::Opts` for `crate::a::Opts`, and for `Self` the
/// type of the `impl` around it (`self_ok`). The path stays, so the
/// resolver can tell `vendor::Opts` from the project's `Opts`. `None` for
/// any other form (`&Opts`, a tuple).
fn _type_name<'a, D: Doc>(ty: &Node<'a, D>, src: &[u8], self_ok: bool) -> Option<String> {
  match ty.kind().as_ref() {
    "type_identifier" | "self" if ty.text() == "Self" => {
      if !self_ok {
        return None;
      }
      let mut n = ty.parent();
      loop {
        let cur = n?;
        if cur.kind() == "impl_item" {
          return _type_name(&cur.field("type")?, src, false);
        }
        n = cur.parent();
      }
    }
    "type_identifier" => Some(String::from_utf8_lossy(&src[ty.range()]).to_string()),
    "scoped_type_identifier" => {
      let text = String::from_utf8_lossy(&src[ty.range()]);
      Some(text.chars().filter(|c| !c.is_whitespace()).collect())
    }
    "generic_type" => _type_name(&ty.field("type")?, src, false),
    _ => None,
  }
}

/// Bind each name in the arguments of the macro `mac` with no type over
/// its lines, when the arguments may bind a name: they hold `let`, `for`,
/// `match` or a closure's `|`.
fn _bind_macro_names<'a, D: Doc>(out: &mut super::base::ReceiverTypes, mac: &Node<'a, D>) {
  let mut names = Vec::new();
  let mut binds = false;
  for tree in mac.children().filter(|c| c.kind() == "token_tree") {
    crate::adapters::base::walk_preorder(&tree, |t| {
      match t.kind().as_ref() {
        "identifier" if _may_bind(&t.text()) => names.push(t.text().to_string()),
        "let" | "for" | "match" | "|" => binds = true,
        _ => {}
      }
      true
    });
  }
  if binds {
    for name in names {
      out.bind_in(mac, &name, None);
    }
  }
}

/// The types the syntax gives the names a function binds, for
/// `CallSite::receiver_type` (#277): its parameters, `self` (the type of
/// the `impl` or `trait` around it), each `let` with a type or a struct
/// literal (`T { .. }`), and `self.f`
/// for a field the struct beside the `impl` declares. Any other binding (a
/// closure parameter, a `for` or `match` pattern, a `let` of another
/// value) binds the name with no type.
fn _receiver_types<'a, D: Doc>(
  func: &Node<'a, D>,
  body: &Node<'a, D>,
  src: &[u8],
  local: &[String],
  owner: Option<&SelfScope<'a, D>>,
) -> super::base::ReceiverTypes {
  let mut out = super::base::ReceiverTypes::default();
  let ty = |t: &Node<'a, D>| _receiver_type_name(t, src, local);
  if let Some(params) = func.field("parameters") {
    for p in params.children() {
      match p.kind().as_ref() {
        "parameter" => {
          let t = p.field("type").and_then(|t| ty(&t));
          if let Some(pat) = p.field("pattern") {
            _bind_pattern(&mut out, &pat, t);
          }
        }
        "self_parameter" => {
          let t = match owner {
            Some(o) => o.self_type.clone(),
            None => _self_type(func, src),
          };
          out.bind("self", t);
        }
        _ => {}
      }
    }
  }
  crate::adapters::base::walk_preorder(body, |n| {
    match n.kind().as_ref() {
      // Named scopes of their own; see `_walk_calls`.
      "function_item" | "impl_item" | "trait_item" | "mod_item" => return false,
      "let_declaration" => {
        let t = match n.field("type") {
          Some(t) => ty(&t),
          // A struct literal (`T { .. }`). A call (`T::new(..)`) gives
          // none: its function may return any type.
          None => n
            .field("value")
            .filter(|v| v.kind() == "struct_expression")
            .and_then(|v| _receiver_type_name(&_struct_literal_type(v.field("name")?), src, local)),
        };
        if let Some(pat) = n.field("pattern") {
          _bind_pattern(&mut out, &pat, t);
        }
      }
      "closure_parameters" => {
        let closure = n.parent().unwrap_or_else(|| n.clone());
        crate::adapters::base::walk_preorder(n, |c| {
          if c.kind() == "identifier" && _may_bind(&c.text()) {
            out.bind_in(&closure, &c.text(), None);
          }
          !matches!(
            c.kind().as_ref(),
            "scoped_identifier" | "scoped_type_identifier" | "type_identifier"
          )
        });
      }
      "for_expression" | "match_arm" | "let_condition" => {
        if let Some(pat) = n.field("pattern") {
          _bind_pattern(&mut out, &pat, None);
        }
      }
      // A macro's arguments are read as code once more (`_macro_calls`),
      // and a binding there (`println!("{}", { let x = Bar {}; x.run() })`)
      // is not in this tree: when they hold one, each name in them has no
      // type over the macro's lines.
      "macro_invocation" => {
        _bind_macro_names(&mut out, n);
        return false;
      }
      _ => {}
    }
    true
  });
  // `self.f`: the struct of the `impl` around the function, in its module.
  match owner {
    Some(o) => {
      for (field, t) in &o.fields {
        let t = t.as_ref().and_then(|t| _receiver_type_name(t, src, local));
        out.bind(&format!("self.{field}"), t);
      }
    }
    None => {
      if let Some(ty) = _self_type(func, src) {
        if let Some(imp) = _impl_around(func) {
          for (field, t) in _struct_fields(&imp, &ty) {
            let t = t.and_then(|t| _receiver_type_name(&t, src, local));
            out.bind(&format!("self.{field}"), t);
          }
        }
      }
    }
  }
  out
}

/// The `impl` or trait a method sits in, read once for all its methods
/// rather than by walking up from each: a walk up from a method passes
/// its `impl`'s body, which costs a step per method before it.
struct SelfScope<'a, D: Doc> {
  /// The type `self` has (`_self_type`).
  self_type: Option<String>,
  /// The fields of the struct beside an `impl`, with their types as
  /// written (`_struct_fields`).
  fields: Vec<(String, Option<Node<'a, D>>)>,
}

impl<'a, D: Doc> SelfScope<'a, D> {
  fn of_impl(imp: &Node<'a, D>, src: &[u8]) -> Self {
    let self_type = imp.field("type").and_then(|t| _type_name(&t, src, false));
    let fields = self_type
      .as_deref()
      .map(|owner| _struct_fields(imp, owner))
      .unwrap_or_default();
    Self { self_type, fields }
  }
}

/// The `impl` around `func`, when no function or trait comes first.
fn _impl_around<'a, D: Doc>(func: &Node<'a, D>) -> Option<Node<'a, D>> {
  let mut imp = func.parent();
  while let Some(cur) = imp {
    match cur.kind().as_ref() {
      "impl_item" => return Some(cur),
      "function_item" | "trait_item" => return None,
      _ => imp = cur.parent(),
    }
  }
  None
}

/// Whether the identifier `name` in a pattern can be one that it binds. In capitals
/// it is a struct, a variant or a constant: `Err(Tax(n)) => Tax(n + 1)`.
fn _may_bind(name: &str) -> bool {
  !name.starts_with(char::is_uppercase)
}

/// Bind every name a pattern binds: `t` for a plain name, none for the
/// names of a destructuring pattern.
fn _bind_pattern<'a, D: Doc>(
  out: &mut super::base::ReceiverTypes,
  pat: &Node<'a, D>,
  t: Option<String>,
) {
  let plain = match pat.kind().as_ref() {
    "identifier" => Some(pat.clone()),
    "mut_pattern" | "ref_pattern" => pat.children().find(|c| c.kind() == "identifier"),
    _ => None,
  };
  if let Some(name) = plain {
    out.bind(&name.text(), t);
    return;
  }
  for name in _pattern_names(pat) {
    out.bind(&name, None);
  }
}

/// The names that the pattern `pat` binds: `a` and `b` of `(a, Foo { b, .. })`.
fn _pattern_names<'a, D: Doc>(pat: &Node<'a, D>) -> Vec<String> {
  let mut out = Vec::new();
  crate::adapters::base::walk_preorder(pat, |n| {
    let kind = n.kind();
    let is_name = matches!(kind.as_ref(), "identifier" | "shorthand_field_identifier");
    if is_name && _may_bind(&n.text()) {
      out.push(n.text().to_string());
    }
    // A path in a pattern (`Some(x)`, `Foo { a }`) names no binding.
    !matches!(
      kind.as_ref(),
      "scoped_identifier" | "scoped_type_identifier" | "type_identifier"
    )
  });
  out
}

/// The type `self` has in `func`: that of the `impl` around it, or the
/// trait around it.
fn _self_type<'a, D: Doc>(func: &Node<'a, D>, src: &[u8]) -> Option<String> {
  let mut n = func.parent();
  while let Some(cur) = n {
    match cur.kind().as_ref() {
      "impl_item" => return _type_name(&cur.field("type")?, src, false),
      "trait_item" => return Some(cur.field("name")?.text().to_string()),
      "function_item" => return None,
      _ => n = cur.parent(),
    }
  }
  None
}

/// The fields of the struct `owner` declares beside the `impl` `imp`, in
/// the same module, with their types as written. A struct of that name
/// in another module gives none: the `impl` is then for another type (one
/// a `use` brings in, or a path such as `other::Holder`).
fn _struct_fields<'a, D: Doc>(
  imp: &Node<'a, D>,
  owner: &str,
) -> Vec<(String, Option<Node<'a, D>>)> {
  #[cfg(test)]
  FIELD_SCANS.with(|w| w.set(w.get() + 1));
  let mut out = Vec::new();
  let Some(scope) = imp.parent() else {
    return out;
  };
  for n in scope.children() {
    if n.kind() != "struct_item" || n.field("name").is_none_or(|name| name.text() != owner) {
      continue;
    }
    if let Some(body) = n.field("body") {
      for f in body.children().filter(|c| c.kind() == "field_declaration") {
        if let Some(name) = f.field("name") {
          out.push((name.text().to_string(), f.field("type")));
        }
      }
    }
  }
  out
}

/// Wrappers that pass a method call on to the value they hold: a call on
/// one may reach either type, so it has no type here.
pub(crate) const RUST_WRAPPERS: &[&str] = &[
  "Arc",
  "Box",
  "Cow",
  "ManuallyDrop",
  "MutexGuard",
  "Pin",
  "Rc",
  "Ref",
  "RefMut",
  "RwLockReadGuard",
  "RwLockWriteGuard",
];

/// A receiver's type as a name, for `CallSite::receiver_type`: `Foo` for
/// `Foo`, `&Foo`, `&mut Foo`, `Foo<u8>`, `dyn Foo` and `impl Foo`, and the
/// path as written for `crate::a::Foo` and `std::io::Error`; `str` and `u8` for a primitive; `[]` for an array or a
/// slice. `None` for a generic parameter of the function (`local`), a
/// wrapper (`Box<Foo>`), and any other form.
/// The type a struct literal's name gives its value: the name itself, or
/// for an enum variant (`Expr::Call { .. }`, a capitalised segment before
/// the last) the enum.
fn _struct_literal_type<'a, D: Doc>(name: Node<'a, D>) -> Node<'a, D> {
  let variant_of = name.field("path").filter(|p| {
    let last = p.text().rsplit("::").next().unwrap_or("").to_string();
    last.chars().next().is_some_and(|c| c.is_ascii_uppercase()) && last != "Self"
  });
  variant_of.unwrap_or(name)
}

fn _receiver_type_name<'a, D: Doc>(
  ty: &Node<'a, D>,
  src: &[u8],
  local: &[String],
) -> Option<String> {
  // Peel the wrappers in a loop: a frame per `&` overflowed the stack
  // on deeply nested references (#161).
  let any = local.iter().any(|l| l == ANY_NAME);
  let mut ty = ty.clone();
  let mut generic = false;
  let name = loop {
    match ty.kind().as_ref() {
      "reference_type" => ty = ty.field("type")?,
      "dynamic_type" | "abstract_type" => {
        let t = ty.field("trait")?;
        ty = if t.kind() == "generic_type" {
          t.field("type")?
        } else {
          t
        };
      }
      "primitive_type" => return Some(ty.text().to_string()),
      "array_type" | "slice_type" => return Some("[]".to_string()),
      "generic_type" => {
        generic = true;
        ty = ty.field("type")?;
      }
      "type_identifier" if any || local.iter().any(|l| *l == ty.text()) => return None,
      "type_identifier" => break _type_name(&ty, src, true)?,
      // A path keeps its first name, which says whether the type is the
      // project's (`std::io::Error`, `crate::a::Foo`). One through a generic
      // parameter (`I::Item`) names
      // an associated type, which no declaration gives.
      "scoped_type_identifier" | "scoped_identifier" => {
        let text = ty.text().to_string();
        let head = text.split("::").next().unwrap_or_default();
        let fixed = matches!(head, "crate" | "self" | "super" | "Self");
        if (any && !fixed) || local.iter().any(|l| l == head) {
          return None;
        }
        break text;
      }
      "identifier" if any || local.iter().any(|l| *l == ty.text()) => return None,
      "identifier" => break ty.text().to_string(),
      _ => return None,
    }
  };
  // `Box<Foo>`: a wrapper passes calls on, so it has no type.
  let last = name.rsplit("::").next().unwrap_or(&name);
  (!(generic && RUST_WRAPPERS.contains(&last))).then_some(name)
}

/// The `use` bindings of a module body or a block, by its byte range.
type ScopeUses = std::collections::HashMap<(usize, usize), Vec<ImportBinding>>;

thread_local! {
  /// [`_scope_uses`] of each module and block of the file being parsed.
  /// Every function in a scope reads them, and a scan of the scope per
  /// function was quadratic in its size. `parse` empties it before and
  /// after each file.
  static SCOPE_USES: std::cell::RefCell<ScopeUses> = std::cell::RefCell::default();
  /// How many scopes [`_scope_uses`] scanned, which a test reads.
  #[cfg(test)]
  static SCOPE_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
  /// How many times the fields of the struct beside an `impl` were read,
  /// which a test reads.
  #[cfg(test)]
  static FIELD_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The items of a module body that has `use super::*;`, which shadow the
/// names the glob brings in; `None` without such a glob.
type SuperGlobs = std::collections::HashMap<(usize, usize), Option<Vec<String>>>;

/// The names of each inline module, by the byte range of its body.
type ModulesNames = std::collections::HashMap<(usize, usize), std::rc::Rc<ModuleNames>>;
type BodiesNames = std::collections::HashMap<(usize, usize), std::rc::Rc<BodyNames>>;

thread_local! {
  /// [`_super_glob_items`] of each module of the file being parsed, read
  /// once per module as [`SCOPE_USES`] is.
  static SUPER_GLOBS: std::cell::RefCell<SuperGlobs> = std::cell::RefCell::default();
  static MODULE_NAMES: std::cell::RefCell<ModulesNames> = std::cell::RefCell::default();
  /// [`BodyNames`] of each function body that another function is in, read
  /// once per body.
  static BODY_NAMES: std::cell::RefCell<BodiesNames> = std::cell::RefCell::default();
}

/// [`_super_glob_items`], scanned once per module of the file.
fn _super_glob_items_once<'a, D: Doc>(scope: &Node<'a, D>, src: &[u8]) -> Option<Vec<String>> {
  let range = scope.range();
  let id = (range.start, range.end);
  if let Some(found) = SUPER_GLOBS.with(|c| c.borrow().get(&id).cloned()) {
    return found;
  }
  let found = _super_glob_items(scope, src);
  SUPER_GLOBS.with(|c| c.borrow_mut().insert(id, found.clone()));
  found
}

/// The names the items directly in the module body `scope` declare, when
/// it has `use super::*;`, which brings in every name of the parent
/// module that no item of its own shadows. `None` without that glob.
fn _super_glob_items<'a, D: Doc>(scope: &Node<'a, D>, src: &[u8]) -> Option<Vec<String>> {
  let glob = scope.children().any(|c| {
    c.kind() == "use_declaration"
      && c.field("argument").is_some_and(|a| {
        a.kind() == "use_wildcard"
          && a
            .children()
            .next()
            .is_some_and(|p| p.kind() == "super" && &src[p.range()] == b"super")
      })
  });
  glob.then(|| _items(scope).into_iter().map(|(name, _)| name).collect())
}

/// The items directly in the module body `scope`, each with whether it is a
/// struct or a union.
fn _items<'a, D: Doc>(scope: &Node<'a, D>) -> Vec<(String, bool)> {
  scope
    .children()
    .filter(|c| {
      matches!(
        c.kind().as_ref(),
        "struct_item"
          | "enum_item"
          | "union_item"
          | "trait_item"
          | "type_item"
          | "mod_item"
          | "function_item"
          | "const_item"
          | "static_item"
      )
    })
    .filter_map(|c| {
      let is_struct = matches!(c.kind().as_ref(), "struct_item" | "union_item");
      Some((c.field("name")?.text().to_string(), is_struct))
    })
    .collect()
}

/// [`_scope_uses`], scanned once per scope of the file.
fn _scope_uses_once<'a, D: Doc>(scope: &Node<'a, D>, src: &[u8]) -> Vec<ImportBinding> {
  let range = scope.range();
  let id = (range.start, range.end);
  if let Some(found) = SCOPE_USES.with(|c| c.borrow().get(&id).cloned()) {
    return found;
  }
  let found = _scope_uses(scope, src);
  SCOPE_USES.with(|c| c.borrow_mut().insert(id, found.clone()));
  found
}

/// The names the `use` declarations directly in `scope` bind.
fn _scope_uses<'a, D: Doc>(scope: &Node<'a, D>, src: &[u8]) -> Vec<ImportBinding> {
  #[cfg(test)]
  SCOPE_SCANS.with(|w| w.set(w.get() + 1));
  let mut out = Vec::new();
  for c in scope.children() {
    if c.kind() == "use_declaration" {
      if let Some(arg) = c.field("argument") {
        _expand_use_tree(&arg, src, &Vec::new(), 0, &mut out);
      }
    }
  }
  out
}

/// The type names a function (or a `const` / `static` value) declares
/// for its own body: its generic parameters and those of the `impl` or
/// `trait` around it (`T` in `impl<T> Wrapper<T>`), and the items
/// declared inside the body (an `enum Step` in it). A path through one
/// (`T::default()`, `Step::Visit(n)`) may name a project type that no
/// declaration of the project gives, so the call is not taken for a call
/// outside the project. For a function in the body of another they are also
/// what that body declares or `use`s.
fn _local_type_names<'a, D: Doc>(
  func: &Node<'a, D>,
  body: &Node<'a, D>,
  src: &[u8],
) -> Vec<String> {
  let mut out = _body_types(body);
  let mut node = Some(func.clone());
  while let Some(n) = node {
    let around = n.field("body").filter(|_| n.kind() == "function_item");
    if let Some(around) = around.filter(|b| b.range() != body.range()) {
      out.extend(_body_names_once(&around, src).types.iter().cloned());
    }
    if matches!(
      n.kind().as_ref(),
      "function_item" | "impl_item" | "trait_item"
    ) {
      if let Some(params) = n.field("type_parameters") {
        for p in params.children() {
          let name = match p.kind().as_ref() {
            "type_identifier" => Some(p.clone()),
            "type_parameter" | "constrained_type_parameter" | "optional_type_parameter" => p
              .field("name")
              .or_else(|| p.field("left"))
              .or_else(|| p.children().find(|c| c.kind() == "type_identifier")),
            _ => None,
          };
          if let Some(name) = name {
            out.push(name.text().to_string());
          }
        }
      }
    }
    node = n.parent();
  }
  out
}

/// What a function body gives the functions in it: the types that it declares
/// or `use`s, and its functions.
struct BodyNames {
  types: Vec<String>,
  functions: HashSet<String>,
}

fn _body_names_once<'a, D: Doc>(body: &Node<'a, D>, src: &[u8]) -> std::rc::Rc<BodyNames> {
  let range = body.range();
  let id = (range.start, range.end);
  if let Some(found) = BODY_NAMES.with(|c| c.borrow().get(&id).cloned()) {
    return found;
  }
  let mut types = _body_types(body);
  types.extend(_body_use_names(body, src));
  let mut functions = HashSet::new();
  crate::adapters::base::walk_preorder(body, |n| {
    let kind = n.kind();
    let name = n.field("name").filter(|_| kind == "function_item");
    functions.extend(name.map(|n| n.text().to_string()));
    !matches!(
      kind.as_ref(),
      "function_item" | "impl_item" | "trait_item" | "mod_item"
    )
  });
  let found = std::rc::Rc::new(BodyNames { types, functions });
  BODY_NAMES.with(|c| c.borrow_mut().insert(id, found.clone()));
  found
}

/// The types that `body` declares. What an inner function declares is its own.
fn _body_types<'a, D: Doc>(body: &Node<'a, D>) -> Vec<String> {
  let mut out = Vec::new();
  crate::adapters::base::walk_preorder(body, |n| {
    if matches!(
      n.kind().as_ref(),
      "struct_item" | "enum_item" | "union_item" | "trait_item" | "type_item" | "mod_item"
    ) {
      out.extend(field_text(n, "name"));
    }
    n.kind() != "function_item"
  });
  out
}

/// The names the `use` declarations in a function body bind, also in a
/// block of it (`Path` of `use std::path::Path;`, `P` and `PathBuf` of
/// `use std::path::{Path as P, PathBuf};`), and [`ANY_NAME`] for a glob
/// (`use std::path::*;`), which may bind any name. The items inside the
/// body that have scopes of their own (a function, an `impl`, a `mod`) are
/// not read.
fn _body_use_names<'a, D: Doc>(body: &Node<'a, D>, src: &[u8]) -> Vec<String> {
  let mut bindings = Vec::new();
  let mut glob = false;
  crate::adapters::base::walk_preorder(body, |n| match n.kind().as_ref() {
    "function_item" | "impl_item" | "trait_item" | "mod_item" => false,
    "use_declaration" => {
      if let Some(arg) = n.field("argument") {
        let line = n.start_pos().line() as u32 + 1;
        _expand_use_tree(&arg, src, &Vec::new(), line, &mut bindings);
      }
      crate::adapters::base::walk_preorder(n, |m| {
        glob |= m.kind() == "use_wildcard";
        !glob
      });
      false
    }
    _ => true,
  });
  let mut names: Vec<String> = bindings.into_iter().map(|b| b.local).collect();
  if glob {
    names.push(ANY_NAME.to_string());
  }
  names
}

/// The names the `use`s of the inline modules around a function bind
/// (`Alias` of `use crate::Right as Alias;` in `mod inner { … }`). The
/// resolver reads the file's `use`s only, and a `use` binds a name in its
/// own module, so a type of such a name has none.
fn _inline_module_use_names<'a, D: Doc>(func: &Node<'a, D>, src: &[u8]) -> Vec<String> {
  let mut out = Vec::new();
  let mut node = func.parent();
  while let Some(n) = node {
    if n.kind() == "declaration_list" && n.parent().is_some_and(|p| p.kind() == "mod_item") {
      out.extend(_scope_uses_once(&n, src).into_iter().map(|b| b.local));
    }
    node = n.parent();
  }
  out
}

/// Notes on each call without a receiver whether its name is none of the
/// file's own module (`CallSite::receiver_local`): `own` are the types `body`
/// declares and the names it `use`s, its constants hide the name from a call,
/// and an inline module around `item` can hide the rest ([`_is_hidden`]).
/// `Self` is the type that the `impl` around `item` names. A call of a function
/// that `body` or one around it declares is none to record, as the graph does
/// not hold that function.
fn _mark_own_names<'a, D: Doc>(
  item: &Node<'a, D>,
  body: &Node<'a, D>,
  own: &[String],
  src: &[u8],
  calls: &mut Vec<CallSite>,
) {
  let (mut values, mut functions) = (Vec::new(), HashSet::new());
  // `use a::b::*;` may bind any name, and `use Color::*;` binds variants.
  let (mut any, mut variants) = (false, false);
  crate::adapters::base::walk_preorder(body, |n| {
    let kind = n.kind();
    let is_value = matches!(
      kind.as_ref(),
      "function_item" | "const_item" | "static_item"
    );
    let name = n.field("name").filter(|_| is_value);
    let name = name.map(|n| n.text().to_string());
    match kind == "function_item" {
      true => functions.extend(name),
      false => values.extend(name),
    }
    if kind == "use_wildcard" {
      let path = n.text();
      let of = path.trim_end_matches('*').trim_end_matches("::");
      let last = of.rsplit("::").next().unwrap_or_default();
      let is_enum = last.starts_with(char::is_uppercase);
      (any, variants) = (any || !is_enum, variants || is_enum);
    }
    // What an item holds is none of the body's.
    !is_value && !matches!(kind.as_ref(), "impl_item" | "trait_item" | "mod_item")
  });
  let mut around = item.ancestors();
  let owner = around
    .find(|a| a.kind() == "impl_item")
    .and_then(|i| i.field("type"));
  let owner = owner.map(|t| t.text().split('<').next().unwrap_or("").to_string());
  let around = item.ancestors().filter(|a| a.kind() == "function_item");
  let around = around.filter_map(|a| a.field("body"));
  let around: Vec<_> = around.map(|body| _body_names_once(&body, src)).collect();
  let is_inner = |name: &String| {
    functions.contains(name) || around.iter().any(|body| body.functions.contains(name))
  };
  let is_bare = |cs: &CallSite| cs.kind == CallKind::Call && cs.receiver.is_none();
  calls.retain(|cs| !is_bare(cs) || !is_inner(&cs.name));
  for cs in calls {
    let name = match (cs.name.as_str(), owner.as_deref()) {
      ("Self", Some(owner)) => owner,
      (name, _) => name,
    };
    // No function and no constant builds a struct literal.
    let is_call = cs.kind == CallKind::Call;
    let in_body = match cs.receiver.as_deref() {
      None => any || own.iter().any(|o| o == name) || is_call && values.contains(&cs.name),
      // `self::Tax(1)` starts at the module.
      Some("self") if cs.through_path => false,
      Some(_) => continue,
    };
    cs.receiver_local = in_body || _is_hidden(name, item, src);
    if variants && cs.receiver.is_none() {
      cs.receiver_scope = ReceiverScope::Implicit;
    }
  }
}

/// Whether `name`, written in `item`, is no struct of the file's that an
/// inline module around `item` holds or sees. Such a module sees the names of
/// those around it only through a `use`: of the name (`use super::Tax;`) or of
/// all of them (`use super::*;`).
fn _is_hidden<'a, D: Doc>(name: &str, item: &Node<'a, D>, src: &[u8]) -> bool {
  // The modules that `use super::super::Tax;` passes over.
  let mut over = 0;
  for n in item.ancestors() {
    if n.kind() != "declaration_list" || n.parent().is_none_or(|p| p.kind() != "mod_item") {
      continue;
    }
    let module = _module_names_once(&n, src);
    let is_struct = module.items.get(name).copied();
    if over > 0 {
      if is_struct == Some(true) {
        return true;
      }
      over -= 1;
      continue;
    }
    match (is_struct, module.uses.get(name)) {
      (Some(is_struct), _) => return !is_struct,
      (None, Some(None)) => return true,
      (None, Some(Some(up))) => over = up - 1,
      (None, None) if !module.all_around => return true,
      (None, None) => {}
    }
  }
  false
}

/// What the inline module with the body `scope` declares and brings in.
struct ModuleNames {
  /// Each item, and whether it is a struct, which a call or a literal builds.
  items: std::collections::HashMap<String, bool>,
  /// Each name a `use` binds, and how many modules further out the item of
  /// that name stands. `None` for one from elsewhere, or under another name.
  uses: std::collections::HashMap<String, Option<usize>>,
  /// `use super::*;`
  all_around: bool,
}

/// [`ModuleNames`], read once per module as [`SCOPE_USES`] is.
fn _module_names_once<'a, D: Doc>(scope: &Node<'a, D>, src: &[u8]) -> std::rc::Rc<ModuleNames> {
  let range = scope.range();
  let id = (range.start, range.end);
  if let Some(found) = MODULE_NAMES.with(|c| c.borrow().get(&id).cloned()) {
    return found;
  }
  let depth = scope.ancestors().filter(|a| a.kind() == "mod_item").count();
  // `use crate::Tax;` binds what the same line at the top of the file does.
  let root = scope.ancestors().last();
  let top = root.map_or_else(Vec::new, |root| _scope_uses_once(&root, src));
  let up = |b: &ImportBinding| {
    let same = |t: &ImportBinding| (&t.local, &t.module) == (&b.local, &b.module);
    if b.module.starts_with("crate::") && top.iter().any(same) {
      return Some(depth);
    }
    let before: Vec<&str> = b.module.rsplit("::").skip(1).collect();
    let around = before.iter().all(|s| *s == "super") && b.imported.as_ref() == Some(&b.local);
    (around && (1..=depth).contains(&before.len())).then_some(before.len())
  };
  let mut items = std::collections::HashMap::new();
  for (name, is_struct) in _items(scope) {
    *items.entry(name).or_insert(false) |= is_struct;
  }
  let uses = _scope_uses_once(scope, src);
  let found = std::rc::Rc::new(ModuleNames {
    items,
    uses: uses.iter().map(|b| (b.local.clone(), up(b))).collect(),
    all_around: _super_glob_items_once(scope, src).is_some(),
  });
  MODULE_NAMES.with(|c| c.borrow_mut().insert(id, found.clone()));
  found
}

/// In the names a function's types may not mean: a glob `use` in its body,
/// which may bind any name. Only a primitive, an array or slice, and a path
/// from `crate`, `self`, `super` or `Self` keep their type then.
const ANY_NAME: &str = "*";

fn _extract_callee_name<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
) -> Option<(String, Option<String>, CallKind)> {
  let kind = node.kind();
  let kind: &str = kind.as_ref();
  match kind {
    "identifier" => {
      let name = String::from_utf8_lossy(&src[node.range()]).to_string();
      Some((name, None, CallKind::Call))
    }
    "field_expression" => {
      // obj.method — `value` field is the receiver, `field` is the name
      let value = node.field("value")?;
      let field = node.field("field")?;
      let name = String::from_utf8_lossy(&src[field.range()]).to_string();
      let recv = String::from_utf8_lossy(&src[value.range()]).to_string();
      Some((name, Some(recv), CallKind::Call))
    }
    "scoped_identifier" => {
      // path::name() — last segment is the name, preceding path is the receiver.
      let path = node.field("path");
      let name_node = node.field("name")?;
      let name = String::from_utf8_lossy(&src[name_node.range()]).to_string();
      let recv = path.map(|p| String::from_utf8_lossy(&src[p.range()]).to_string());
      let kind = if name == "new" {
        CallKind::Construct
      } else if recv.as_deref() == Some("super") {
        CallKind::Super
      } else {
        CallKind::Call
      };
      Some((name, recv, kind))
    }
    "generic_function" => {
      // foo::<T>() — function field is the inner identifier or path.
      let func = node.field("function")?;
      _extract_callee_name(&func, src)
    }
    _ => {
      // Fall back to the last identifier-like token.
      let txt = String::from_utf8_lossy(&src[node.range()]).to_string();
      Some((txt, None, CallKind::Call))
    }
  }
}

// ---------------------------------------------------------------------------
// Import extraction
//
// Walks the file root for `use_declaration` nodes, expanding grouped uses
// (`use foo::{a, b as c}`) and renames into per-name `ImportBinding`s.
// ---------------------------------------------------------------------------

fn _walk_imports<'a, D: Doc>(node: &Node<'a, D>, src: &[u8], out: &mut Vec<ImportBinding>) {
  for child in node.children() {
    let kind = child.kind();
    let kind: &str = kind.as_ref();
    if kind == "use_declaration" {
      if let Some(arg) = child.field("argument") {
        let line = child.start_pos().line() as u32 + 1;
        _expand_use_tree(&arg, src, &Vec::new(), line, out);
      }
    }
    // `extern crate self as facade;` binds `facade` to the crate as
    // `use … as` binds a name, and `extern crate serde as s;` binds `s` to
    // `serde`: the module is the crate's name, or `self`.
    if kind == "extern_crate_declaration" {
      let name = child
        .field("name")
        .or_else(|| child.children().find(|c| c.kind() == "self"));
      if let (Some(name), Some(alias)) = (name, child.field("alias")) {
        let name = String::from_utf8_lossy(&src[name.range()]).to_string();
        out.push(ImportBinding {
          local: String::from_utf8_lossy(&src[alias.range()]).to_string(),
          module: name.clone(),
          imported: Some(name),
          line: child.start_pos().line() as u32 + 1,
          whole_module: false,
          require: false,
        });
      }
    }
  }
}

/// The `use` bindings below the top of the file: in a function body, an
/// inline `mod` or any other block. `_walk_imports` reads the top only.
fn _walk_inner_imports<'a, D: Doc>(root: &Node<'a, D>, src: &[u8], out: &mut Vec<ImportBinding>) {
  crate::adapters::base::walk_preorder(root, |n| {
    if n.kind() != "use_declaration" {
      return true;
    }
    let top = n.parent().is_some_and(|p| p.range() == root.range());
    if let Some(arg) = n.field("argument").filter(|_| !top) {
      let line = n.start_pos().line() as u32 + 1;
      _expand_use_tree(&arg, src, &Vec::new(), line, out);
    }
    false
  });
}

fn _expand_use_tree<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  prefix: &Vec<String>,
  line: u32,
  out: &mut Vec<ImportBinding>,
) {
  let kind = node.kind();
  let kind: &str = kind.as_ref();
  match kind {
    // `a::b::{self}` binds the module `b` itself, under its own name.
    "self" if !prefix.is_empty() => {
      let name = prefix.last().cloned().unwrap_or_default();
      out.push(ImportBinding {
        imported: Some(name.clone()),
        local: name,
        module: prefix.join("::"),
        line,
        whole_module: true,
        require: false,
      });
    }
    "identifier" | "self" | "super" | "crate" => {
      let name = String::from_utf8_lossy(&src[node.range()]).to_string();
      let mut full = prefix.clone();
      full.push(name.clone());
      out.push(ImportBinding {
        imported: Some(name.clone()),
        local: name,
        module: full.join("::"),
        line,
        whole_module: false,
        require: false,
      });
    }
    "scoped_identifier" => {
      // path = nested scoped_identifier or identifier; name = trailing identifier
      let mut full = prefix.clone();
      if let Some(path) = node.field("path") {
        _collect_scope_segments(&path, src, &mut full);
      }
      if let Some(name_node) = node.field("name") {
        let local = String::from_utf8_lossy(&src[name_node.range()]).to_string();
        full.push(local.clone());
        out.push(ImportBinding {
          imported: Some(local.clone()),
          local,
          module: full.join("::"),
          line,
          whole_module: false,
          require: false,
        });
      }
    }
    "use_as_clause" => {
      // path AS alias
      let path = node.field("path");
      let alias = node.field("alias");
      let mut full = prefix.clone();
      if let Some(path) = path {
        let mut segs: Vec<String> = Vec::new();
        _collect_scope_segments(&path, src, &mut segs);
        full.extend(segs);
      }
      // `a::b::{self as c}` binds the module `b` as `c`.
      let whole_module = full.len() > 1 && full.last().is_some_and(|s| s == "self");
      if whole_module {
        full.pop();
      }
      let module = full.join("::");
      let imported = full.last().cloned();
      let local = alias
        .map(|a| String::from_utf8_lossy(&src[a.range()]).to_string())
        .unwrap_or_else(|| full.last().cloned().unwrap_or_default());
      out.push(ImportBinding {
        local,
        module,
        imported,
        line,
        whole_module,
        require: false,
      });
    }
    "use_list" => {
      for child in node.children() {
        let ck = child.kind();
        let ck: &str = ck.as_ref();
        if matches!(ck, "{" | "}" | ",") {
          continue;
        }
        _expand_use_tree(&child, src, prefix, line, out);
      }
    }
    // `a::b::{x}`: the path is a prefix, not a name the list imports, so
    // only the list is expanded. Expanding every child also bound `b`, to
    // `a::b::a::b`, which replaced a real import of `b` (#136).
    "scoped_use_list" | "scoped_use_tree" => {
      let mut new_prefix = prefix.clone();
      if let Some(path) = node.field("path") {
        _collect_scope_segments(&path, src, &mut new_prefix);
      }
      if let Some(list) = node.field("list") {
        _expand_use_tree(&list, src, &new_prefix, line, out);
      }
    }
    "use_wildcard" => { /* `use foo::*` — no specific binding to record */ }
    _ => {
      // Recurse into any remaining structures we don't recognize so we
      // don't silently drop bindings on grammar shape changes.
      for child in node.children() {
        _expand_use_tree(&child, src, prefix, line, out);
      }
    }
  }
}

fn _collect_scope_segments<'a, D: Doc>(node: &Node<'a, D>, src: &[u8], out: &mut Vec<String>) {
  let kind = node.kind();
  let kind: &str = kind.as_ref();
  match kind {
    "identifier" | "self" | "super" | "crate" => {
      out.push(String::from_utf8_lossy(&src[node.range()]).to_string());
    }
    "scoped_identifier" => {
      if let Some(path) = node.field("path") {
        _collect_scope_segments(&path, src, out);
      }
      if let Some(name) = node.field("name") {
        out.push(String::from_utf8_lossy(&src[name.range()]).to_string());
      }
    }
    _ => {
      // Unknown; bail with raw text as fallback so resolution at least sees something.
      out.push(String::from_utf8_lossy(&src[node.range()]).to_string());
    }
  }
}

fn _mod_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Declaration {
  let name = field_text(node, "name").unwrap_or_else(|| "?".to_string());

  let mut attrs = Vec::new();
  let mut docs = Vec::new();
  _extract_attrs_and_docs(node, src, &mut attrs, &mut docs);

  let mut children = Vec::new();
  if let Some(body) = node.field("body") {
    _walk_mod(&body, src, &mut children);
  }

  let sig_end = node
    .field("body")
    .map(|b| b.range().start)
    .unwrap_or(node.range().end);
  let sig = collapse_ws(&without_comments(node, node.range().start..sig_end, src))
    .trim_end_matches(&[' ', '{', ';'][..])
    .to_string();

  Declaration {
    kind: DeclarationKind::Namespace,
    name: name.clone(),
    signature: sig,
    bases: Vec::new(),
    deprecated: false,
    attrs,
    docs,
    docs_inside: false,
    group: None,
    visibility: _visibility_or_private(node, src),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: node.range().start,
    end_byte: node.range().end,
    doc_start_byte: _doc_start(node),
    native_kind: None,
    modifiers: Vec::new(),
    children,
    calls: Vec::new(),
  }
}

fn _macro_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Declaration {
  let name = field_text(node, "name").unwrap_or_else(|| "?".to_string());

  let mut attrs = Vec::new();
  let mut docs = Vec::new();
  _extract_attrs_and_docs(node, src, &mut attrs, &mut docs);

  let visibility = if attrs.iter().any(|a| a.contains("macro_export")) {
    "pub".to_string()
  } else {
    // Not exported: reachable only inside the crate — private for
    // the same reason a bare `fn` is.
    "private".to_string()
  };

  let sig = format!("macro_rules! {}", name);

  Declaration {
    kind: DeclarationKind::Delegate,
    name,
    signature: sig,
    bases: Vec::new(),
    deprecated: false,
    attrs,
    docs,
    docs_inside: false,
    group: None,
    visibility,
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: node.range().start,
    end_byte: node.range().end,
    doc_start_byte: _doc_start(node),
    native_kind: None,
    modifiers: Vec::new(),
    children: Vec::new(),
    calls: Vec::new(),
  }
}

/// `extern "C" { fn foo(...); static BAR: T; }` — surface the FFI block
/// as a Namespace named after the ABI string, with each foreign item as
/// a child function/field.
fn _foreign_mod_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Declaration {
  // `extern_modifier` is the `extern "C"` (or `extern "system"`, …) prefix.
  let abi = node
    .children()
    .find(|c| c.kind() == "extern_modifier")
    .map(|n| collapse_ws(&n.text()))
    .unwrap_or_else(|| "extern".to_string());

  let mut attrs = Vec::new();
  let mut docs = Vec::new();
  _extract_attrs_and_docs(node, src, &mut attrs, &mut docs);

  let mut children = Vec::new();
  // The body is a `declaration_list` direct child of `foreign_mod_item`.
  for body in node.children().filter(|c| c.kind() == "declaration_list") {
    for item in body.children() {
      match item.kind().as_ref() {
        "function_signature_item" => {
          children.push(_function_to_decl(&item, src, false, Vis::Owned, None));
        }
        "static_item" => {
          if let Some(d) = _const_or_static_to_field(&item, src, Vis::Owned) {
            children.push(d);
          }
        }
        _ => {}
      }
    }
  }

  Declaration {
    kind: DeclarationKind::Namespace,
    name: abi.clone(),
    signature: abi,
    bases: Vec::new(),
    deprecated: false,
    attrs,
    docs,
    docs_inside: false,
    group: None,
    visibility: _visibility(node, src),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: node.range().start,
    end_byte: node.range().end,
    doc_start_byte: _doc_start(node),
    native_kind: None,
    modifiers: Vec::new(),
    children,
    calls: Vec::new(),
  }
}

fn _associated_type_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  let name = field_text(node, "name")?;
  let mut attrs = Vec::new();
  let mut docs = Vec::new();
  _extract_attrs_and_docs(node, src, &mut attrs, &mut docs);

  let sig = collapse_ws(&without_comments(node, node.range(), src))
    .trim_end_matches(';')
    .to_string();

  Some(Declaration {
    kind: DeclarationKind::Field,
    name,
    signature: sig,
    bases: Vec::new(),
    deprecated: false,
    attrs,
    docs,
    docs_inside: false,
    group: None,
    visibility: _visibility(node, src),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: node.range().start,
    end_byte: node.range().end,
    doc_start_byte: _doc_start(node),
    native_kind: None,
    modifiers: Vec::new(),
    children: Vec::new(),
    calls: Vec::new(),
  })
}

fn _const_or_static_to_field<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  vis: Vis,
) -> Option<Declaration> {
  let name = field_text(node, "name")?;
  // `const _: () = assert!(…);` is a compile-time check, not something a
  // caller can name.
  if name == "_" {
    return None;
  }
  let mut attrs = Vec::new();
  let mut docs = Vec::new();
  _extract_attrs_and_docs(node, src, &mut attrs, &mut docs);

  let sig = collapse_ws(&without_comments(node, node.range(), src))
    .trim_end_matches(';')
    .to_string();
  // The value of a `const` or `static` is a constant expression the
  // compiler evaluates, a `const fn` call included: its calls are the
  // item's (#181).
  // A block in the value declares its own items, as a function body does
  // (`_local_type_names`).
  let mut calls = Vec::new();
  if let Some(value) = node.field("value") {
    _walk_calls_in_body(&value, src, &mut calls);
    _settle_path_roots(node, &value, src, &mut calls);
    let mut own = _local_type_names(node, &value, src);
    own.extend(_body_use_names(&value, src));
    _mark_own_names(node, &value, &own, src, &mut calls);
  }

  Some(Declaration {
    kind: DeclarationKind::Field,
    name,
    signature: sig,
    bases: Vec::new(),
    deprecated: false,
    attrs,
    docs,
    docs_inside: false,
    group: None,
    visibility: match vis {
      Vis::Inherited => _visibility(node, src),
      Vis::Owned => _visibility_or_private(node, src),
    },
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: node.range().start,
    end_byte: node.range().end,
    doc_start_byte: _doc_start(node),
    native_kind: None,
    modifiers: Vec::new(),
    children: Vec::new(),
    calls,
  })
}

/// A module-level `type` alias, as a delegate: the kind the Go, Kotlin and
/// Scala adapters give theirs, and one `digest` keeps, since an alias such
/// as `pub type Result<T> = …` is part of a module's API (#143).
fn _type_item_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  let mut d = _const_or_static_to_field(node, src, Vis::Owned)?;
  d.kind = DeclarationKind::Delegate;
  Some(d)
}

fn _field_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<Declaration> {
  let name = field_text(node, "name")?;
  let mut attrs = Vec::new();
  let mut docs = Vec::new();
  _extract_attrs_and_docs(node, src, &mut attrs, &mut docs);

  let sig = collapse_ws(&without_comments(node, node.range(), src))
    .trim_end_matches(',')
    .to_string();

  Some(Declaration {
    kind: DeclarationKind::Field,
    name,
    signature: sig,
    bases: Vec::new(),
    deprecated: false,
    attrs,
    docs,
    docs_inside: false,
    group: None,
    visibility: _visibility_or_private(node, src),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: node.range().start,
    end_byte: node.range().end,
    doc_start_byte: _doc_start(node),
    native_kind: None,
    modifiers: Vec::new(),
    children: Vec::new(),
    calls: Vec::new(),
  })
}

/// Tuple-struct positional field. Tree-sitter doesn't wrap these in
/// `field_declaration` nodes — `pub struct Pair(pub u8, i32)` parses as
/// alternating `visibility_modifier` + type nodes. Caller hands us the
/// type node, the running visibility, and any preceding attrs.
fn _positional_field_to_decl<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  idx: usize,
  visibility: String,
  attrs: Vec<String>,
) -> Declaration {
  let type_text = collapse_ws(&without_comments(node, node.range(), src));
  // Prefix the index so the outline renderer (which renders fields by
  // signature, not name) shows `0: pub u8` instead of just `pub u8`.
  let sig = if !visibility.is_empty() {
    format!("{}: {} {}", idx, visibility, type_text)
  } else {
    format!("{}: {}", idx, type_text)
  };

  Declaration {
    kind: DeclarationKind::Field,
    name: idx.to_string(),
    signature: sig,
    bases: Vec::new(),
    deprecated: false,
    attrs,
    docs: Vec::new(),
    docs_inside: false,
    group: None,
    // A positional field with no tracked modifier is module-private,
    // same rule as named fields (`pub(self)` included).
    visibility: _normalize_private(visibility),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: node.range().start,
    end_byte: node.range().end,
    doc_start_byte: node.range().start,
    native_kind: None,
    modifiers: Vec::new(),
    children: Vec::new(),
    calls: Vec::new(),
  }
}

fn _extract_attrs_and_docs<'a, D: Doc>(
  node: &Node<'a, D>,
  _src: &[u8],
  attrs: &mut Vec<String>,
  docs: &mut Vec<String>,
) {
  let mut nodes = Vec::new();
  walk_back(node, _is_comment_or_attribute, |prev| {
    nodes.push(prev.clone());
    true
  });
  nodes.reverse();
  for n in nodes {
    if n.kind() == "attribute_item" {
      attrs.push(collapse_ws(&n.text()));
    } else {
      let t = n.text().into_owned();
      if t.starts_with("///") || t.starts_with("/**") {
        docs.push(t);
      }
    }
  }
}

fn _doc_start<'a, D: Doc>(node: &Node<'a, D>) -> usize {
  let mut start = node.range().start;
  walk_back(node, _is_comment_or_attribute, |prev| {
    start = prev.range().start;
    true
  });
  start
}

/// What may stand between a Rust item and its doc comment, or be one.
fn _is_comment_or_attribute(kind: &str) -> bool {
  matches!(kind, "line_comment" | "block_comment" | "attribute_item")
}

/// The explicit modifier text (`pub`, `pub(crate)`, …) or `""` when the
/// item carries none. Use directly only where a missing modifier means
/// *inherited* reach (trait members, trait-impl methods, container nodes);
/// module-scope items go through `_visibility_or_private`.
fn _visibility<'a, D: Doc>(node: &Node<'a, D>, _src: &[u8]) -> String {
  for c in node.children() {
    if c.kind() == "visibility_modifier" {
      return collapse_ws(&c.text());
    }
  }
  String::new()
}

/// Visibility for items where a missing modifier means module-private:
/// module-scope items, inherent-impl members, struct fields. Emitting the
/// canonical `"private"` is what lets `--no-private` (and the digest
/// preset's public-only view) work for Rust — every renderer filters on
/// that exact string.
///
/// `pub(self)` grants no reach beyond the module — it *is* `private` and
/// normalizes to it. Wider restricted forms (`pub(crate)`, `pub(super)`,
/// `pub(in path)`) stay as written: they are the moral equivalent of C#
/// `internal` / Java package-private, which the public-only view has
/// never hidden.
/// The one rule for "no modifier means private": absent or `pub(self)` /
/// `pub(in self)` visibility normalizes to `"private"`; anything else keeps
/// its text. Shared by node-level lookups and pre-extracted modifier
/// strings (tuple-struct positional fields) so the rule cannot fork.
fn _normalize_private(v: String) -> String {
  if v.is_empty() || _is_pub_self(&v) {
    "private".to_string()
  } else {
    v
  }
}

fn _visibility_or_private<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> String {
  _normalize_private(_visibility(node, src))
}

/// How a builder should read a missing `pub` on an item — call sites name
/// the semantics instead of passing a bare bool (the "boolean trap"):
/// `_function_to_decl(&item, src, true, Vis::Inherited)`.
#[derive(Clone, Copy, PartialEq)]
enum Vis {
  /// Module scope / inherent impls / fields: no modifier means private.
  Owned,
  /// Trait declarations and trait impls: members cannot carry a modifier
  /// and take the enclosing trait's reach — visibility stays `""`.
  Inherited,
}

/// `pub(self)` / `pub(in self)`, whitespace-insensitively.
fn _is_pub_self(v: &str) -> bool {
  let collapsed: String = v.chars().filter(|c| !c.is_whitespace()).collect();
  collapsed == "pub(self)" || collapsed == "pub(inself)"
}

#[cfg(test)]
mod tests {
  use super::_walk_imports;
  use ast_grep_language::SupportLang;

  /// `(local, module, imported, whole_module)` of each binding in `src`.
  fn bindings(src: &str) -> Vec<(String, String, Option<String>, bool)> {
    let ast = crate::parse::ast_grep(SupportLang::Rust, src).unwrap();
    let mut out = Vec::new();
    _walk_imports(&ast.root(), src.as_bytes(), &mut out);
    out
      .into_iter()
      .map(|b| (b.local, b.module, b.imported, b.whole_module))
      .collect()
  }

  #[test]
  fn self_in_a_use_list_binds_the_module() {
    let got =
      bindings("use crate::calls::resolve::{self, Resolved};\nuse crate::a::b::{self as c};\n");
    let want =
      |l: &str, m: &str, i: &str, w: bool| (l.to_string(), m.to_string(), Some(i.to_string()), w);
    assert_eq!(
      got,
      [
        want("resolve", "crate::calls::resolve", "resolve", true),
        want(
          "Resolved",
          "crate::calls::resolve::Resolved",
          "Resolved",
          false
        ),
        want("c", "crate::a::b", "b", true),
      ]
    );
  }

  #[test]
  fn a_module_s_uses_are_read_once_for_all_its_functions() {
    // Each function's path roots read the `use`s of its module and of the
    // modules around it.
    // A scan of the module per function was quadratic in its size.
    let mut src = String::from("pub struct B;\nmod inner {\n    use crate::B as C;\n");
    for i in 0..30 {
      src.push_str(&format!(
        "    pub fn f{i}() {{\n        C::new();\n    }}\n"
      ));
    }
    src.push_str("}\n");
    super::SCOPE_SCANS.with(|w| w.set(0));
    let parsed = crate::main_helpers::parse_source(std::path::Path::new("big.rs"), src).unwrap();
    assert_eq!(parsed.declarations[1].children.len(), 30);
    // One scan each for `inner` and for the file around it.
    assert_eq!(super::SCOPE_SCANS.with(|w| w.get()), 2);
  }

  #[test]
  fn an_impl_s_struct_fields_are_read_once_for_all_its_methods() {
    // Each method's `self.f` reads the fields of the struct beside its
    // `impl`. A scan per method walked up from it each time, which was
    // quadratic in the size of the `impl`.
    let mut src = String::from(
      "pub struct B;\nimpl B { pub fn work(&self) {} }\npub struct A { pub f: B }\nimpl A {\n",
    );
    for i in 0..30 {
      src.push_str(&format!("    pub fn m{i}(&self) {{ self.f.work(); }}\n"));
    }
    src.push_str("}\n");
    super::FIELD_SCANS.with(|w| w.set(0));
    let parsed = crate::main_helpers::parse_source(std::path::Path::new("big.rs"), src).unwrap();
    let methods: Vec<_> = parsed
      .declarations
      .iter()
      .flat_map(|d| &d.children)
      .filter(|m| m.name.starts_with('m'))
      .collect();
    assert_eq!(methods.len(), 30);
    assert!(methods
      .iter()
      .all(|m| m.calls[0].receiver_type.as_deref() == Some("B")));
    // Once for each of the two `impl`s.
    assert_eq!(super::FIELD_SCANS.with(|w| w.get()), 2);
  }
}
