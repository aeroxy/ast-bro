use crate::adapters::base::children_through_conditionals;
use crate::type_reference::TypeReference;
use ast_grep_core::{Doc, Node};
use std::collections::HashSet;

#[derive(Debug, Default)]
pub(crate) struct ScopeBindings {
  pub(crate) aliases: Vec<Alias>,
  pub(crate) using_directives: Vec<UsingDirective>,
  pub(crate) transparent_namespaces: Vec<TransparentNamespace>,
  pub(crate) forward_declarations: HashSet<usize>,
  pub(crate) unconditional_declarations: HashSet<usize>,
  pub(crate) local_includes: Vec<LocalInclude>,
}

#[derive(Debug)]
pub(crate) struct LocalInclude {
  pub(crate) path: String,
  pub(crate) byte: usize,
  pub(crate) angled: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct UsingDirective {
  pub(crate) scope: String,
  pub(crate) target: TypeReference,
  pub(crate) rooted: bool,
  pub(crate) declared_at: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct TransparentNamespace {
  pub(crate) parent: String,
  pub(crate) child: String,
  pub(crate) unnamed: bool,
  pub(crate) declared_at: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct Alias {
  pub(crate) scope: String,
  pub(crate) name: String,
  pub(crate) target: TypeReference,
  pub(crate) rooted: bool,
  pub(crate) declared_at: usize,
}

pub(crate) fn extract<'a, D: Doc>(root: &Node<'a, D>) -> ScopeBindings {
  let mut bindings = ScopeBindings::default();
  let guard = file_include_guard(root);
  collect(
    root,
    &mut Vec::new(),
    false,
    None,
    guard.as_ref(),
    &mut bindings,
  );
  bindings
}

fn is_guard_ignorable<D: Doc>(node: &Node<'_, D>) -> bool {
  node.kind() == "comment"
    || node.kind() == "preproc_call"
    || node.text().trim_start().starts_with("#pragma")
}

/// Detect a classic whole-file `#ifndef GUARD\n#define GUARD\n...\n#endif`
/// (or `#if !defined(GUARD)\n#define GUARD\n...\n#endif`) include guard so its
/// body is treated as file scope rather than conditional code.
fn file_include_guard<'a, D: Doc>(root: &Node<'a, D>) -> Option<std::ops::Range<usize>> {
  let mut top = root
    .children()
    .filter(|c| c.is_named() && !is_guard_ignorable(c));
  let only = top.next()?;
  if top.next().is_some() {
    return None;
  }
  let kind = only.kind();
  let guard_name = if kind == "preproc_ifdef" {
    if !only
      .text()
      .trim_start()
      .strip_prefix('#')
      .is_some_and(|rest| rest.trim_start().starts_with("ifndef"))
    {
      return None;
    }
    only.field("name")?.text().into_owned()
  } else if kind == "preproc_if" {
    let cond = only.field("condition")?.text().into_owned();
    parse_not_defined_guard(&cond)?
  } else {
    return None;
  };
  let mut body_children = only
    .children()
    .filter(|c| c.is_named() && !is_guard_ignorable(c));
  let has_alt = only.children().any(|c| {
    matches!(
      c.kind().as_ref(),
      "preproc_else" | "preproc_elif" | "preproc_elifdef"
    )
  });
  if has_alt {
    return None;
  }
  // Skip the condition/name child and check that the first body item defines `guard_name`.
  let cond_range = only
    .field("name")
    .or_else(|| only.field("condition"))
    .map(|n| n.range());
  let first_stmt = body_children.find(|c| Some(c.range()) != cond_range)?;
  if first_stmt.kind() == "preproc_def"
    && first_stmt
      .field("name")
      .is_some_and(|n| n.text() == guard_name)
  {
    Some(only.range())
  } else {
    None
  }
}

fn parse_not_defined_guard(cond: &str) -> Option<String> {
  let rest = cond.trim().strip_prefix('!')?.trim_start();
  let rest = rest.strip_prefix("defined")?.trim_start();
  let name = if let Some(inner) = rest.strip_prefix('(') {
    inner.strip_suffix(')')?.trim()
  } else {
    rest.trim()
  };
  (!name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
    .then(|| name.to_owned())
}

fn collect<'a, D: Doc>(
  node: &Node<'a, D>,
  scope: &mut Vec<String>,
  in_class: bool,
  outer_template_start: Option<usize>,
  guard: Option<&std::ops::Range<usize>>,
  bindings: &mut ScopeBindings,
) {
  match node.kind().as_ref() {
    "preproc_include"
      if node.parent().is_some_and(|parent| {
        parent.kind() == "translation_unit" || guard == Some(&parent.range())
      }) =>
    {
      if let Some(path_node) = node.field("path") {
        if let Some(path) = super::cpp_quoted_include_path(&path_node) {
          bindings.local_includes.push(LocalInclude {
            path,
            byte: node.range().start,
            angled: false,
          });
        } else if let Some(path) = cpp_angled_include_path(&path_node) {
          bindings.local_includes.push(LocalInclude {
            path,
            byte: node.range().start,
            angled: true,
          });
        }
      }
    }
    "translation_unit" | "declaration_list" | "field_declaration_list" => {
      for child in children_through_conditionals(node) {
        collect(&child, scope, in_class, None, guard, bindings);
      }
    }
    "namespace_definition"
    | "class_specifier"
    | "struct_specifier"
    | "union_specifier"
    | "enum_specifier" => {
      let is_ns = node.kind() == "namespace_definition";
      if !is_ns && unconditional(node, guard) {
        bindings
          .unconditional_declarations
          .insert(node.range().start);
        if in_class {
          if let Some(start) = outer_template_start {
            bindings.unconditional_declarations.insert(start);
          }
        }
      }
      let Some(body) = node.field("body") else {
        if node.field("name").is_some() {
          bindings.forward_declarations.insert(node.range().start);
          if in_class {
            if let Some(start) = outer_template_start {
              bindings.forward_declarations.insert(start);
            }
          }
        }
        return;
      };
      let old_len = scope.len();
      if is_ns {
        let is_inline = node
          .children()
          .any(|c| c.kind() == "inline" || (!c.is_named() && c.text() == "inline"));
        let parent = scope.join(".");
        if let Some(name) = node.field("name") {
          let segs = TypeReference::parse(&reference_text(&name)).segments;
          // Record inline namespace transparency (`inline namespace v1` or `namespace a::inline v1`),
          // tolerating arbitrary whitespace around `::` and `inline`.
          let raw_name = name.text();
          let raw_parts: Vec<&str> = raw_name.split("::").collect();
          let mut cur = parent;
          for (idx, seg) in segs.iter().enumerate() {
            let child = if cur.is_empty() {
              seg.clone()
            } else {
              format!("{cur}.{seg}")
            };
            let part_is_inline = raw_parts.get(idx).is_some_and(|part| {
              part
                .trim_start()
                .strip_prefix("inline")
                .is_some_and(|rest| rest.starts_with(char::is_whitespace))
            });
            if (is_inline && idx + 1 == segs.len()) || part_is_inline {
              bindings.transparent_namespaces.push(TransparentNamespace {
                parent: cur.clone(),
                child: child.clone(),
                unnamed: false,
                declared_at: node.range().start,
              });
            }
            cur = child;
          }
          scope.extend(segs);
        } else {
          let child = if parent.is_empty() {
            "?".to_owned()
          } else {
            format!("{parent}.?")
          };
          bindings.transparent_namespaces.push(TransparentNamespace {
            parent,
            child,
            unnamed: true,
            declared_at: node.range().start,
          });
          scope.push("?".to_owned());
        }
      } else if let Some(name) = node.field("name") {
        scope.extend(TypeReference::parse(&reference_text(&name)).segments);
      } else {
        scope.push("?".to_owned());
      }
      collect(&body, scope, !is_ns, None, guard, bindings);
      scope.truncate(old_len);
    }
    "linkage_specification" => {
      if let Some(body) = node.field("body") {
        collect(&body, scope, in_class, None, guard, bindings);
      }
    }
    "declaration" | "field_declaration" => {
      if let Some(ty) = node.field("type").filter(|ty| {
        ty.field("name").is_some()
          && (ty.field("body").is_some()
            || (node.kind() == "field_declaration"
              && node.field_children("declarator").next().is_none()))
      }) {
        collect(&ty, scope, in_class, outer_template_start, guard, bindings);
      }
    }
    "template_declaration" => {
      let tpl_start = outer_template_start.or(Some(node.range().start));
      for child in node.children().filter(|n| {
        matches!(
          n.kind().as_ref(),
          "template_declaration"
            | "class_specifier"
            | "struct_specifier"
            | "union_specifier"
            | "declaration"
            | "field_declaration"
        )
      }) {
        collect(&child, scope, in_class, tpl_start, guard, bindings);
      }
    }
    "alias_declaration" | "namespace_alias_definition" => {
      if let Some(alias) = read_alias(node, scope) {
        bindings.aliases.push(alias);
      }
    }
    "type_definition" => {
      if let Some(alias) = read_typedef(node, scope) {
        bindings.aliases.push(alias);
      }
    }
    "using_declaration" => {
      read_using_declaration(node, scope, in_class, bindings);
    }
    _ => {}
  }
}

fn cpp_angled_include_path<D: Doc>(node: &Node<'_, D>) -> Option<String> {
  if node.kind() != "system_lib_string" {
    return None;
  }
  let raw = node.text();
  let path = raw.trim().strip_prefix('<')?.strip_suffix('>')?;
  (!path.is_empty()).then(|| path.to_owned())
}

fn read_typedef<'a, D: Doc>(node: &Node<'a, D>, scope: &[String]) -> Option<Alias> {
  let declarator = node.field("declarator")?;
  if declarator.kind() != "type_identifier" {
    return None;
  }
  let ty = node.field("type")?;
  if !matches!(
    ty.kind().as_ref(),
    "type_identifier" | "qualified_identifier" | "template_type"
  ) {
    return None;
  }
  let spelling = reference_text(&ty);
  let target = TypeReference::parse(&spelling);
  (!target.segments.is_empty()).then(|| Alias {
    scope: scope.join("."),
    name: declarator.text().into_owned(),
    target,
    rooted: spelling.starts_with("::"),
    declared_at: node.range().start,
  })
}

fn read_using_declaration<'a, D: Doc>(
  node: &Node<'a, D>,
  scope: &[String],
  in_class: bool,
  bindings: &mut ScopeBindings,
) {
  let is_namespace = node
    .children()
    .any(|c| !c.is_named() && c.text() == "namespace");
  let Some(target_node) = node.children().find(|c| {
    matches!(
      c.kind().as_ref(),
      "qualified_identifier"
        | "nested_namespace_specifier"
        | "namespace_identifier"
        | "identifier"
        | "type_identifier"
        | "template_type"
    )
  }) else {
    return;
  };
  let spelling = reference_text(&target_node);
  let target = TypeReference::parse(&spelling);
  if target.segments.is_empty() {
    return;
  }
  if is_namespace {
    bindings.using_directives.push(UsingDirective {
      scope: scope.join("."),
      target,
      rooted: spelling.starts_with("::"),
      declared_at: node.range().start,
    });
  } else if let Some(name) = target.segments.last().cloned() {
    // Inheriting constructors (`using Base::Base;`, `using lib::Base::Base;`)
    // share the last two segments and do not declare a type alias.
    if in_class && target.segments.len() >= 2 && target.segments[target.segments.len() - 2] == name
    {
      return;
    }
    bindings.aliases.push(Alias {
      scope: scope.join("."),
      name,
      target,
      rooted: spelling.starts_with("::"),
      declared_at: node.range().start,
    });
  }
}

fn unconditional<D: Doc>(node: &Node<'_, D>, guard: Option<&std::ops::Range<usize>>) -> bool {
  !std::iter::successors(node.parent(), |parent| parent.parent()).any(|parent| {
    guard != Some(&parent.range())
      && matches!(
        parent.kind().as_ref(),
        "preproc_if" | "preproc_ifdef" | "preproc_elif" | "preproc_elifdef" | "preproc_else"
      )
  })
}

fn read_alias<'a, D: Doc>(node: &Node<'a, D>, scope: &[String]) -> Option<Alias> {
  let name = node.field("name")?;
  let target = if node.kind() == "namespace_alias_definition" {
    node.children().find(|child| {
      matches!(
        child.kind().as_ref(),
        "namespace_identifier" | "nested_namespace_specifier"
      ) && child.range() != name.range()
    })?
  } else {
    let descriptor = node.field("type")?;
    if descriptor.field("declarator").is_some() {
      return None;
    }
    let target = descriptor.field("type")?;
    if !matches!(
      target.kind().as_ref(),
      "type_identifier" | "qualified_identifier" | "template_type"
    ) {
      return None;
    }
    target
  };
  let spelling = reference_text(&target);
  let target = TypeReference::parse(&spelling);
  (!target.segments.is_empty()).then(|| Alias {
    scope: scope.join("."),
    name: name.text().into_owned(),
    target,
    rooted: spelling.starts_with("::"),
    declared_at: node.range().start,
  })
}

fn reference_text<'a, D: Doc>(node: &Node<'a, D>) -> String {
  let mut text = String::new();
  let mut nodes = vec![node.clone()];
  while let Some(node) = nodes.pop() {
    if node.kind() == "comment"
      || node.kind() == "inline"
      || (!node.is_named() && node.text() == "inline")
    {
      continue;
    }
    if node.is_leaf() {
      text.push_str(&node.text());
    } else {
      let len = nodes.len();
      nodes.extend(node.children());
      nodes[len..].reverse();
    }
  }
  text
}
