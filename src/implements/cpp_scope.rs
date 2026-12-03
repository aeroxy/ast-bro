use super::native_scope::{in_unnamed_namespace, join, Index, Site};
use super::{_narrow, _nearest_source_root, BaseRef, HierarchyImports, Lookup, Spelling};
use crate::core::ParseResult;
use crate::deps::extract::cpp_aliases::{Alias, ScopeBindings};
use crate::file_filter::file_identity;
use crate::type_reference::{normalize_type_name, TypeReference};
use std::collections::{HashMap, HashSet};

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

pub(super) fn resolve(
  namespaces: &Index,
  lookup: &Lookup<'_, '_>,
  rooted: bool,
  spelling: &Spelling,
) -> Option<BaseRef> {
  let from = &lookup.types[lookup.from];
  let site = Site {
    file: from.file,
    byte: from.decl.start_byte,
  };
  let scope = from
    .owner
    .map_or(from.package.as_str(), |owner| &lookup.types[owner].qname);
  let resolver = Resolver { namespaces, lookup };
  let (head, tail) = spelling.reference.segments.split_first()?;
  let mut bindings = resolver.lexical(scope, rooted, head, site);
  if bindings.is_empty() {
    if !rooted && tail.is_empty() {
      return None;
    }
    bindings.push(Binding::Scope(Scope::External(head.clone())));
  }
  Some(resolver.follow(bindings, tail, site, spelling))
}

struct Resolver<'q, 'r> {
  namespaces: &'q Index,
  lookup: &'q Lookup<'q, 'r>,
}

impl<'q, 'r> Resolver<'q, 'r> {
  /// Follow each qualifier in the scope its preceding name selected.
  fn follow(
    &self,
    heads: Vec<Binding<'r>>,
    tail: &[String],
    site: Site,
    spelling: &Spelling,
  ) -> BaseRef {
    let remaining = vec![Suffix {
      segments: tail,
      site,
      alias: None,
    }];
    let mut pending: Vec<_> = heads
      .into_iter()
      .map(|head| (head, remaining.clone()))
      .collect();
    let mut types = Vec::new();
    let mut outside = Vec::new();
    let mut visited = HashSet::new();
    while let Some((binding, mut remaining)) = pending.pop() {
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
            bindings.push(Binding::Scope(Scope::External(head.clone())));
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
        && !visited.insert((scope.clone(), remaining.clone()))
      {
        continue;
      }
      if let Some(frame) = remaining.last_mut() {
        let name = &frame.segments[0];
        frame.segments = &frame.segments[1..];
        let bindings = self.child(scope, name, frame.site);
        push_bindings(&mut pending, bindings, remaining);
      } else {
        match scope {
          Scope::Type(index) if index != self.lookup.from => {
            types.push(self.definition_at(index, site));
          }
          Scope::External(path) => outside.push(path),
          _ => {}
        }
      }
    }

    types.sort_unstable();
    types.dedup();
    outside.sort_unstable();
    outside.dedup();
    let mut outside: Vec<_> = outside
      .into_iter()
      .map(|path| Spelling {
        reference: TypeReference::parse(&path),
        ..spelling.clone()
      })
      .collect();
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

  fn lexical(&self, scope: &str, rooted: bool, name: &str, at: Site) -> Vec<Binding<'r>> {
    if rooted {
      return self.namespace_child("", name, at);
    }
    let scopes = std::iter::successors(Some(scope), |scope| {
      (!scope.is_empty()).then(|| scope.rsplit_once('.').map_or("", |(parent, _)| parent))
    });
    for scope in scopes {
      let owner_name = scope.rsplit('.').next().unwrap_or_default();
      let owner = self.named_types(owner_name).find(|&index| {
        let ty = &self.lookup.types[index];
        ty.file == at.file && ty.qname == scope && ty.decl.start_byte < at.byte
      });
      let bindings = match owner {
        Some(owner) => self.members(owner, name, at),
        None => self.namespace_child(scope, name, at),
      };
      if !bindings.is_empty() {
        return bindings;
      }
    }
    Vec::new()
  }

  fn child(&self, scope: Scope, name: &str, at: Site) -> Vec<Binding<'r>> {
    let (parent, children) = match scope {
      Scope::Namespace(path) => {
        let children = self.namespace_child(&path, name, at);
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

  fn namespace_child(&self, scope: &str, name: &str, at: Site) -> Vec<Binding<'r>> {
    if let Some(alias) = self.alias(scope, name, at) {
      return vec![alias];
    }
    let path = join(scope, name);
    let mut types: Vec<_> = self
      .named_types(name)
      .filter(|&index| {
        let ty = &self.lookup.types[index];
        ty.owner.is_none()
          && ty.qname == path
          && (ty.file == at.file && ty.decl.start_byte < at.byte
            || ty.file != at.file && !in_unnamed_namespace(&path))
      })
      .map(|index| self.definition_at(index, at))
      .collect();
    types.sort_unstable();
    types.dedup();
    _narrow(&mut types, |&index| {
      self.lookup.types[index].file == at.file
    });
    _narrow(&mut types, |&index| {
      self
        .namespaces
        .cpp_includes
        .contains(at, self.lookup.types[index].file)
    });
    _nearest_source_root(self.lookup.types, self.lookup.from, &[], &mut types);
    if !types.is_empty() {
      return types
        .into_iter()
        .map(|index| Binding::Scope(Scope::Type(index)))
        .collect();
    }
    if self.namespaces.cpp_namespace_visible(&path, at) {
      return vec![Binding::Scope(Scope::Namespace(path))];
    }
    Vec::new()
  }

  fn members(&self, start: usize, name: &str, at: Site) -> Vec<Binding<'r>> {
    let start = self.definition_at(start, at);
    let mut bindings = Vec::new();
    let mut seen = HashSet::new();
    let mut pending = vec![start];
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
      bindings.extend(self.alias(&ty.qname, name, site));
      bindings.extend(self.named_types(name).filter_map(|index| {
        let member = &self.lookup.types[index];
        (member.owner == Some(owner)
          && member.decl.start_byte < site.byte
          && (owner == start || member.decl.visibility != "private"))
          .then(|| Binding::Scope(Scope::Type(self.definition_at(index, at))))
      }));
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
      .get(name)
      .into_iter()
      .flatten()
      .copied()
      .filter(|&index| self.lookup.types[index].lang == "cpp")
  }

  fn definition_at(&self, index: usize, at: Site) -> usize {
    let ty = &self.lookup.types[index];
    let Some(bindings) = self.scope_bindings(ty.file) else {
      return index;
    };
    if !bindings.forward_declarations.contains(&ty.decl.start_byte) {
      return index;
    }
    let definitions: Vec<_> = self
      .named_types(&normalize_type_name(&ty.decl.name))
      .filter(|&candidate| {
        let definition = &self.lookup.types[candidate];
        definition.owner == ty.owner
          && definition.qname == ty.qname
          && !self.scope_bindings(definition.file).is_some_and(|scope| {
            scope
              .forward_declarations
              .contains(&definition.decl.start_byte)
          })
          && (definition.file != at.file || definition.decl.start_byte < at.byte)
      })
      .collect();
    if let Some(definition) = definitions
      .iter()
      .find(|&&i| self.lookup.types[i].file == ty.file)
    {
      return *definition;
    }
    let includes = &self.namespaces.cpp_includes;
    if !includes.contains(at, ty.file) {
      return index;
    }
    let mut visible = definitions
      .into_iter()
      .filter(|&i| includes.contains(at, self.lookup.types[i].file));
    match (visible.next(), visible.next()) {
      (Some(definition), None) => definition,
      _ => index,
    }
  }

  fn scope_bindings(&self, file: usize) -> Option<&'r ScopeBindings> {
    match &self.lookup.imports.results[file].hierarchy_imports {
      HierarchyImports::Cpp { scope, .. } => Some(scope),
      _ => None,
    }
  }

  fn alias(&self, scope: &str, name: &str, at: Site) -> Option<Binding<'r>> {
    let alias = self
      .scope_bindings(at.file)?
      .aliases
      .iter()
      .filter(|alias| alias.scope == scope && alias.name == name && alias.declared_at < at.byte)
      .max_by_key(|alias| alias.declared_at)?;
    Some(Binding::Alias(
      alias,
      Site {
        byte: alias.declared_at,
        ..at
      },
    ))
  }
}

#[derive(Default)]
pub(super) struct Includes {
  direct: HashMap<usize, Vec<Site>>,
}

impl Includes {
  pub(super) fn new(results: &[ParseResult]) -> Self {
    let files: Vec<_> = results
      .iter()
      .enumerate()
      .filter_map(|(file, result)| {
        let HierarchyImports::Cpp { bindings, .. } = &result.hierarchy_imports else {
          return None;
        };
        Some((file, result, bindings))
      })
      .collect();
    let is_local = |spec: &str| spec.starts_with("./") || spec.starts_with("../");
    if !files
      .iter()
      .any(|(_, _, imports)| imports.iter().any(|import| is_local(&import.spec)))
    {
      return Self::default();
    }
    let by_path: HashMap<_, _> = files
      .iter()
      .map(|(file, result, _)| (file_identity(&result.path), *file))
      .collect();
    let mut direct = HashMap::new();
    for (file, result, imports) in files {
      let Some(parent) = result.path.parent() else {
        continue;
      };
      let mut local = imports
        .iter()
        .filter(|import| is_local(&import.spec))
        .peekable();
      if local.peek().is_none() {
        continue;
      }
      let line_bytes: Vec<_> = std::iter::once(0)
        .chain(
          result
            .source
            .iter()
            .enumerate()
            .filter_map(|(byte, &b)| (b == b'\n').then_some(byte + 1)),
        )
        .collect();
      let edges: Vec<_> = local
        .filter_map(|import| {
          let file = *by_path.get(&file_identity(&parent.join(&import.spec)))?;
          let line = import.line.checked_sub(1)? as usize;
          let byte = *line_bytes.get(line)?;
          Some(Site { file, byte })
        })
        .collect();
      if !edges.is_empty() {
        direct.insert(file, edges);
      }
    }
    Self { direct }
  }

  fn contains(&self, at: Site, target: usize) -> bool {
    if at.file == target {
      return true;
    }
    let Some(includes) = self.direct.get(&at.file) else {
      return false;
    };
    let mut seen = HashSet::from([at.file]);
    let mut pending: Vec<_> = includes
      .iter()
      .filter(|edge| edge.byte < at.byte)
      .map(|edge| edge.file)
      .collect();
    while let Some(file) = pending.pop() {
      if file == target {
        return true;
      }
      if seen.insert(file) {
        pending.extend(
          self
            .direct
            .get(&file)
            .into_iter()
            .flatten()
            .map(|edge| edge.file),
        );
      }
    }
    false
  }
}

fn push_bindings<'a, 'r>(
  pending: &mut Vec<(Binding<'r>, Vec<Suffix<'a>>)>,
  mut bindings: Vec<Binding<'r>>,
  remaining: Vec<Suffix<'a>>,
) {
  if let Some(last) = bindings.pop() {
    pending.extend(
      bindings
        .into_iter()
        .map(|binding| (binding, remaining.clone())),
    );
    pending.push((last, remaining));
  }
}
