use crate::adapters::base::children_through_conditionals;
use ast_grep_core::{Doc, Node};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CSharpMemberAccess {
  Public,
  Internal,
  Protected,
  ProtectedInternal,
  PrivateProtected,
  Private,
}

pub(super) fn member_access<D: Doc>(root: &Node<'_, D>) -> HashMap<usize, CSharpMemberAccess> {
  let mut out = HashMap::new();
  collect(root, None, &mut out);
  out
}

fn collect<D: Doc>(
  scope: &Node<'_, D>,
  interface: Option<bool>,
  out: &mut HashMap<usize, CSharpMemberAccess>,
) {
  for child in children_through_conditionals(scope) {
    match child.kind().as_ref() {
      "namespace_declaration" | "file_scoped_namespace_declaration" => {
        if let Some(body) = child.field("body") {
          collect(&body, None, out);
        }
      }
      "class_declaration"
      | "struct_declaration"
      | "interface_declaration"
      | "record_declaration"
      | "record_struct_declaration"
      | "enum_declaration"
      | "delegate_declaration" => {
        if let Some(in_interface) = interface {
          out.insert(child.range().start, declared_access(&child, in_interface));
        }
        if let Some(body) = child.field("body") {
          collect(&body, Some(child.kind() == "interface_declaration"), out);
        }
      }
      _ => {}
    }
  }
}

fn declared_access<D: Doc>(node: &Node<'_, D>, in_interface: bool) -> CSharpMemberAccess {
  use CSharpMemberAccess::*;

  let (mut private, mut protected, mut internal) = (false, false, false);
  for modifier in node.children().filter(|child| child.kind() == "modifier") {
    match modifier.text().trim() {
      "public" => return Public,
      "private" => private = true,
      "protected" => protected = true,
      "internal" => internal = true,
      _ => {}
    }
  }
  match (private, protected, internal) {
    (true, true, _) => PrivateProtected,
    (_, true, true) => ProtectedInternal,
    (_, true, _) => Protected,
    (true, _, _) => Private,
    (_, _, true) => Internal,
    _ if in_interface => Public,
    _ => Private,
  }
}
