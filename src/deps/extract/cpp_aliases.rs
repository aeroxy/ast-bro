use crate::adapters::base::children_through_conditionals;
use crate::type_reference::TypeReference;
use ast_grep_core::{Doc, Node};

#[derive(Debug, Clone)]
pub(crate) struct Alias {
  pub(crate) scope: Vec<String>,
  pub(crate) name: String,
  pub(crate) target: TypeReference,
  pub(crate) rooted: bool,
  pub(crate) declared_at: usize,
}

pub(crate) fn extract<'a, D: Doc>(root: &Node<'a, D>) -> Vec<Alias> {
  let mut aliases = Vec::new();
  collect(root, &mut Vec::new(), &mut aliases);
  aliases
}

fn collect<'a, D: Doc>(node: &Node<'a, D>, scope: &mut Vec<String>, aliases: &mut Vec<Alias>) {
  match node.kind().as_ref() {
    "translation_unit" | "declaration_list" | "field_declaration_list" => {
      for child in children_through_conditionals(node) {
        collect(&child, scope, aliases);
      }
    }
    "namespace_definition" | "class_specifier" | "struct_specifier" | "union_specifier" => {
      let Some(body) = node.field("body") else {
        return;
      };
      let old_len = scope.len();
      if let Some(name) = node.field("name") {
        scope.extend(TypeReference::parse(&reference_text(&name)).segments);
      } else {
        scope.push("?".to_owned());
      }
      collect(&body, scope, aliases);
      scope.truncate(old_len);
    }
    "linkage_specification" => {
      if let Some(body) = node.field("body") {
        collect(&body, scope, aliases);
      }
    }
    "template_declaration" => {
      for child in node.children().filter(|n| {
        matches!(
          n.kind().as_ref(),
          "class_specifier" | "struct_specifier" | "union_specifier"
        )
      }) {
        collect(&child, scope, aliases);
      }
    }
    "alias_declaration" | "namespace_alias_definition" => {
      if let Some(alias) = read_alias(node, scope) {
        aliases.push(alias);
      }
    }
    _ => {}
  }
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
    scope: scope.to_owned(),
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
