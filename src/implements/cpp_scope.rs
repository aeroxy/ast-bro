use super::native_scope::{in_unnamed_namespace, join, Index, Site};
use super::{
  _is_cpp_forward_decl, _nearest_source_root, _prefer_cpp_definition, BaseRef, HierarchyImports,
  Lookup, Spelling, TypeEntry,
};
use crate::core::ParseResult;
use crate::deps::extract::cpp_aliases::{Alias, ScopeBindings};
use crate::file_filter::file_identity;
use crate::type_reference::{normalize_type_name, TypeReference};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

enum Binding<'a> {
  Scope(Scope),
  Alias(&'a Alias, Site),
}

#[derive(Clone, Eq, PartialEq, Hash)]
enum Scope {
  Namespace(String),
  Type(usize),
  External(String),
}

#[derive(Clone, Copy, Eq, PartialEq, Hash)]
struct Suffix<'a> {
  segments: &'a [String],
  site: Site,
  alias: Option<Site>,
}

/// Keep elements matching `pred` when at least one does; leave `items` untouched otherwise.
fn narrow<T>(items: &mut Vec<T>, pred: impl Fn(&T) -> bool) {
  if items.iter().any(&pred) {
    items.retain(pred);
  }
}

fn is_template_specialization(ty: &TypeEntry<'_>) -> bool {
  ty.lang == "cpp" && ty.decl.name.contains('<')
}

pub(super) fn resolve(
  namespaces: &Index,
  lookup: &Lookup<'_, '_>,
  rooted: bool,
  spelling: Spelling,
) -> BaseRef {
  let from = &lookup.types[lookup.from];
  let site = Site {
    file: from.file,
    byte: from.decl.start_byte,
  };
  let scope = from.owner.map_or_else(
    || {
      from
        .qname
        .rsplit_once('.')
        .map_or(from.package.as_str(), |(parent, _)| parent)
    },
    |owner| &lookup.types[owner].qname,
  );
  let resolver = Resolver { namespaces, lookup };
  let Some((head, tail)) = spelling.reference.segments.split_first() else {
    return BaseRef::None;
  };
  let mut bindings = resolver.lexical(scope, rooted, head, site);
  if bindings.is_empty() {
    if !rooted {
      return resolver.suffix_fallback(&spelling, site);
    }
    bindings.push((Binding::Scope(Scope::External(head.clone())), true));
  }
  resolver.follow(bindings, tail, site, rooted, &spelling)
}

struct Resolver<'q, 'r> {
  namespaces: &'q Index,
  lookup: &'q Lookup<'q, 'r>,
}

impl<'q, 'r> Resolver<'q, 'r> {
  /// Follow each qualifier in the scope its preceding name selected.
  fn follow(
    &self,
    heads: Vec<(Binding<'q>, bool)>,
    tail: &[String],
    site: Site,
    rooted: bool,
    spelling: &Spelling,
  ) -> BaseRef {
    let remaining = vec![Suffix {
      segments: tail,
      site,
      alias: None,
    }];
    let mut pending: Vec<_> = heads
      .into_iter()
      .map(|(head, auth)| (head, auth, remaining.clone()))
      .collect();
    let mut types = Vec::new();
    let mut auth_outside = Vec::new();
    let mut spec_outside = Vec::new();
    let mut visited = HashSet::new();
    while let Some((binding, auth, mut remaining)) = pending.pop() {
      let scope = match binding {
        Binding::Scope(scope) => scope,
        Binding::Alias(alias, declaration) => {
          if remaining
            .iter()
            .any(|frame| frame.alias == Some(declaration))
          {
            continue;
          }
          let Some((head, tail)) = alias.target.segments.split_first() else {
            continue;
          };
          let mut bindings = self.lexical(&alias.scope, alias.rooted, head, declaration);
          if bindings.is_empty() {
            bindings.push((Binding::Scope(Scope::External(head.clone())), auth));
          }
          remaining.push(Suffix {
            segments: tail,
            site: declaration,
            alias: Some(declaration),
          });
          push_bindings(&mut pending, bindings, remaining);
          continue;
        }
      };

      // Completed targets release their alias before lookup resumes at the use site.
      while remaining
        .last()
        .is_some_and(|frame| frame.segments.is_empty())
      {
        remaining.pop();
      }
      if (!pending.is_empty() || !visited.is_empty())
        && !visited.insert((scope.clone(), auth, remaining.clone()))
      {
        continue;
      }
      if let Some(frame) = remaining.last_mut() {
        let name = &frame.segments[0];
        frame.segments = &frame.segments[1..];
        let bindings = self
          .child(scope, name, frame.site)
          .into_iter()
          .map(|b| (b, auth))
          .collect();
        push_bindings(&mut pending, bindings, remaining);
      } else {
        match scope {
          Scope::Type(index) if index != self.lookup.from => {
            for def in self.definitions_for(index, site) {
              if def != self.lookup.from {
                types.push(def);
              }
            }
          }
          Scope::External(path) => {
            if auth {
              auth_outside.push(path);
            } else {
              spec_outside.push(path);
            }
          }
          _ => {}
        }
      }
    }

    types.sort_unstable();
    types.dedup();
    if types.len() > 1 {
      self.narrow_cpp_candidates(&mut types, site);
    }
    let outside_paths = if !types.is_empty() || !auth_outside.is_empty() {
      auth_outside
    } else if !rooted {
      let walked = self.lookup.candidates(&spelling.reference);
      if walked.iter().any(|&c| {
        super::_qualifiers_agree(
          &self.lookup.types[c],
          self.lookup.imports,
          &spelling.reference.segments,
        )
      }) {
        return self.suffix_fallback(spelling, site);
      }
      spec_outside
    } else {
      spec_outside
    };
    let mut outside: Vec<_> = outside_paths
      .into_iter()
      .map(|path| Spelling {
        reference: TypeReference::parse(&path),
        ..spelling.clone()
      })
      .collect();
    outside.sort_by(|a, b| a.reference.segments.cmp(&b.reference.segments));
    outside.dedup();
    match (types.is_empty(), outside.len()) {
      (true, 0) => BaseRef::None,
      (_, 0) => self.lookup.finish(types, spelling.clone()),
      (true, 1) => BaseRef::External(outside.pop().unwrap()),
      _ => BaseRef::Several {
        candidates: types,
        outside,
      },
    }
  }

  /// Fallback for an unbound non-rooted C++ reference (e.g. via an unmodeled macro
  /// or suffix qualifier): prefer matching suffix declarations in the same TU or
  /// enclosing namespace, otherwise keep the reference external.
  fn suffix_fallback(&self, spelling: &Spelling, site: Site) -> BaseRef {
    let mut live = self.lookup.candidates(&spelling.reference);
    _prefer_cpp_definition(self.lookup.types, self.lookup.imports, &mut live);
    if spelling.reference.segments.len() > 1 {
      live.retain(|&c| {
        super::_qualifiers_agree(
          &self.lookup.types[c],
          self.lookup.imports,
          &spelling.reference.segments,
        )
      });
    } else {
      live.retain(|&c| self.lookup.types[c].owner.is_none());
    }
    if live.is_empty() {
      return BaseRef::External(spelling.clone());
    }
    if live.len() > 1 {
      self.narrow_cpp_candidates(&mut live, site);
    }
    let package = &self.lookup.types[self.lookup.from].package;
    if live.len() > 1 && !package.is_empty() {
      let depth = |c: &usize| {
        let p = &self.lookup.types[*c].package;
        let encloses = p.is_empty()
          || p == package
          || (package.len() > p.len()
            && package.starts_with(p.as_str())
            && package.as_bytes()[p.len()] == b'.');
        encloses.then(|| p.split('.').filter(|s| !s.is_empty()).count())
      };
      if let Some(innermost) = live.iter().filter_map(depth).max() {
        narrow(&mut live, |c| depth(c) == Some(innermost));
      }
    }
    self.lookup.finish(live, spelling.clone())
  }

  fn narrow_cpp_candidates(&self, types: &mut Vec<usize>, at: Site) {
    _prefer_cpp_definition(self.lookup.types, self.lookup.imports, types);
    narrow(types, |&i| {
      self.lookup.types[i].file == at.file || self.visible_from_include(i, at)
    });
    // Prefer a same-file definition over an included header only when the same-file
    // candidate is not a template specialization (so a specialization in `format.h`
    // does not hide the primary template in included `base.h`).
    let has_same_file_primary = types.iter().any(|&i| {
      let ty = &self.lookup.types[i];
      ty.file == at.file && !is_template_specialization(ty)
    });
    if has_same_file_primary {
      narrow(types, |&i| self.lookup.types[i].file == at.file);
    }
    _nearest_source_root(self.lookup, &[], types);
  }

  fn lexical(&self, scope: &str, rooted: bool, name: &str, at: Site) -> Vec<(Binding<'q>, bool)> {
    if rooted {
      let in_tu = self.namespace_child("", name, at, true);
      let bindings = if !in_tu.is_empty() {
        in_tu
      } else {
        self.namespace_child("", name, at, false)
      };
      return bindings.into_iter().map(|b| (b, true)).collect();
    }
    let mut speculative = Vec::new();
    let scopes = std::iter::successors(Some(scope), |scope| {
      (!scope.is_empty()).then(|| scope.rsplit_once('.').map_or("", |(parent, _)| parent))
    });
    for scope in scopes {
      let owner_name = scope.rsplit('.').next().unwrap_or_default();
      let local_owner = self.named_types(owner_name).find(|&index| {
        let ty = &self.lookup.types[index];
        ty.file == at.file
          && ty.qname == scope
          && ty.decl.start_byte < at.byte
          && !self.is_forward_decl(index)
      });
      if let Some(owner) = local_owner {
        let members = self.members(owner, name, at);
        if !members.is_empty() {
          return members.into_iter().map(|b| (b, true)).collect();
        }
        continue;
      }
      if !scope.is_empty() && !self.namespaces.cpp_namespace_in_file(scope, at) {
        let mut ext_owners: Vec<_> = self
          .named_types(owner_name)
          .filter(|&index| {
            let ty = &self.lookup.types[index];
            ty.file != at.file
              && ty.qname == scope
              && !in_unnamed_namespace(scope)
              && !self.is_forward_decl(index)
          })
          .collect();
        narrow(&mut ext_owners, |&index| {
          self.visible_from_include(index, at)
        });
        _nearest_source_root(self.lookup, &[], &mut ext_owners);
        let mut members = Vec::new();
        for owner in ext_owners {
          members.extend(self.members(owner, name, at));
        }
        if !members.is_empty() {
          return members.into_iter().map(|b| (b, true)).collect();
        }
      }
      let tu = self.namespace_child(scope, name, at, true);
      if !tu.is_empty() {
        let authoritative = tu.iter().any(|b| match b {
          Binding::Alias(_, _) | Binding::Scope(Scope::Type(_)) => true,
          Binding::Scope(Scope::Namespace(path)) => self.namespaces.cpp_namespace_in_file(path, at),
          Binding::Scope(Scope::External(_)) => false,
        });
        if authoritative {
          if speculative.is_empty() {
            return tu.into_iter().map(|b| (b, true)).collect();
          }
          speculative.extend(tu.into_iter().map(|b| (b, true)));
          return speculative;
        }
        speculative.extend(tu.into_iter().map(|b| (b, false)));
      }
      for b in self.namespace_child(scope, name, at, false) {
        speculative.push((b, false));
      }
    }
    speculative
  }

  fn child(&self, scope: Scope, name: &str, at: Site) -> Vec<Binding<'q>> {
    let (parent, children) = match scope {
      Scope::Namespace(path) => {
        let children = self.namespace_child(&path, name, at, false);
        (path, children)
      }
      Scope::Type(owner) => {
        let children = self.members(owner, name, at);
        (self.lookup.types[owner].qname.clone(), children)
      }
      Scope::External(path) => return vec![Binding::Scope(Scope::External(join(&path, name)))],
    };
    if children.is_empty() {
      return vec![Binding::Scope(Scope::External(join(&parent, name)))];
    }
    children
  }

  fn namespace_child(
    &self,
    scope: &str,
    name: &str,
    at: Site,
    in_tu_only: bool,
  ) -> Vec<Binding<'q>> {
    let mut visited = HashSet::new();
    self.namespace_child_in(scope, name, at, in_tu_only, &mut visited)
  }

  fn namespace_child_in(
    &self,
    scope: &str,
    name: &str,
    at: Site,
    in_tu_only: bool,
    visited: &mut HashSet<String>,
  ) -> Vec<Binding<'q>> {
    if !visited.insert(scope.to_string()) {
      return Vec::new();
    }
    if let Some(alias) = self.alias_in(scope, name, at, in_tu_only) {
      return vec![alias];
    }
    let path = join(scope, name);
    let mut types = Vec::new();
    for index in self.named_types(name) {
      let ty = &self.lookup.types[index];
      if ty.owner.is_none()
        && ty.qname == path
        && (ty.file == at.file && ty.decl.start_byte < at.byte
          || ty.file != at.file
            && !in_unnamed_namespace(&path)
            && (!in_tu_only || self.visible_from_include(index, at)))
      {
        types.extend(self.definitions_for(index, at));
      }
    }
    // If TU-only lookup found only template specialization(s) (e.g. `formatter<int>`
    // in a header whose `#include` of the primary template wasn't resolved), also
    // include any walked primary template of the same qualified name so it is not hidden.
    if in_tu_only
      && !types.is_empty()
      && types
        .iter()
        .all(|&i| is_template_specialization(&self.lookup.types[i]))
    {
      for index in self.named_types(name) {
        let ty = &self.lookup.types[index];
        if ty.owner.is_none()
          && ty.qname == path
          && !is_template_specialization(ty)
          && !self.is_forward_decl(index)
          && (!in_unnamed_namespace(&path) || ty.file == at.file)
          && (ty.file != at.file || ty.decl.start_byte < at.byte)
        {
          types.push(index);
        }
      }
    }
    types.sort_unstable();
    types.dedup();
    if types.len() > 1 {
      self.narrow_cpp_candidates(&mut types, at);
    }
    if !types.is_empty() {
      return types
        .into_iter()
        .map(|index| Binding::Scope(Scope::Type(index)))
        .collect();
    }
    let visible = if in_tu_only {
      self.namespaces.cpp_namespace_in_tu(&path, at)
    } else {
      self.namespaces.cpp_namespace_visible(&path, at)
    };
    if visible {
      return vec![Binding::Scope(Scope::Namespace(path))];
    }
    // Search transparent (inline and unnamed) child namespaces of `scope`.
    if let Some(children) = self.namespaces.cpp_transparent.get(scope) {
      let mut found = Vec::new();
      for (file, ns) in children {
        let ok = if ns.unnamed {
          *file == at.file && ns.declared_at < at.byte
        } else if *file == at.file {
          ns.declared_at < at.byte
        } else {
          !in_tu_only || self.namespaces.cpp_includes.contains(at, *file)
        };
        if ok {
          found.extend(self.namespace_child_in(&ns.child, name, at, in_tu_only, visited));
        }
      }
      if !found.is_empty() {
        return found;
      }
    }
    // Search namespaces nominated by `using namespace <target>;` in `scope`.
    // Use per-file lookup for `at.file` and deduplicated targets across other files so
    // thousands of files repeating `using namespace std;` are checked once per unique target.
    let mut found = Vec::new();
    if let Some(local_dirs) = self
      .namespaces
      .cpp_using_directives_by_file
      .get(&(at.file, scope.to_string()))
    {
      for dir in local_dirs {
        if dir.declared_at >= at.byte {
          continue;
        }
        let target_path = self.resolve_using_directive_target(scope, dir, at);
        found.extend(self.namespace_child_in(&target_path, name, at, in_tu_only, visited));
      }
    }
    if found.is_empty() {
      if let Some(dedup_dirs) = self.namespaces.cpp_using_directives_dedup.get(scope) {
        let has_includes = !in_tu_only || self.namespaces.cpp_includes.has_includes(at);
        if has_includes {
          for (dir, files) in dedup_dirs {
            let visible_other = if in_tu_only {
              if files.len() <= 32 {
                files
                  .iter()
                  .any(|&f| f != at.file && self.namespaces.cpp_includes.contains(at, f))
              } else {
                self
                  .namespaces
                  .cpp_includes
                  .any_reachable(at, |h| files.contains(&h))
              }
            } else {
              files.len() > usize::from(files.contains(&at.file))
            };
            if !visible_other {
              continue;
            }
            let target_path = self.resolve_using_directive_target(scope, dir, at);
            found.extend(self.namespace_child_in(&target_path, name, at, in_tu_only, visited));
          }
        }
      }
    }
    if !found.is_empty() {
      return found;
    }
    Vec::new()
  }

  fn resolve_using_directive_target(
    &self,
    scope: &str,
    dir: &crate::deps::extract::cpp_aliases::UsingDirective,
    at: Site,
  ) -> String {
    if dir.rooted || scope.is_empty() {
      dir.target.segments.join(".")
    } else {
      let tail = dir.target.segments.join(".");
      std::iter::successors(Some(scope), |s| {
        (!s.is_empty()).then(|| s.rsplit_once('.').map_or("", |(p, _)| p))
      })
      .map(|prefix| join(prefix, &tail))
      .find(|cand| self.namespaces.cpp_namespace_visible(cand, at))
      .unwrap_or(tail)
    }
  }

  fn members(&self, start: usize, name: &str, at: Site) -> Vec<Binding<'q>> {
    let mut bindings = Vec::new();
    let mut seen = HashSet::new();
    let mut pending = self.definitions_for(start, at);
    let starts: HashSet<usize> = pending.iter().copied().collect();
    while let Some(owner) = pending.pop() {
      if !seen.insert(owner) {
        continue;
      }
      let ty = &self.lookup.types[owner];
      let site = Site {
        file: ty.file,
        byte: if ty.file == at.file {
          at.byte
        } else {
          usize::MAX
        },
      };
      let before = bindings.len();
      if normalize_type_name(&ty.decl.name) == name && owner != self.lookup.from {
        bindings.push(Binding::Scope(Scope::Type(owner)));
      }
      bindings.extend(self.alias(&ty.qname, name, site));
      for index in self.named_types(name) {
        let member = &self.lookup.types[index];
        if member.owner == Some(owner)
          && member.decl.start_byte < site.byte
          && (starts.contains(&owner) || member.decl.visibility != "private")
        {
          for def in self.definitions_for(index, at) {
            bindings.push(Binding::Scope(Scope::Type(def)));
          }
        }
      }
      if bindings.len() == before {
        pending.extend(self.lookup.member_parents(owner));
      }
    }
    let mut types = HashSet::new();
    bindings.retain(|binding| match binding {
      Binding::Scope(Scope::Type(index)) => types.insert(*index),
      _ => true,
    });
    bindings
  }

  fn named_types(&self, name: &str) -> impl Iterator<Item = usize> + '_ {
    self
      .lookup
      .index
      .get_exact(name)
      .iter()
      .copied()
      .filter(|&index| self.lookup.types[index].lang == "cpp")
  }

  fn is_forward_decl(&self, index: usize) -> bool {
    _is_cpp_forward_decl(self.lookup.imports, &self.lookup.types[index])
  }

  /// Resolve a C++ forward declaration to its matching real definition(s) of the
  /// same qualified name, preferring the referring file, the forward declaration's
  /// own file, included headers, and the nearest source root. Falls back to the
  /// forward declaration itself only when no real definition exists in the walk.
  fn definitions_for(&self, index: usize, at: Site) -> Vec<usize> {
    if !self.is_forward_decl(index) {
      return vec![index];
    }
    let ty = &self.lookup.types[index];
    let mut definitions: Vec<_> = self
      .named_types(&normalize_type_name(&ty.decl.name))
      .filter(|&candidate| {
        let def = &self.lookup.types[candidate];
        def.qname == ty.qname
          && !self.is_forward_decl(candidate)
          && (!in_unnamed_namespace(&ty.qname) || def.file == ty.file)
          && (def.file != at.file || def.decl.start_byte < at.byte)
      })
      .collect();
    if definitions.is_empty() {
      return vec![index];
    }
    if definitions.len() > 1 {
      self.narrow_cpp_candidates(&mut definitions, at);
    }
    if definitions.len() > 1 {
      narrow(&mut definitions, |&i| {
        let def = &self.lookup.types[i];
        def.file == ty.file && !is_template_specialization(def)
      });
    }
    definitions
  }

  fn visible_from_include(&self, index: usize, at: Site) -> bool {
    let ty = &self.lookup.types[index];
    self.scope_bindings(ty.file).is_some_and(|scope| {
      scope
        .unconditional_declarations
        .contains(&ty.decl.start_byte)
        && self.namespaces.cpp_includes.contains(at, ty.file)
    })
  }

  fn scope_bindings(&self, file: usize) -> Option<&'r ScopeBindings> {
    match &self.lookup.imports.results[file].hierarchy_imports {
      HierarchyImports::Cpp { scope, .. } => Some(scope),
      _ => None,
    }
  }

  fn alias(&self, scope: &str, name: &str, at: Site) -> Option<Binding<'q>> {
    self.alias_in(scope, name, at, true)
  }

  fn alias_in(&self, scope: &str, name: &str, at: Site, in_tu_only: bool) -> Option<Binding<'q>> {
    let entries = self
      .namespaces
      .cpp_aliases
      .get(&(scope.to_string(), name.to_string()))?;
    // Prefer an alias in `at.file` before `at.byte`.
    if let Some((file, alias)) = entries
      .iter()
      .filter(|(f, a)| *f == at.file && a.declared_at < at.byte)
      .max_by_key(|(_, a)| a.declared_at)
    {
      return Some(Binding::Alias(
        alias,
        Site {
          file: *file,
          byte: alias.declared_at,
        },
      ));
    }
    // Next check included headers reachable before `at.byte`.
    if let Some((file, alias)) = entries
      .iter()
      .filter(|(f, _)| *f != at.file && self.namespaces.cpp_includes.contains(at, *f))
      .max_by_key(|(_, a)| a.declared_at)
    {
      return Some(Binding::Alias(
        alias,
        Site {
          file: *file,
          byte: alias.declared_at,
        },
      ));
    }
    // For qualified lookups into a named namespace (`lib::Base` where `lib` re-exports
    // `using d::Base;` in another walked file), allow walked-file aliases in `scope`.
    if !in_tu_only && !scope.is_empty() {
      if let Some((file, alias)) = entries.iter().find(|(f, _)| *f != at.file) {
        return Some(Binding::Alias(
          alias,
          Site {
            file: *file,
            byte: alias.declared_at,
          },
        ));
      }
    }
    None
  }
}

#[derive(Default)]
pub(super) struct Includes {
  file_count: usize,
  direct: HashMap<usize, Vec<Site>>,
  transitive: RefCell<HashMap<usize, Rc<Vec<u64>>>>,
}

impl Includes {
  pub(super) fn new(results: &[ParseResult]) -> Self {
    let files: Vec<_> = results
      .iter()
      .enumerate()
      .filter_map(|(file, result)| {
        let HierarchyImports::Cpp { scope, .. } = &result.hierarchy_imports else {
          return None;
        };
        Some((file, result, &scope.local_includes))
      })
      .collect();
    if !files.iter().any(|(_, _, includes)| !includes.is_empty()) {
      return Self::default();
    }
    let by_path: HashMap<_, _> = files
      .iter()
      .map(|(file, result, _)| (file_identity(&result.path), *file))
      .collect();
    let mut by_name: HashMap<String, Vec<(usize, Vec<String>)>> = HashMap::new();
    for (file, result, _) in &files {
      let comps: Vec<String> = file_identity(&result.path)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
      if let Some(name) = comps.last() {
        by_name
          .entry(name.clone())
          .or_default()
          .push((*file, comps));
      }
    }
    let mut direct = HashMap::new();
    for (file, result, includes) in files {
      let parent = result.path.parent();
      let from_comps: Vec<String> = file_identity(&result.path)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
      let mut edges = Vec::new();
      for include in includes {
        let target = if !include.angled {
          parent
            .and_then(|p| by_path.get(&file_identity(&p.join(&include.path))).copied())
            .or_else(|| resolve_include_suffix(&by_name, &from_comps, &include.path))
        } else {
          resolve_include_suffix(&by_name, &from_comps, &include.path)
        };
        if let Some(target_file) = target {
          edges.push(Site {
            file: target_file,
            byte: include.byte,
          });
        }
      }
      if !edges.is_empty() {
        direct.insert(file, edges);
      }
    }
    Self {
      file_count: results.len(),
      direct,
      transitive: RefCell::new(HashMap::new()),
    }
  }

  fn transitive_bits(&self, root: usize) -> Rc<Vec<u64>> {
    if let Some(cached) = self.transitive.borrow().get(&root) {
      return cached.clone();
    }
    let words = self.file_count.div_ceil(64);
    let mut bits = vec![0u64; words];
    let mut seen = vec![0u64; words];
    let mut pending = vec![root];
    bits[root / 64] |= 1u64 << (root % 64);
    seen[root / 64] |= 1u64 << (root % 64);
    while let Some(file) = pending.pop() {
      if file != root {
        if let Some(cached) = self.transitive.borrow().get(&file) {
          for (dst, src) in bits.iter_mut().zip(cached.iter()) {
            *dst |= *src;
          }
          continue;
        }
      }
      if let Some(edges) = self.direct.get(&file) {
        for edge in edges {
          let w = edge.file / 64;
          let m = 1u64 << (edge.file % 64);
          if (seen[w] & m) == 0 {
            seen[w] |= m;
            bits[w] |= m;
            pending.push(edge.file);
          }
        }
      }
    }
    let rc = Rc::new(bits);
    self.transitive.borrow_mut().insert(root, rc.clone());
    rc
  }

  pub(super) fn has_includes(&self, at: Site) -> bool {
    self
      .direct
      .get(&at.file)
      .is_some_and(|edges| edges.iter().any(|edge| edge.byte < at.byte))
  }

  pub(super) fn any_reachable(&self, at: Site, pred: impl Fn(usize) -> bool) -> bool {
    let Some(includes) = self.direct.get(&at.file) else {
      return false;
    };
    for edge in includes.iter().filter(|edge| edge.byte < at.byte) {
      if pred(edge.file) {
        return true;
      }
      let bits = self.transitive_bits(edge.file);
      for (word_idx, &word) in bits.iter().enumerate() {
        let mut w = word;
        while w != 0 {
          let tz = w.trailing_zeros() as usize;
          let h = word_idx * 64 + tz;
          if h != at.file && pred(h) {
            return true;
          }
          w &= w - 1;
        }
      }
    }
    false
  }

  pub(super) fn contains(&self, at: Site, target: usize) -> bool {
    if at.file == target {
      return true;
    }
    let Some(includes) = self.direct.get(&at.file) else {
      return false;
    };
    let w = target / 64;
    let m = 1u64 << (target % 64);
    includes
      .iter()
      .filter(|edge| edge.byte < at.byte)
      .any(|edge| {
        edge.file == target
          || self
            .transitive_bits(edge.file)
            .get(w)
            .is_some_and(|word| (word & m) != 0)
      })
  }
}

fn resolve_include_suffix(
  by_name: &HashMap<String, Vec<(usize, Vec<String>)>>,
  from_comps: &[String],
  include_path: &str,
) -> Option<usize> {
  let req: Vec<String> = std::path::Path::new(include_path)
    .components()
    .map(|c| c.as_os_str().to_string_lossy().into_owned())
    .collect();
  let last = req.last()?;
  let entries = by_name.get(last)?;
  let matches: Vec<_> = entries
    .iter()
    .filter(|(_, comps)| comps.len() >= req.len() && comps[comps.len() - req.len()..] == req[..])
    .collect();
  match matches.as_slice() {
    [] => None,
    [(file, _)] => Some(*file),
    many => {
      let shared = |comps: &[String]| {
        from_comps
          .iter()
          .zip(comps.iter())
          .take_while(|(a, b)| a == b)
          .count()
      };
      let best = many.iter().map(|(_, c)| shared(c)).max()?;
      let mut winners = many.iter().filter(|(_, c)| shared(c) == best);
      let first = winners.next()?.0;
      winners.next().is_none().then_some(first)
    }
  }
}

fn push_bindings<'a, 'r>(
  pending: &mut Vec<(Binding<'r>, bool, Vec<Suffix<'a>>)>,
  mut bindings: Vec<(Binding<'r>, bool)>,
  remaining: Vec<Suffix<'a>>,
) {
  if let Some((last, auth)) = bindings.pop() {
    pending.extend(
      bindings
        .into_iter()
        .map(|(binding, auth)| (binding, auth, remaining.clone())),
    );
    pending.push((last, auth, remaining));
  }
}
