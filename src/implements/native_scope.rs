use super::{cpp_scope, BaseRef, HierarchyImports, Lookup, Spelling};
use crate::core::{Declaration, DeclarationKind, ParseResult};
use crate::deps::extract::cpp_aliases::{Alias, TransparentNamespace, UsingDirective};
use crate::type_reference::TypeReference;
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Index {
  cpp: Heads,
  pub(super) cpp_includes: cpp_scope::Includes,
  pub(super) cpp_aliases: HashMap<(String, String), Vec<(usize, Alias)>>,
  pub(super) cpp_transparent: HashMap<String, Vec<(usize, TransparentNamespace)>>,
  pub(super) cpp_using_directives_by_file: HashMap<(usize, String), Vec<UsingDirective>>,
  pub(super) cpp_using_directives_dedup:
    HashMap<String, Vec<(UsingDirective, std::collections::HashSet<usize>)>>,
  ruby: Heads,
  ruby_constants: HashMap<String, Vec<Site>>,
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
      if let HierarchyImports::Cpp { scope, .. } = &result.hierarchy_imports {
        for alias in &scope.aliases {
          index
            .cpp_aliases
            .entry((alias.scope.clone(), alias.name.clone()))
            .or_default()
            .push((file, alias.clone()));
        }
        for ns in &scope.transparent_namespaces {
          index
            .cpp_transparent
            .entry(ns.parent.clone())
            .or_default()
            .push((file, ns.clone()));
        }
        for directive in &scope.using_directives {
          index
            .cpp_using_directives_by_file
            .entry((file, directive.scope.clone()))
            .or_default()
            .push(directive.clone());
          let dedup = index
            .cpp_using_directives_dedup
            .entry(directive.scope.clone())
            .or_default();
          if let Some((_, files)) = dedup.iter_mut().find(|(d, _)| {
            d.rooted == directive.rooted && d.target.segments == directive.target.segments
          }) {
            files.insert(file);
          } else {
            dedup.push((directive.clone(), std::collections::HashSet::from([file])));
          }
        }
      }
    }
    index
  }

  pub(super) fn resolve_cpp(
    &self,
    lookup: &Lookup<'_, '_>,
    written: &str,
    spelling: Spelling,
  ) -> BaseRef {
    let rooted = written.trim_start().starts_with("::");
    cpp_scope::resolve(self, lookup, rooted, spelling)
  }

  /// Resolve bare, relative-qualified, and `::`-rooted Ruby superclass references.
  pub(super) fn resolve_ruby(
    &self,
    lookup: &Lookup<'_, '_>,
    written: &str,
    spelling: Spelling,
  ) -> BaseRef {
    let from = &lookup.types[lookup.from];
    let rooted = written.trim_start().starts_with("::");

    if !rooted && spelling.reference.segments.len() == 1 {
      let name = &spelling.reference.segments[0];
      // 1. Nested constants declared in or inherited by enclosing classes.
      if let Some(members) = lookup.inherited_lexical_member(name) {
        return lookup.finish(members, spelling);
      }
      // 2. Lexical enclosing modules/classes innermost-first, then top-level global scope.
      let scopes = self
        .ruby_scopes
        .get(&(from.file, from.decl.start_byte))
        .map(Vec::as_slice)
        .unwrap_or(&[]);
      let walked = lookup.candidates(&spelling.reference);
      for scope in scopes
        .iter()
        .rev()
        .map(String::as_str)
        .chain(std::iter::once(""))
      {
        let qname = join(scope, name);
        let hits: Vec<usize> = walked
          .iter()
          .copied()
          .filter(|&c| lookup.types[c].qname == qname)
          .collect();
        if !hits.is_empty() {
          return lookup.finish(hits, spelling);
        }
      }
      // 3. Fallback to walked Ruby types of this simple name (e.g. from `include M`).
      return lookup.finish(walked, spelling);
    }

    let original = spelling.clone();
    let mut spelling = spelling;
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
    if candidates.is_empty() {
      // Try inherited Ruby constants along the resolved owner chain (`class Child < Parent; class D < Child::Inner` or `::Child::Inner`).
      let segs = &spelling.reference.segments;
      for split in (1..segs.len()).rev() {
        let owner_qname = segs[..split].join(".");
        let owner_name = &segs[split - 1];
        let mut owners: Vec<_> = lookup
          .index
          .get_exact(owner_name)
          .iter()
          .copied()
          .filter(|&i| lookup.types[i].lang == "ruby" && lookup.types[i].qname == owner_qname)
          .map(|i| lookup.types[i].identity)
          .collect();
        owners.sort_unstable();
        owners.dedup();
        if owners.is_empty() {
          continue;
        }
        for seg in &segs[split..] {
          owners = owners
            .into_iter()
            .flat_map(|owner| lookup.member_types(owner, seg))
            .collect();
          owners.sort_unstable();
          owners.dedup();
          if owners.is_empty() {
            break;
          }
        }
        if !owners.is_empty() {
          candidates = owners;
          break;
        }
      }
    }
    if candidates.is_empty() {
      let walked = lookup.candidates(&original.reference);
      if !rooted {
        // Fall back to suffix matching when a walked type matches the written qualifier
        // (e.g. `include P; class D < Q::R` even if an unrelated `module Q` exists), and
        // otherwise report same-language walked candidates as ambiguous rather than
        // silently dropping edges through included modules or constant aliases (`Al = P`).
        let suffix_matches: Vec<usize> = walked
          .iter()
          .copied()
          .filter(|&c| {
            super::_qualifiers_agree(
              &lookup.types[c],
              lookup.imports,
              &original.reference.segments,
            )
          })
          .collect();
        if !suffix_matches.is_empty() {
          return lookup.finish(suffix_matches, original);
        }
        if !walked.is_empty() {
          return BaseRef::Several {
            candidates: walked,
            outside: vec![spelling],
          };
        }
      } else if !walked.is_empty()
        && spelling
          .reference
          .segments
          .first()
          .is_some_and(|head| self.ruby_constants.contains_key(head))
      {
        return BaseRef::Several {
          candidates: walked,
          outside: vec![spelling],
        };
      }
    }
    lookup.finish(candidates, spelling)
  }

  pub(super) fn cpp_namespace_in_file(&self, path: &str, site: Site) -> bool {
    self.cpp.get(path).is_some_and(|sites| {
      sites
        .iter()
        .any(|s| s.file == site.file && s.byte < site.byte)
    })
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

  pub(super) fn cpp_namespace_in_tu(&self, path: &str, site: Site) -> bool {
    let local = in_unnamed_namespace(path);
    self.cpp.get(path).is_some_and(|sites| {
      sites.iter().any(|s| {
        if s.file == site.file {
          s.byte < site.byte
        } else {
          !local && self.cpp_includes.contains(site, s.file)
        }
      })
    })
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
        for segment in &segments {
          let trimmed = segment.trim();
          let seg = if language == "cpp" && declaration.kind == Namespace {
            trimmed
              .strip_prefix("inline")
              .filter(|rest| rest.starts_with(char::is_whitespace))
              .map(str::trim)
              .unwrap_or(trimmed)
          } else {
            segment.as_str()
          };
          name = join(&name, seg);
          if (language == "cpp" && declaration.kind == Namespace) || language == "ruby" {
            let heads = if language == "cpp" {
              &mut self.cpp
            } else {
              &mut self.ruby
            };
            heads.entry(name.clone()).or_default().push(Site {
              file,
              byte: declaration.start_byte,
            });
            if language == "ruby" && declaration.native_kind.as_deref() == Some("constant") {
              self
                .ruby_constants
                .entry(name.clone())
                .or_default()
                .push(Site {
                  file,
                  byte: declaration.start_byte,
                });
            }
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
