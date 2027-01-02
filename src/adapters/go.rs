use super::base::{collapse_ws, field_text, walk_back, LanguageAdapter};
use crate::core::{
  CallKind, CallSite, Declaration, DeclarationGroup, DeclarationKind, ParseResult, ReceiverScope,
};
use ast_grep_core::{Doc, Node};
use std::collections::HashSet;
use std::path::Path;

pub struct GoAdapter;

/// The qualified path of a method declared apart from its receiver type. Go
/// declares a method beside its type or in any other file of the package
/// (`server_ops.go` beside `server.go`), and the adapter, which reads one
/// file, can attach it to the type only where the file declares the type. A
/// method written at package level is the type's all the same (#183):
/// `parents` + the receiver type + its name, so `show`, `context` and the
/// call graph name it `srv.Server.listen`. The declaration stays where it is
/// written, as `map` outlines the source; `None` for anything else.
pub(crate) fn qualified_path(parents: &[String], d: &Declaration) -> Option<Vec<String>> {
  if d.kind != DeclarationKind::Method {
    return None;
  }
  // Go nests nothing but a package: a method under its type has two
  // parents, and one at package level has the package alone, whatever the
  // package and the type are called (`package foo` may declare `type foo`).
  if parents.len() != 1 {
    return None;
  }
  let receiver = receiver_type(&d.signature)?;
  let mut path = parents.to_vec();
  path.push(receiver);
  path.push(d.name.clone());
  Some(path)
}

/// The receiver type a method's signature names, as the adapter writes it
/// with the receiver's comments blanked out (`func (s *Server) listen()`,
/// `func (*Box[T]) Get() T`): `Server`, `Box`.
fn receiver_type(signature: &str) -> Option<String> {
  let rest = signature
    .strip_prefix("func")?
    .trim_start()
    .strip_prefix('(')?;
  let receiver = rest[..rest.find(')')?].split('[').next()?;
  // The type is the last name, however the receiver's own name, the `*`
  // and parentheses sit around it (`s*Server`, `s (*Server)`, whose first
  // `)` closes the type's), and a receiver over several lines may end in a
  // comma: `(\n s *Server,\n)`.
  let ty = receiver
    .trim_end_matches(|c: char| c.is_whitespace() || c == ',')
    .rsplit(|c: char| !(c.is_alphanumeric() || c == '_'))
    .next()?;
  (!ty.is_empty()).then(|| ty.to_string())
}

/// The node `tree-sitter-go` wraps a `var ( … )` block's specs in.
///
/// The parens live inside it rather than on the declaration, so it is a
/// group tell of its own, and reaching a var block's members means
/// descending through it. [`_group_context`] and [`_const_var_to_decls`]
/// both read this constant so that a grammar rename cannot reach one and
/// miss the other: updating only the detection side leaves every
/// parenthesised `var` block detected as a group whose members are never
/// reached, and updating only the traversal side silently restores the
/// misattribution of issue #46.
const VAR_SPEC_LIST: &str = "var_spec_list";

/// The `tree-sitter-go` node kinds that mark a `const` / `var` / `type`
/// declaration as a parenthesised group.
///
/// `const ( … )` and `type ( … )` keep their parens as direct children of
/// the declaration, so `"("` is the tell for both; only `var` interposes
/// a spec list.
///
/// Listing `const_spec_list` and `type_spec_list` here as well would read
/// as insurance against a grammar that starts interposing one for them,
/// and would not be: neither [`_const_var_to_decls`] nor
/// [`_type_declaration_to_decls`] descends into a spec list other than
/// [`VAR_SPEC_LIST`], so such a block would be classified as a group and
/// then yield nothing. What covers that upgrade is the fixture, whose
/// `const ( … )` and `type ( … )` blocks fail the suite the moment their
/// members stop being found.
const GROUP_KINDS: &[&str] = &["(", VAR_SPEC_LIST];

impl LanguageAdapter for GoAdapter {
  fn language_name(&self) -> &'static str {
    "go"
  }

  fn parse<'a, D: Doc>(&self, path: &Path, source: &[u8], root: Node<'a, D>) -> ParseResult {
    let mut decls = Vec::new();
    _walk_top(&root, source, &mut decls);
    ParseResult {
      path: path.to_path_buf(),
      language: self.language_name(),
      source: source.to_vec(),
      line_count: source.iter().filter(|&&b| b == b'\n').count() + 1,
      declarations: decls,
      error_count: 0,
      imports: Vec::new(),
      object_properties: Vec::new(),
      local_classes: Vec::new(),
      inner_imports: Vec::new(),
      self_types: Vec::new(),
      calls: Vec::new(),
      hierarchy_imports: Default::default(),
      java_imports: Vec::new(),
      type_parameter_counts: Default::default(),
    }
  }
}

fn _walk_top<'a, D: Doc>(node: &Node<'a, D>, src: &[u8], out: &mut Vec<Declaration>) {
  let mut package_ns: Option<Declaration> = None;
  let mut type_index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
  let mut pending_methods: Vec<(String, Declaration)> = Vec::new();

  for child in node.children() {
    if !child.is_named() {
      continue;
    }
    let kind = child.kind();

    if kind == "package_clause" {
      let ns = _package_to_decl(&child, src);
      out.push(ns);
      package_ns = Some(out.last().unwrap().clone());
      continue;
    }
    if kind == "import_declaration" || kind == "comment" {
      continue;
    }
    if kind == "type_declaration" {
      for d in _type_declaration_to_decls(&child, src) {
        if matches!(d.kind, DeclarationKind::Struct | DeclarationKind::Interface) {
          if let Some(ns) = &mut package_ns {
            ns.children.push(d.clone());
            type_index.insert(d.name.clone(), ns.children.len() - 1);
          } else {
            out.push(d.clone());
            type_index.insert(d.name.clone(), out.len() - 1);
          }
        } else if let Some(ns) = &mut package_ns {
          ns.children.push(d);
        } else {
          out.push(d);
        }
      }
      continue;
    }
    if kind == "function_declaration" {
      let func = _function_to_decl(&child, src);
      if let Some(ns) = &mut package_ns {
        ns.children.push(func);
      } else {
        out.push(func);
      }
      continue;
    }
    if kind == "method_declaration" {
      let recv = _receiver_type_name(&child, src);
      let decl = _method_to_decl(&child, src);
      if let Some(r) = recv {
        pending_methods.push((r, decl));
      } else if let Some(ns) = &mut package_ns {
        ns.children.push(decl);
      } else {
        out.push(decl);
      }
      continue;
    }
    if kind == "const_declaration" {
      let decls = _const_var_to_decls(&child, src, "const");
      if let Some(ns) = &mut package_ns {
        ns.children.extend(decls);
      } else {
        out.extend(decls);
      }
      continue;
    }
    if kind == "var_declaration" {
      let decls = _const_var_to_decls(&child, src, "var");
      if let Some(ns) = &mut package_ns {
        ns.children.extend(decls);
      } else {
        out.extend(decls);
      }
      continue;
    }
  }

  // Attach methods
  for (recv, method) in pending_methods {
    if let Some(&idx) = type_index.get(&recv) {
      let target = if let Some(ref mut inner) = package_ns {
        &mut inner.children[idx]
      } else {
        &mut out[idx]
      };
      // The method joins the type as a member, but the type keeps its own
      // range: Go declares methods apart from their type, so a range run on
      // to the last method took in everything declared between them, which
      // `show`, `context` and `diff` then read as the type's (#206).
      target.children.push(method);
    } else if let Some(ns) = &mut package_ns {
      ns.children.push(method);
    } else {
      out.push(method);
    }
  }

  if let Some(mut ns) = package_ns {
    // The package runs to its furthest declaration, a method included: a
    // type's own range no longer covers the methods attached to it.
    for d in ns
      .children
      .iter()
      .flat_map(|c| std::iter::once(c).chain(c.children.iter()))
    {
      ns.end_line = std::cmp::max(ns.end_line, d.end_line);
      ns.end_byte = std::cmp::max(ns.end_byte, d.end_byte);
    }
    // replace the first element which is the original empty package_ns
    out[0] = ns;
  }
}

fn _package_to_decl<'a, D: Doc>(node: &Node<'a, D>, _src: &[u8]) -> Declaration {
  let name_node = node.children().find(|c| c.kind() == "package_identifier");
  let name = name_node.map(|n| n.text().into_owned()).unwrap_or_default();

  let signature = if name.is_empty() {
    "package".to_string()
  } else {
    format!("package {}", name)
  };
  let range = node.range();
  Declaration {
    kind: DeclarationKind::Namespace,
    name,
    signature,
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
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls: Vec::new(),
  }
}

fn _type_declaration_to_decls<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Vec<Declaration> {
  let mut out = Vec::new();
  let (mut anchor, group) = _group_context(node);

  for c in node.children() {
    if !c.is_named() {
      continue;
    }
    let d = match c.kind().as_ref() {
      "type_spec" => _type_spec_to_decl(&c, src, anchor.as_ref()),
      "type_alias" => _type_alias_to_decl(&c, src, anchor.as_ref()),
      _ => None,
    };
    if let Some(mut d) = d {
      // An ungrouped declaration holds exactly one spec, so the
      // anchor is spent on it: nothing else may claim the comment.
      anchor = None;
      d.group = group.clone();
      out.push(d);
    }
  }
  out
}

/// Split a `const` / `var` / `type` declaration's leading comment into the
/// two things it can be.
///
/// Above an ungrouped declaration, as in `// Standalone is not in a group.`
/// over `const Standalone = 1`, the comment sits on the declaration node
/// while the name sits on the spec inside it, so the spec has to reach out
/// to the declaration for its own doc comment. That is the returned anchor.
///
/// Above a group, the same comment documents the block rather than any
/// member of it, which is how `go doc` renders a `const` or `var` block;
/// for a `type` block, `go doc` also shows it for a member that has no
/// comment of its own. There is no anchor then,
/// and the comment travels as a `group` on every member instead of being
/// handed to whichever member happens to come first (issue #46).
///
/// Two grammar shapes spell a group, both listed in [`GROUP_KINDS`].
fn _group_context<'a, D: Doc>(
  node: &Node<'a, D>,
) -> (Option<Node<'a, D>>, Option<DeclarationGroup>) {
  let grouped = node
    .children()
    .any(|c| GROUP_KINDS.contains(&c.kind().as_ref()));
  if !grouped {
    return (Some(node.clone()), None);
  }
  let docs = _go_docs(node);
  let group = (!docs.is_empty()).then(|| DeclarationGroup {
    docs,
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
  });
  (None, group)
}

fn _type_spec_to_decl<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  attach_outer_doc: Option<&Node<'a, D>>,
) -> Option<Declaration> {
  let name = field_text(node, "name")?;
  let type_node = node.field("type")?;

  let (docs, doc_start) = _spec_docs(node, attach_outer_doc);
  let visibility = _go_visibility(&name);
  let range = node.range();

  if type_node.kind() == "struct_type" {
    let (children, bases) = _struct_members_and_bases(&type_node, src);
    let mut signature = _slice_until(
      node.range().start,
      &type_node,
      src,
      "field_declaration_list",
      node,
    );
    if !signature.starts_with("type ") {
      signature = format!("type {}", signature);
    }

    return Some(Declaration {
      kind: DeclarationKind::Struct,
      name,
      signature,
      bases,
      attrs: Vec::new(),
      docs,
      docs_inside: false,
      group: None,
      visibility,
      start_line: node.start_pos().line() + 1,
      end_line: node.end_pos().line() + 1,
      start_byte: range.start,
      end_byte: range.end,
      doc_start_byte: doc_start,
      native_kind: None,
      modifiers: Vec::new(),
      deprecated: false,
      children,
      calls: Vec::new(),
    });
  }

  if type_node.kind() == "interface_type" {
    let (children, bases) = _interface_members_and_bases(&type_node, src);
    let mut signature = _slice_until_brace(node.range().start, &type_node, src, node);
    if !signature.starts_with("type ") {
      signature = format!("type {}", signature);
    }

    return Some(Declaration {
      kind: DeclarationKind::Interface,
      name,
      signature,
      bases,
      attrs: Vec::new(),
      docs,
      docs_inside: false,
      group: None,
      visibility,
      start_line: node.start_pos().line() + 1,
      end_line: node.end_pos().line() + 1,
      start_byte: range.start,
      end_byte: range.end,
      doc_start_byte: doc_start,
      native_kind: None,
      modifiers: Vec::new(),
      deprecated: false,
      children,
      calls: Vec::new(),
    });
  }

  let mut bases = Vec::new();
  let base_text = collapse_ws(&type_node.text());
  if !base_text.is_empty() {
    bases.push(base_text);
  }

  let mut sig = collapse_ws(&node.text());
  if !sig.starts_with("type ") {
    sig = format!("type {}", sig);
  }

  Some(Declaration {
    kind: DeclarationKind::Delegate,
    name,
    signature: sig,
    bases,
    attrs: Vec::new(),
    docs,
    docs_inside: false,
    group: None,
    visibility,
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: doc_start,
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls: Vec::new(),
  })
}

fn _type_alias_to_decl<'a, D: Doc>(
  node: &Node<'a, D>,
  _src: &[u8],
  attach_outer_doc: Option<&Node<'a, D>>,
) -> Option<Declaration> {
  let name = field_text(node, "name")?;
  let (docs, doc_start) = _spec_docs(node, attach_outer_doc);

  let mut sig = collapse_ws(&node.text());
  if !sig.starts_with("type ") {
    sig = format!("type {}", sig);
  }

  let range = node.range();
  Some(Declaration {
    kind: DeclarationKind::Delegate,
    name: name.clone(),
    signature: sig,
    bases: Vec::new(),
    attrs: Vec::new(),
    docs,
    docs_inside: false,
    group: None,
    visibility: _go_visibility(&name),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: doc_start,
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls: Vec::new(),
  })
}

fn _struct_members_and_bases<'a, D: Doc>(
  struct_node: &Node<'a, D>,
  _src: &[u8],
) -> (Vec<Declaration>, Vec<String>) {
  let mut members = Vec::new();
  let mut bases = Vec::new();

  let body = struct_node
    .children()
    .find(|c| c.kind() == "field_declaration_list");
  if let Some(b) = body {
    for fd in b.children() {
      if fd.kind() != "field_declaration" {
        continue;
      }
      let mut ids = Vec::new();
      for c in fd.children() {
        if c.kind() == "field_identifier" {
          ids.push(c.text().into_owned());
        }
      }
      if !ids.is_empty() {
        let first_name = ids[0].clone();
        let sig = collapse_ws(&fd.text());
        members.push(Declaration {
          kind: DeclarationKind::Field,
          name: first_name.clone(),
          signature: sig,
          bases: Vec::new(),
          attrs: Vec::new(),
          docs: _go_docs(&fd),
          docs_inside: false,
          group: None,
          visibility: _go_visibility(&first_name),
          start_line: fd.start_pos().line() + 1,
          end_line: fd.end_pos().line() + 1,
          start_byte: fd.range().start,
          end_byte: fd.range().end,
          doc_start_byte: _resolved_doc_start(&fd),
          native_kind: None,
          modifiers: Vec::new(),
          deprecated: false,
          children: Vec::new(),
          calls: Vec::new(),
        });
      } else if let Some(base) = _embedded_base_name(&fd) {
        bases.push(base);
      }
    }
  }
  (members, bases)
}

fn _interface_members_and_bases<'a, D: Doc>(
  iface_node: &Node<'a, D>,
  _src: &[u8],
) -> (Vec<Declaration>, Vec<String>) {
  let mut members = Vec::new();
  let mut bases = Vec::new();

  for c in iface_node.children() {
    if c.kind() == "method_elem" {
      if let Some(name) = field_text(&c, "name") {
        let sig = collapse_ws(&c.text());
        members.push(Declaration {
          kind: DeclarationKind::Method,
          name: name.clone(),
          signature: sig,
          bases: Vec::new(),
          attrs: Vec::new(),
          docs: _go_docs(&c),
          docs_inside: false,
          group: None,
          visibility: _go_visibility(&name),
          start_line: c.start_pos().line() + 1,
          end_line: c.end_pos().line() + 1,
          start_byte: c.range().start,
          end_byte: c.range().end,
          doc_start_byte: _resolved_doc_start(&c),
          native_kind: None,
          modifiers: Vec::new(),
          deprecated: false,
          children: Vec::new(),
          calls: Vec::new(),
        });
      }
    } else if c.kind() == "type_elem" {
      for cc in c.children() {
        if !cc.is_named() {
          continue;
        }
        if let Some(base) = _embedded_type_name(&cc) {
          bases.push(base);
          break;
        }
      }
    }
  }
  (members, bases)
}

fn _embedded_base_name<'a, D: Doc>(fd: &Node<'a, D>) -> Option<String> {
  for c in fd.children() {
    if !c.is_named() {
      continue;
    }
    if let Some(name) = _embedded_type_name(&c) {
      return Some(name);
    }
  }
  None
}

fn _embedded_type_name<'a, D: Doc>(node: &Node<'a, D>) -> Option<String> {
  match node.kind().as_ref() {
    "type_identifier" | "qualified_type" | "generic_type" => Some(collapse_ws(&node.text())),
    "pointer_type" => node
      .children()
      .filter(|c| c.is_named())
      .find_map(|c| _embedded_type_name(&c)),
    _ => None,
  }
}

fn _function_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Declaration {
  let name = field_text(node, "name").unwrap_or_else(|| "?".to_string());
  let docs = _go_docs(node);
  let body = node.field("body");
  let end = body.map(|b| b.range().start).unwrap_or(node.range().end);
  let sig = collapse_ws(&String::from_utf8_lossy(&src[node.range().start..end]))
    .trim_end_matches('{')
    .trim()
    .to_string();

  let calls = _extract_calls(node, src);
  let range = node.range();
  Declaration {
    kind: DeclarationKind::Function,
    name: name.clone(),
    signature: sig,
    bases: Vec::new(),
    attrs: Vec::new(),
    docs,
    docs_inside: false,
    group: None,
    visibility: _go_visibility(&name),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: _resolved_doc_start(node),
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls,
  }
}

fn _method_to_decl<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Declaration {
  let name = field_text(node, "name").unwrap_or_else(|| "?".to_string());
  let docs = _go_docs(node);
  let body = node.field("body");
  let end = body.map(|b| b.range().start).unwrap_or(node.range().end);
  // The receiver's comments are blanked out, so the signature names the
  // receiver plainly for `qualified_path`: a comment can sit anywhere in it,
  // hold a `)`, or run to the end of a line the signature joins.
  let start = node.range().start;
  let mut text = src[start..end].to_vec();
  if let Some(receiver) = node.field("receiver") {
    // A comment can sit between `func` and the receiver too.
    for c in node.children() {
      if c.kind() == "comment" && c.range().end <= receiver.range().start {
        for b in &mut text[c.range().start - start..c.range().end - start] {
          *b = b' ';
        }
      }
    }
    crate::adapters::base::walk_preorder(&receiver, |n| {
      if n.kind() == "comment" {
        for b in &mut text[n.range().start - start..n.range().end - start] {
          *b = b' ';
        }
      }
      true
    });
  }
  let sig = collapse_ws(&String::from_utf8_lossy(&text))
    .trim_end_matches('{')
    .trim()
    .to_string();

  let calls = _extract_calls(node, src);
  let range = node.range();
  Declaration {
    kind: DeclarationKind::Method,
    name: name.clone(),
    signature: sig,
    bases: Vec::new(),
    attrs: Vec::new(),
    docs,
    docs_inside: false,
    group: None,
    visibility: _go_visibility(&name),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: _resolved_doc_start(node),
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls,
  }
}

fn _receiver_type_name<'a, D: Doc>(method: &Node<'a, D>, _src: &[u8]) -> Option<String> {
  let mut rcv = method.field("receiver");
  if rcv.is_none() {
    rcv = method.children().find(|c| c.kind() == "parameter_list");
  }
  let rcv = rcv?;

  for param in rcv.children() {
    if param.kind() != "parameter_declaration" {
      continue;
    }
    for c in param.children() {
      if let Some(name) = _drill_to_type_identifier(&c) {
        return Some(name);
      }
    }
  }
  None
}

fn _drill_to_type_identifier<'a, D: Doc>(node: &Node<'a, D>) -> Option<String> {
  let kind = node.kind();
  if kind == "type_identifier" {
    return Some(node.text().into_owned());
  }
  if kind == "pointer_type" {
    for c in node.children() {
      if !c.is_named() {
        continue;
      }
      if let Some(r) = _drill_to_type_identifier(&c) {
        return Some(r);
      }
    }
  }
  if kind == "generic_type" {
    for c in node.children() {
      if c.kind() == "type_identifier" {
        return Some(c.text().into_owned());
      }
    }
  }
  if kind == "qualified_type" {
    let mut last_id = None;
    for c in node.children() {
      if c.kind() == "type_identifier" {
        last_id = Some(c.text().into_owned());
      }
    }
    if last_id.is_some() {
      return last_id;
    }
  }
  None
}

fn _const_var_to_decls<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  kind_name: &str,
) -> Vec<Declaration> {
  let mut out = Vec::new();
  let (mut anchor, group) = _group_context(node);

  let mut push = |spec: &Node<'a, D>, out: &mut Vec<Declaration>| {
    if let Some(mut d) = _spec_to_field(spec, src, kind_name, anchor.as_ref()) {
      // An ungrouped declaration holds exactly one spec, so the
      // anchor is spent on it: nothing else may claim the comment.
      anchor = None;
      d.group = group.clone();
      out.push(d);
    }
  };

  for c in node.children() {
    if !c.is_named() {
      continue;
    }
    let k = c.kind();
    if k == "const_spec" || k == "var_spec" {
      push(&c, &mut out);
    } else if k == VAR_SPEC_LIST {
      for spec in c.children() {
        if spec.kind() == "var_spec" {
          push(&spec, &mut out);
        }
      }
    }
  }
  out
}

fn _spec_to_field<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  kind_name: &str,
  outer_doc_anchor: Option<&Node<'a, D>>,
) -> Option<Declaration> {
  let name_node = node
    .field("name")
    .or_else(|| node.children().find(|c| c.kind() == "identifier"))?;
  let name = name_node.text().into_owned();

  let (docs, doc_start) = _spec_docs(node, outer_doc_anchor);

  let mut sig_text = collapse_ws(&node.text());
  if !sig_text.starts_with(&format!("{} ", kind_name)) && !sig_text.starts_with(kind_name) {
    sig_text = format!("{} {}", kind_name, sig_text);
  }

  // A package-level `var`'s value runs when the package is initialized, as
  // the variable's (#181). What a `const`'s value calls, such as
  // `unsafe.Sizeof`, is recorded the same way, though the compiler runs it.
  let mut calls = Vec::new();
  _walk_calls_in_body(node, src, true, &mut calls);
  let range = node.range();
  Some(Declaration {
    kind: DeclarationKind::Field,
    name: name.clone(),
    signature: sig_text.trim_end().to_string(),
    bases: Vec::new(),
    attrs: Vec::new(),
    docs,
    docs_inside: false,
    group: None,
    visibility: _go_visibility(&name),
    start_line: node.start_pos().line() + 1,
    end_line: node.end_pos().line() + 1,
    start_byte: range.start,
    end_byte: range.end,
    doc_start_byte: doc_start,
    native_kind: None,
    modifiers: Vec::new(),
    deprecated: false,
    children: Vec::new(),
    calls,
  })
}

fn _go_visibility(name: &str) -> String {
  if name.is_empty() {
    return "public".to_string();
  }
  let first = name.chars().next().unwrap();
  if first.is_uppercase() {
    "public".to_string()
  } else {
    "private".to_string()
  }
}

/// The comment group `go/parser` reads as `node`'s doc comment, in source
/// order.
///
/// The group is the run of comments above `node` with no blank line between
/// them, and it documents `node` only when it ends on the line directly
/// above it. The comments at the head of the run that continue the line of
/// the token before it form that token's line comment instead: in `Alpha
/// int /* a */ // b`, both comments belong to `Alpha`, not to the field on
/// the next line. Where that token ends a declaration, a `/* */` comment
/// spanning several lines ends the line comment, because Go's scanner
/// inserts the semicolon right after it; the comments that follow it on its
/// last line start the next group.
fn _leading_comments<'a, D: Doc>(node: &Node<'a, D>) -> Vec<Node<'a, D>> {
  let node_line = node.start_pos().line();
  let mut run = Vec::new();
  let mut next_start_line = node_line;
  let sib = walk_back(
    node,
    |k| k == "comment",
    |s| {
      if s.end_pos().line() + 1 < next_start_line {
        return false;
      }
      next_start_line = s.start_pos().line();
      run.push(s.clone());
      true
    },
  );
  run.reverse();

  if run.last().is_some_and(|c| c.end_pos().line() == node_line) {
    return Vec::new();
  }
  if let Some(before) = sib {
    // A named sibling is a whole declaration, whose last token makes the
    // scanner insert a semicolon at the next newline. An anonymous one
    // is a keyword or punctuation (`const`, `{`, `(`, `;`), after which
    // the scanner inserts none.
    let ends_declaration = before.is_named();
    let mut line = Some(before.end_pos().line());
    let line_comment = run
      .iter()
      .take_while(|c| {
        let continues = line == Some(c.start_pos().line());
        let spans_lines = c.end_pos().line() > c.start_pos().line();
        line = (!(ends_declaration && spans_lines)).then(|| c.end_pos().line());
        continues
      })
      .count();
    run.drain(..line_comment);
  }
  run
}

fn _go_docs<'a, D: Doc>(node: &Node<'a, D>) -> Vec<String> {
  _leading_comments(node)
    .iter()
    .map(|c| c.text().into_owned())
    .collect()
}

fn _leading_doc_start_byte<'a, D: Doc>(node: &Node<'a, D>) -> Option<usize> {
  _leading_comments(node).first().map(|c| c.range().start)
}

/// A spec's doc comment, falling back to the enclosing declaration's.
///
/// `const Standalone = 1` puts the name on the spec and the comment above
/// the declaration that wraps it, so a spec with no comment of its own
/// asks the anchor `_group_context` handed it. A spec inside a group gets
/// no anchor and therefore keeps whatever comment is its own — including
/// none.
fn _spec_docs<'a, D: Doc>(
  node: &Node<'a, D>,
  outer_doc_anchor: Option<&Node<'a, D>>,
) -> (Vec<String>, usize) {
  let own = _leading_comments(node);
  let comments = match (own.is_empty(), outer_doc_anchor) {
    (true, Some(anchor)) => _leading_comments(anchor),
    _ => own,
  };
  let doc_start = comments
    .first()
    .map_or(node.range().start, |c| c.range().start);
  (
    comments.iter().map(|c| c.text().into_owned()).collect(),
    doc_start,
  )
}

fn _resolved_doc_start<'a, D: Doc>(node: &Node<'a, D>) -> usize {
  _leading_doc_start_byte(node).unwrap_or(node.range().start)
}

fn _slice_until<'a, D: Doc>(
  start_byte: usize,
  type_node: &Node<'a, D>,
  src: &[u8],
  body_node_type: &str,
  default_to_node: &Node<'a, D>,
) -> String {
  let mut cut = None;
  for c in type_node.children() {
    if c.kind() == body_node_type {
      cut = Some(c.range().start);
      break;
    }
  }
  let end = cut.unwrap_or(default_to_node.range().end);
  collapse_ws(&String::from_utf8_lossy(&src[start_byte..end]))
    .trim_end_matches('{')
    .trim()
    .to_string()
}

fn _slice_until_brace<'a, D: Doc>(
  start_byte: usize,
  type_node: &Node<'a, D>,
  src: &[u8],
  default_to_node: &Node<'a, D>,
) -> String {
  let mut cut = None;
  for c in type_node.children() {
    if c.kind() == "{" {
      cut = Some(c.range().start);
      break;
    }
  }
  let end = cut.unwrap_or(default_to_node.range().end);
  collapse_ws(&String::from_utf8_lossy(&src[start_byte..end]))
    .trim_end_matches('{')
    .trim()
    .to_string()
}

// ---------------------------------------------------------------------------
// Call-site extraction
// ---------------------------------------------------------------------------

fn _extract_calls<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Vec<CallSite> {
  let mut out = Vec::new();
  let body = node.field("body").unwrap_or_else(|| node.clone());
  _walk_calls_in_body(&body, src, false, &mut out);
  out
}

/// The calls under `node`. In a package-level `table`, a collection literal
/// constructs each element type it elides once: the variable is one row of
/// `callers`, and a generated table of 18,000 elements would hide the
/// functions that build the type among as many.
fn _walk_calls_in_body<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  table: bool,
  out: &mut Vec<CallSite>,
) {
  crate::adapters::base::walk_preorder(node, |node| {
    let kind = node.kind();
    let kind: &str = kind.as_ref();
    if matches!(kind, "function_declaration" | "method_declaration") {
      // A function literal is walked through: an anonymous closure is no declaration of its own, so
      // its calls are the enclosing one's (#130).
      return false;
    }

    if kind == "call_expression" {
      if let Some(cs) = _call_site_from_call_go(node, src) {
        out.push(cs);
      }
    } else if kind == "composite_literal" {
      let start = out.len();
      _call_sites_from_composite_go(node, src, out);
      if table {
        let mut seen = HashSet::new();
        let elided = out.split_off(start);
        out.extend(
          elided
            .into_iter()
            .filter(|c| seen.insert((c.name.clone(), c.receiver.clone()))),
        );
      }
    }
    true
  });
}

/// `Cart{}`, `shop.Cart{}` and `Box[int]{}` construct the type they name. A
/// slice, array or map literal constructs its elements whose type it elides:
/// each `{…}` in `[]Cart{{…}, {…}}` or `map[string]*Cart{"a": {…}}` is a
/// `Cart`. An anonymous struct literal names no declared type.
fn _call_sites_from_composite_go<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
  out: &mut Vec<CallSite>,
) {
  let Some(ty) = node.field("type") else {
    return;
  };
  if let Some((name, receiver)) = _named_type_go(&ty, src) {
    out.push(_construct_go(name, receiver, node));
  } else if let Some(body) = node.field("body") {
    _elided_constructs_go(&ty, &body, src, out);
  }
}

/// The constructions `body`, a literal of the collection type `ty`, elides.
fn _elided_constructs_go<'a, D: Doc>(
  ty: &Node<'a, D>,
  body: &Node<'a, D>,
  src: &[u8],
  out: &mut Vec<CallSite>,
) {
  let (key, element) = match ty.kind().as_ref() {
    "slice_type" | "array_type" | "implicit_length_array_type" => (None, ty.field("element")),
    "map_type" => (ty.field("key"), ty.field("value")),
    _ => return,
  };
  let mut elided = |value: Option<Node<'a, D>>, ty: Option<&Node<'a, D>>| {
    let (Some(value), Some(ty)) = (value, ty) else {
      return;
    };
    // An element is a `literal_element` holding an expression or, when its
    // type is elided, a `literal_value`.
    let Some(literal) = value.children().find(|c| c.kind() == "literal_value") else {
      return;
    };
    // `[]*Cart{{}}` elides `&Cart{}`; `[](Cart){{}}` and a comment inside
    // the type (`[]* /* c */ Cart`) name the same element.
    let Some(ty) = _element_type_go(ty) else {
      return;
    };
    match _named_type_go(&ty, src) {
      Some((name, receiver)) => out.push(_construct_go(name, receiver, &literal)),
      None => _elided_constructs_go(&ty, &literal, src, out),
    }
  };
  for child in body.children() {
    match child.kind().as_ref() {
      "literal_element" => elided(Some(child.clone()), element.as_ref()),
      // A slice or array key is an index, not an element.
      "keyed_element" => {
        if key.is_some() {
          elided(child.field("key"), key.as_ref());
        }
        elided(child.field("value"), element.as_ref());
      }
      _ => {}
    }
  }
}

/// The element type an elided literal constructs: `ty` without the
/// parentheses around it and one pointer (`*Cart`, `(*Cart)`, `*(Cart)`).
fn _element_type_go<'a, D: Doc>(ty: &Node<'a, D>) -> Option<Node<'a, D>> {
  let inner = |n: &Node<'a, D>| n.children().find(|c| c.is_named() && c.kind() != "comment");
  let unparen = |mut n: Node<'a, D>| {
    while n.kind().as_ref() == "parenthesized_type" {
      n = inner(&n)?;
    }
    Some(n)
  };
  let ty = unparen(ty.clone())?;
  if ty.kind().as_ref() == "pointer_type" {
    unparen(inner(&ty)?)
  } else {
    Some(ty)
  }
}

/// The type a literal names, and the package qualifying it, when it is a
/// declared type: `Cart`, `shop.Cart`, `Box[int]`.
fn _named_type_go<'a, D: Doc>(ty: &Node<'a, D>, src: &[u8]) -> Option<(String, Option<String>)> {
  let mut ty = ty.clone();
  if ty.kind().as_ref() == "generic_type" {
    ty = ty.field("type")?;
  }
  let text = |n: &Node<'a, D>| String::from_utf8_lossy(&src[n.range()]).to_string();
  match ty.kind().as_ref() {
    "type_identifier" => Some((text(&ty), None)),
    "qualified_type" => Some((text(&ty.field("name")?), Some(text(&ty.field("package")?)))),
    _ => None,
  }
}

fn _construct_go<'a, D: Doc>(name: String, receiver: Option<String>, at: &Node<'a, D>) -> CallSite {
  CallSite {
    name,
    receiver: crate::core::bounded_receiver(receiver),
    line: at.start_pos().line() as u32 + 1,
    kind: CallKind::Construct,
    receiver_scope: ReceiverScope::None,
    imports: Vec::new(),
    arity: None,
    path_root: None,
    receiver_type: None,
    through_path: false,
    receiver_local: false,
    path_in_project: false,
  }
}

fn _call_site_from_call_go<'a, D: Doc>(node: &Node<'a, D>, src: &[u8]) -> Option<CallSite> {
  let func = node.field("function")?;
  let (name, receiver, kind) = _split_callee_go(&func, src)?;
  let line = node.start_pos().line() as u32 + 1;
  Some(CallSite {
    name,
    receiver: crate::core::bounded_receiver(receiver),
    line,
    kind,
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

fn _split_callee_go<'a, D: Doc>(
  node: &Node<'a, D>,
  src: &[u8],
) -> Option<(String, Option<String>, CallKind)> {
  let kind = node.kind();
  let kind_ref: &str = kind.as_ref();
  match kind_ref {
    "identifier" => {
      let text = String::from_utf8_lossy(&src[node.range()]).to_string();
      // Built-in `new(T)` is a constructor-like call in Go; tree-sitter
      // models it as a regular call_expression with `function = identifier "new"`.
      // Leave classification as Call — Go has no per-type constructor.
      Some((text, None, CallKind::Call))
    }
    "selector_expression" => {
      let field = node.field("field")?;
      let operand = node.field("operand");
      let name = String::from_utf8_lossy(&src[field.range()]).to_string();
      let receiver = operand.map(|o| collapse_ws(&String::from_utf8_lossy(&src[o.range()])));
      Some((name, receiver, CallKind::Call))
    }
    "index_expression" | "parenthesized_expression" => {
      let inner = node
        .field("operand")
        .or_else(|| node.children().find(|c| c.is_named()))?;
      _split_callee_go(&inner, src)
    }
    _ => {
      let raw = String::from_utf8_lossy(&src[node.range()]).to_string();
      let collapsed = collapse_ws(&raw);
      if collapsed.is_empty() {
        return None;
      }
      let name = collapsed
        .rsplit('.')
        .next()
        .unwrap_or(&collapsed)
        .split('[')
        .next()
        .unwrap_or(&collapsed)
        .trim()
        .to_string();
      if name.is_empty() {
        return None;
      }
      Some((name, None, CallKind::Call))
    }
  }
}

#[cfg(test)]
mod receiver_tests {
  use super::receiver_type;

  #[test]
  fn the_receiver_type_is_read_from_the_signature() {
    for (sig, want) in [
      ("func (s *Server) listen()", Some("Server")),
      ("func (s Server) Value() int", Some("Server")),
      ("func (*Server) Stop()", Some("Server")),
      ("func (b *Box[K, V]) Get() V", Some("Box")),
      ("func ( s *Server, ) listen()", Some("Server")),
      ("func (s*Server) Ping()", Some("Server")),
      ("func (s (*Server)) Ping()", Some("Server")),
      ("func (s (Box[T])) Get() T", Some("Box")),
      ("func plain()", None),
    ] {
      assert_eq!(receiver_type(sig).as_deref(), want, "{sig}");
    }
  }
}
