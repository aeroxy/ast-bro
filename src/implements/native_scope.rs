use super::{cpp_scope, BaseRef, Lookup, Spelling};
use crate::core::{Declaration, DeclarationKind, ParseResult};
use crate::type_reference::TypeReference;
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Index {
  cpp: Heads,
  pub(super) cpp_includes: cpp_scope::Includes,
  ruby: Heads,
  ruby_scopes: HashMap<(usize, usize), Vec<String>>,
}

type Heads = HashMap<String, Vec<Site>>;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Site {
  pub(super) file: usize,
  pub(super) byte: usize,
}

impl Index {
  pub(super) fn new(results: &[ParseResult]) -> Self {
    let mut index = Self {
      cpp_includes: cpp_scope::Includes::new(results),
      ..Self::default()
    };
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
      return cpp_scope::resolve(self, lookup, rooted, spelling);
    }
    if from.lang != "ruby"
      || (!rooted && (spelling.reference.segments.len() < 2 || !written.contains("::")))
    {
      return None;
    }

    let mut spelling = spelling.clone();
    if !rooted {
      let head = &spelling.reference.segments[0];
      let scope = self
        .ruby_scopes
        .get(&(from.file, from.decl.start_byte))
        .into_iter()
        .flatten()
        .rev()
        .find(|scope| {
          head_is_visible(
            &self.ruby,
            from.file,
            from.decl.start_byte,
            &join(scope, head),
            false,
          )
        });
      if let Some(scope) = scope {
        let mut absolute = TypeReference::parse(scope);
        absolute.segments.extend(spelling.reference.segments);
        absolute.arities.extend(spelling.reference.arities);
        spelling.reference = absolute;
      }
    }
    let qname = spelling.reference.segments.join(".");
    let mut candidates = lookup.candidates(&spelling.reference);
    candidates.retain(|&candidate| lookup.types[candidate].qname == qname);
    Some(lookup.finish(candidates, spelling))
  }

  pub(super) fn cpp_namespace_visible(&self, path: &str, site: Site) -> bool {
    head_is_visible(
      &self.cpp,
      site.file,
      site.byte,
      path,
      in_unnamed_namespace(path),
    )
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
          if language == "cpp" && declaration.kind == Namespace
            || language == "ruby" && index + 1 == segments.len()
          {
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

fn head_is_visible(heads: &Heads, file: usize, byte: usize, name: &str, local: bool) -> bool {
  heads.get(name).is_some_and(|sites| {
    sites.iter().any(|site| {
      if site.file == file {
        site.byte < byte
      } else {
        !local
      }
    })
  })
}

pub(super) fn in_unnamed_namespace(path: &str) -> bool {
  path.split('.').any(|name| name == "?")
}

pub(super) fn join(scope: &str, name: &str) -> String {
  if scope.is_empty() {
    name.to_string()
  } else {
    format!("{scope}.{name}")
  }
}
