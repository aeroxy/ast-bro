use super::native_scope::{in_unnamed_namespace, join, Index, Site};
use super::{_nearest_source_root, BaseRef, HierarchyImports, Lookup, Spelling};
use crate::deps::extract::cpp_aliases::{Alias, ScopeBindings};
use crate::type_reference::{normalize_type_name, TypeReference};
use std::collections::HashSet;

enum Binding<'a> {
  Namespace(String),
  Type(usize),
  Alias(&'a Alias, Site),
  External(String),
}

#[derive(Clone, Copy)]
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
    bindings.push(Binding::External(head.clone()));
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
    while let Some((binding, mut remaining)) = pending.pop() {
      if let Binding::Alias(alias, declaration) = binding {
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
          bindings.push(Binding::External(head.clone()));
        }
        remaining.push(Suffix {
          segments: tail,
          site: declaration,
          alias: Some(declaration),
        });
        push_bindings(&mut pending, bindings, remaining);
        continue;
      }

      // The alias is no longer active when lookup resumes its use-site suffix.
      while remaining
        .last()
        .is_some_and(|frame| frame.segments.is_empty())
      {
        remaining.pop();
      }
      if let Some(frame) = remaining.last_mut() {
        let name = &frame.segments[0];
        frame.segments = &frame.segments[1..];
        let bindings = self.child(binding, name, frame.site);
        push_bindings(&mut pending, bindings, remaining);
      } else {
        match binding {
          Binding::Type(index) if index != self.lookup.from => {
            types.push(self.definition_at(index, site));
          }
          Binding::External(path) => outside.push(path),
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

  fn child(&self, binding: Binding<'r>, name: &str, at: Site) -> Vec<Binding<'r>> {
    let (parent, children) = match binding {
      Binding::Namespace(path) => {
        let children = self.namespace_child(&path, name, at);
        (path, children)
      }
      Binding::Type(owner) => {
        let children = self.members(owner, name, at);
        (self.lookup.types[owner].qname.clone(), children)
      }
      Binding::External(path) => return vec![Binding::External(join(&path, name))],
      Binding::Alias(..) => unreachable!("alias target is resolved before its qualifier"),
    };
    if children.is_empty() {
      return vec![Binding::External(join(&parent, name))];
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
    _nearest_source_root(self.lookup.types, self.lookup.from, &[], &mut types);
    if !types.is_empty() {
      return types.into_iter().map(Binding::Type).collect();
    }
    if self.namespaces.cpp_namespace_visible(&path, at) {
      return vec![Binding::Namespace(path)];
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
          .then(|| Binding::Type(self.definition_at(index, at)))
      }));
      if bindings.len() == before {
        pending.extend(self.lookup.member_parents(owner));
      }
    }
    let mut types = HashSet::new();
    bindings.retain(|binding| match binding {
      Binding::Type(index) => types.insert(*index),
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
    self
      .named_types(&normalize_type_name(&ty.decl.name))
      .find(|&candidate| {
        let definition = &self.lookup.types[candidate];
        definition.file == ty.file
          && definition.owner == ty.owner
          && definition.qname == ty.qname
          && !bindings
            .forward_declarations
            .contains(&definition.decl.start_byte)
          && (definition.file != at.file || definition.decl.start_byte < at.byte)
      })
      .unwrap_or(index)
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
