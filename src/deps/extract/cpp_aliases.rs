use crate::adapters::base::children_through_conditionals;
use crate::type_reference::TypeReference;
use ast_grep_core::{Doc, Node};
use std::collections::HashSet;

#[derive(Debug, Default)]
pub(crate) struct ScopeBindings {
  pub(crate) aliases: Vec<Alias>,
  pub(crate) forward_declarations: HashSet<usize>,
  pub(crate) unconditional_declarations: HashSet<usize>,
  pub(crate) local_includes: Vec<LocalInclude>,
}

#[derive(Debug)]
pub(crate) struct LocalInclude {
  pub(crate) path: String,
  pub(crate) byte: usize,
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
  collect(root, &mut Vec::new(), &mut bindings);
  bindings
}

fn collect<'a, D: Doc>(node: &Node<'a, D>, scope: &mut Vec<String>, bindings: &mut ScopeBindings) {
  match node.kind().as_ref() {
    "preproc_include"
      if node
        .parent()
        .is_some_and(|parent| parent.kind() == "translation_unit") =>
    {
      if let Some(path) = node
        .field("path")
        .and_then(|path| super::cpp_quoted_include_path(&path))
      {
        bindings.local_includes.push(LocalInclude {
          path,
          byte: node.range().start,
        });
      }
    }
    "translation_unit" | "declaration_list" | "field_declaration_list" => {
      for child in children_through_conditionals(node) {
        collect(&child, scope, bindings);
      }
    }
    "namespace_definition"
    | "class_specifier"
    | "struct_specifier"
    | "union_specifier"
    | "enum_specifier" => {
      if node.kind() != "namespace_definition" && unconditional(node) {
        bindings
          .unconditional_declarations
          .insert(node.range().start);
      }
      let Some(body) = node.field("body") else {
        if node.field("name").is_some() {
          bindings.forward_declarations.insert(node.range().start);
        }
        return;
      };
      let old_len = scope.len();
      if let Some(name) = node.field("name") {
        scope.extend(TypeReference::parse(&reference_text(&name)).segments);
      } else {
        scope.push("?".to_owned());
      }
      collect(&body, scope, bindings);
      scope.truncate(old_len);
    }
    "linkage_specification" => {
      if let Some(body) = node.field("body") {
        collect(&body, scope, bindings);
      }
    }
    "field_declaration" => {
      if let Some(ty) = node.field("type").filter(|ty| ty.field("name").is_some()) {
        collect(&ty, scope, bindings);
      }
    }
    "template_declaration" => {
      for child in node.children().filter(|n| {
        matches!(
          n.kind().as_ref(),
          "class_specifier" | "struct_specifier" | "union_specifier"
        )
      }) {
        collect(&child, scope, bindings);
      }
    }
    "alias_declaration" | "namespace_alias_definition" => {
      if let Some(alias) = read_alias(node, scope) {
        bindings.aliases.push(alias);
      }
    }
    _ => {}
  }
}

fn unconditional<D: Doc>(node: &Node<'_, D>) -> bool {
  !std::iter::successors(node.parent(), |parent| parent.parent()).any(|parent| {
    matches!(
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
    if node.kind() == "comment" {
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
