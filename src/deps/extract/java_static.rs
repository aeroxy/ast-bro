use ast_grep_core::{Doc, Node};
use std::collections::HashSet;

pub(super) fn static_member_types<D: Doc>(root: &Node<'_, D>) -> HashSet<usize> {
  let mut out = HashSet::new();
  for child in root.children().filter(is_type) {
    walk_type(&child, &mut out);
  }
  out
}

fn is_type<D: Doc>(node: &Node<'_, D>) -> bool {
  matches!(
    node.kind().as_ref(),
    "class_declaration"
      | "interface_declaration"
      | "annotation_type_declaration"
      | "enum_declaration"
      | "record_declaration"
  )
}

fn walk_type<D: Doc>(node: &Node<'_, D>, out: &mut HashSet<usize>) {
  let Some(body) = node.field("body") else {
    return;
  };
  let interface = matches!(
    node.kind().as_ref(),
    "interface_declaration" | "annotation_type_declaration"
  );
  for child in body.children() {
    if child.kind() == "enum_body_declarations" {
      for member in child.children().filter(is_type) {
        walk_member(&member, interface, out);
      }
    } else if is_type(&child) {
      walk_member(&child, interface, out);
    }
  }
}

fn walk_member<D: Doc>(node: &Node<'_, D>, in_interface: bool, out: &mut HashSet<usize>) {
  if in_interface
    || node.kind() != "class_declaration"
    || node.children().any(|child| {
      child.kind() == "modifiers" && child.children().any(|modifier| modifier.kind() == "static")
    })
  {
    out.insert(node.range().start);
  }
  walk_type(node, out);
}
