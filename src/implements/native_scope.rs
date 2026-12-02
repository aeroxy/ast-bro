use super::{cpp_aliases, BaseRef, HierarchyImports, Lookup, Spelling, TypeEntry};
use crate::core::{Declaration, DeclarationKind, ParseResult};
use crate::type_reference::TypeReference;
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Index {
  cpp: Heads,
  ruby: Heads,
  ruby_scopes: HashMap<(usize, usize), Vec<String>>,
}

type Heads = HashMap<String, Vec<Site>>;

struct Site {
  file: usize,
  byte: usize,
}

impl Index {
  pub(super) fn new(results: &[ParseResult]) -> Self {
    let mut index = Self::default();
    for (file, result) in results.iter().enumerate() {
      if matches!(result.language, "cpp" | "ruby") {
        index.collect(file, result.language, &result.declarations, &mut Vec::new());
      }
    }
    index
  }

  /// Resolves a qualified source spelling from its language's enclosing scopes.
  pub(super) fn resolve(
    &self,
    lookup: &Lookup<'_, '_>,
    written: &str,
    spelling: &Spelling,
  ) -> Option<BaseRef> {
    let from = &lookup.types[lookup.from];
    let rooted = written.trim_start().starts_with("::");
    if from.lang == "cpp" {
      let head = spelling.reference.segments.first()?;
      let owner = from
        .owner
        .map_or(from.package.as_str(), |i| lookup.types[i].qname.as_str());
      let lexical = (!rooted)
        .then(|| lookup.inherited_lexical_binding(head, 0))
        .flatten();
      if let HierarchyImports::Cpp { aliases, .. } =
        &lookup.imports.results[from.file].hierarchy_imports
      {
        let binding = |head: &[String], at| self.cpp_head(lookup, from, head, at);
        if let Some(reference) =
          cpp_aliases::expand(aliases, written, owner, from.decl.start_byte, binding)
        {
          return Some(lookup.absolute_type(Spelling {
            reference,
            ..spelling.clone()
          }));
        }
      }
      if let Some((_, members)) = lexical {
        return Some(lookup.nested_type(members, spelling.clone()));
      }
    }
    if !matches!(from.lang, "cpp" | "ruby")
      || (!rooted && (spelling.reference.segments.len() < 2 || !written.contains("::")))
    {
      return None;
    }

    let mut spelling = spelling.clone();
    if !rooted {
      let head = &spelling.reference.segments[0];
      if let Some(scope) = self.enclosing_scope(lookup, from, head) {
        let mut absolute = TypeReference::parse(scope);
        absolute.segments.extend(spelling.reference.segments);
        absolute.arities.extend(spelling.reference.arities);
        spelling.reference = absolute;
      }
    }
    if from.lang == "cpp" {
      return Some(lookup.absolute_type(spelling));
    }

    let qname = spelling.reference.segments.join(".");
    let mut candidates = lookup.candidates(&spelling.reference);
    candidates.retain(|&candidate| lookup.types[candidate].qname == qname);
    Some(lookup.finish(candidates, spelling))
  }

  fn cpp_head(
    &self,
    lookup: &Lookup<'_, '_>,
    from: &TypeEntry<'_>,
    path: &[String],
    at: usize,
  ) -> Option<Vec<String>> {
    let full = path.join(".");
    if head_is_visible(&self.cpp, from, &full, at) {
      return Some(path.to_vec());
    }
    let (name, scope) = path.split_last()?;
    let owner_name = scope.last()?;
    let owner_path = scope.join(".");
    let owner = lookup.index.get(owner_name)?.iter().copied().find(|&i| {
      let ty = &lookup.types[i];
      ty.lang == "cpp" && ty.file == from.file && ty.qname == owner_path && ty.decl.start_byte < at
    })?;
    let members = lookup.member_types_at(owner, name, 0, at);
    if let [member] = members.as_slice() {
      return Some(TypeReference::parse(&lookup.types[*member].qname).segments);
    }
    None
  }

  fn enclosing_scope<'a>(
    &'a self,
    lookup: &'a Lookup<'_, '_>,
    from: &'a TypeEntry<'_>,
    head: &str,
  ) -> Option<&'a str> {
    if from.lang == "ruby" {
      let scopes = self.ruby_scopes.get(&(from.file, from.decl.start_byte))?;
      scopes
        .iter()
        .rev()
        .map(String::as_str)
        .find(|scope| visible(&self.ruby, from, scope, head))
    } else {
      let scope = from.owner.map_or(from.package.as_str(), |owner| {
        lookup.types[owner].qname.as_str()
      });
      std::iter::successors(Some(scope), |scope| {
        scope.rsplit_once('.').map(|(outer, _)| outer)
      })
      .find(|scope| visible(&self.cpp, from, scope, head))
    }
  }

  fn collect(
    &mut self,
    file: usize,
    language: &str,
    declarations: &[Declaration],
    scopes: &mut Vec<String>,
  ) {
    use DeclarationKind::*;
    for declaration in declarations {
      let scopes_the_body = matches!(
        declaration.kind,
        Namespace | Class | Struct | Interface | Record | Enum | Delegate
      );
      if language == "ruby" && !declaration.bases.is_empty() {
        self
          .ruby_scopes
          .insert((file, declaration.start_byte), scopes.clone());
      }

      if scopes_the_body
        || (language == "ruby" && declaration.native_kind.as_deref() == Some("constant"))
      {
        let ruby_absolute = language == "ruby" && declaration.name.starts_with("::");
        let parent = (!ruby_absolute)
          .then(|| scopes.last().map(String::as_str))
          .flatten()
          .unwrap_or_default();
        let segments = TypeReference::parse(&declaration.name).segments;
        let mut name = parent.to_string();
        for (index, segment) in segments.iter().enumerate() {
          name = join(&name, segment);
          if index + 1 == segments.len() || language == "cpp" && declaration.kind == Namespace {
            let heads = if language == "cpp" {
              &mut self.cpp
            } else {
              &mut self.ruby
            };
            heads.entry(name.clone()).or_default().push(Site {
              file,
              byte: declaration.start_byte,
            });
          }
        }
        if scopes_the_body {
          scopes.push(name);
          self.collect(file, language, &declaration.children, scopes);
          scopes.pop();
          continue;
        }
      }
      self.collect(file, language, &declaration.children, scopes);
    }
  }
}

fn visible(heads: &Heads, from: &TypeEntry<'_>, scope: &str, head: &str) -> bool {
  head_is_visible(heads, from, &join(scope, head), from.decl.start_byte)
}

fn head_is_visible(heads: &Heads, from: &TypeEntry<'_>, name: &str, at: usize) -> bool {
  let local = has_unnamed_scope(from.lang, name);
  heads.get(name).is_some_and(|sites| {
    sites.iter().any(|site| {
      if site.file == from.file {
        site.byte < at
      } else {
        !local
      }
    })
  })
}

pub(super) fn cpp_type_visible(candidate: &TypeEntry<'_>, from: &TypeEntry<'_>) -> bool {
  cpp_type_visible_at(candidate, from, from.decl.start_byte)
}

pub(super) fn cpp_type_visible_at(
  candidate: &TypeEntry<'_>,
  from: &TypeEntry<'_>,
  at: usize,
) -> bool {
  if candidate.file == from.file {
    candidate.decl.start_byte < at
  } else {
    !has_unnamed_scope("cpp", &candidate.qname)
  }
}

fn has_unnamed_scope(language: &str, path: &str) -> bool {
  language == "cpp" && path.split('.').any(|name| name == "?")
}

fn join(scope: &str, name: &str) -> String {
  if scope.is_empty() {
    name.to_string()
  } else {
    format!("{scope}.{name}")
  }
}
