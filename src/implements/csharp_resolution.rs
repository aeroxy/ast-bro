use super::{
  _candidates_for, _join_dot, BaseRef, Bind, FileImport, ImportScope, Lookup, Spelling,
  TypeReference,
};

struct UsingTarget {
  path: TypeReference,
  alias_outside_walk: bool,
}

impl UsingTarget {
  fn path(path: TypeReference) -> Self {
    Self {
      path,
      alias_outside_walk: false,
    }
  }

  fn with_tail(mut self, reference: &TypeReference) -> Self {
    self.path = extend_path(self.path, reference, 1);
    self
  }
}

impl Lookup<'_, '_> {
  pub(super) fn resolve_csharp(
    &self,
    visible: &[FileImport],
    spelling: Spelling,
    base: &str,
  ) -> BaseRef {
    let reference = &spelling.reference;
    let head = &reference.segments[0];
    let arity = reference.arities[0];
    let namespace = &self.types[self.from].package;
    if has_alias_qualifier(base, head) {
      return namespace_chain(namespace)
        .find_map(|scope| self.csharp_alias(visible, scope, &spelling, true))
        .unwrap_or(BaseRef::External(spelling));
    }

    let candidates = self.csharp_heads(head, arity);
    if let Some(members) = self.inherited_lexical_member(head, arity) {
      return self.nested_type(members, spelling);
    }
    for scope in namespace_chain(namespace) {
      let members = self.csharp_namespace_types(scope, &candidates);
      if !members.is_empty() {
        return self.nested_type(members, spelling);
      }
      if arity == 0 {
        if self.csharp_namespace(&_join_dot(scope, head)) {
          return if reference.segments.len() == 1 {
            BaseRef::None
          } else {
            self.csharp_absolute(prefix_namespace(scope, reference), spelling)
          };
        }
        if let Some(bound) = self.csharp_alias(visible, scope, &spelling, false) {
          return bound;
        }
      }
      let imported = self.csharp_imported_heads(visible, scope, &candidates, &spelling);
      if !imported.is_empty() {
        return self.nested_type(imported, spelling);
      }
    }
    self.nested_type(
      candidates
        .into_iter()
        .filter(|&candidate| self.types[candidate].owner.is_none())
        .collect(),
      spelling,
    )
  }

  fn csharp_heads(&self, name: &str, arity: usize) -> Vec<usize> {
    _candidates_for(self.types, self.index, self.from, name)
      .into_iter()
      .filter(|&candidate| self.types[candidate].type_parameter_count == arity)
      .collect()
  }

  fn csharp_namespace_types(&self, namespace: &str, candidates: &[usize]) -> Vec<usize> {
    candidates
      .iter()
      .copied()
      .filter(|&candidate| {
        let ty = &self.types[candidate];
        ty.owner.is_none() && ty.package == namespace
      })
      .collect()
  }

  fn csharp_namespace(&self, name: &str) -> bool {
    self.imports.csharp_namespaces.contains(name)
  }

  fn csharp_alias(
    &self,
    visible: &[FileImport],
    namespace: &str,
    spelling: &Spelling,
    namespace_only: bool,
  ) -> Option<BaseRef> {
    let reference = &spelling.reference;
    let mut aliases = aliases_at(visible, namespace, &reference.segments[0]).peekable();
    aliases.peek()?;
    let mut candidates = Vec::new();
    let mut external = Vec::new();
    let mut incompatible = false;
    for directive in aliases {
      for target in self.csharp_using_targets(visible, directive, spelling) {
        if !target.alias_outside_walk
          && (self.csharp_reference_names_namespace(&target.path) && reference.segments.len() == 1
            || namespace_only && !self.csharp_can_qualify_alias(&target.path, spelling))
        {
          incompatible = true;
          continue;
        }
        let path = extend_path(target.path, reference, 1);
        let resolved = if target.alias_outside_walk {
          BaseRef::External(Spelling {
            reference: path,
            ..spelling.clone()
          })
        } else {
          self.csharp_absolute(path, spelling.clone())
        };
        match resolved {
          BaseRef::One(candidate) => candidates.push(candidate),
          BaseRef::Several {
            candidates: more,
            outside,
          } => {
            candidates.extend(more);
            for path in outside {
              if !external.contains(&path) {
                external.push(path);
              }
            }
          }
          BaseRef::External(path) if !external.contains(&path) => external.push(path),
          _ => {}
        }
      }
    }
    candidates.sort_unstable();
    candidates.dedup();
    Some(
      match (candidates.as_slice(), external.len(), incompatible) {
        ([one], 0, false) => BaseRef::One(*one),
        ([], 1, false) => BaseRef::External(external.pop().unwrap()),
        ([], 0, _) => BaseRef::None,
        _ => BaseRef::Several {
          candidates,
          outside: external,
        },
      },
    )
  }

  fn csharp_reference_names_namespace(&self, path: &TypeReference) -> bool {
    path.arities.iter().all(|&arity| arity == 0) && self.csharp_namespace(&path.segments.join("."))
  }

  fn csharp_can_qualify_alias(&self, path: &TypeReference, spelling: &Spelling) -> bool {
    self.csharp_reference_names_namespace(path)
      || matches!(
        self.csharp_absolute(path.clone(), spelling.clone()),
        BaseRef::External(_)
      )
  }

  fn csharp_using_targets(
    &self,
    visible: &[FileImport],
    directive: &FileImport,
    spelling: &Spelling,
  ) -> Vec<UsingTarget> {
    let reference = TypeReference {
      segments: directive.segments.clone(),
      arities: directive.csharp_arities.clone(),
    };
    let (Some(head), ImportScope::CSharp { namespace, .. }) =
      (reference.segments.first(), &directive.scope)
    else {
      return Vec::new();
    };
    if directive.csharp_global {
      return vec![UsingTarget::path(reference)];
    }
    let arity = reference.arities[0];
    let candidates = self.csharp_heads(head, arity);
    for scope in namespace_chain(namespace) {
      if !directive.csharp_target_alias
        && (!self.csharp_namespace_types(scope, &candidates).is_empty()
          || arity == 0 && self.csharp_namespace(&_join_dot(scope, head)))
      {
        return vec![UsingTarget::path(prefix_namespace(scope, &reference))];
      }
      // A directive's right-hand side can see directives only in enclosing scopes.
      if scope == namespace {
        continue;
      }
      if arity == 0 {
        let mut aliases = aliases_at(visible, scope, head).peekable();
        if aliases.peek().is_some() {
          return aliases
            .flat_map(|alias| self.csharp_using_targets(visible, alias, spelling))
            .filter(|target| {
              !directive.csharp_target_alias
                || target.alias_outside_walk
                || self.csharp_can_qualify_alias(&target.path, spelling)
            })
            .map(|target| target.with_tail(&reference))
            .collect();
        }
      }
      if directive.csharp_target_alias {
        continue;
      }
      let imported = self.csharp_imported_heads(visible, scope, &candidates, spelling);
      if !imported.is_empty() {
        return imported
          .into_iter()
          .map(|candidate| {
            UsingTarget::path(self.csharp_declared_path(candidate)).with_tail(&reference)
          })
          .collect();
      }
    }
    vec![UsingTarget {
      path: reference,
      alias_outside_walk: directive.csharp_target_alias,
    }]
  }

  fn csharp_imported_heads(
    &self,
    visible: &[FileImport],
    scope: &str,
    candidates: &[usize],
    spelling: &Spelling,
  ) -> Vec<usize> {
    if candidates.is_empty() {
      return Vec::new();
    }
    let mut imported = Vec::new();
    for directive in directives_at(visible, scope).filter(|i| i.binds == Bind::OnDemand) {
      for target in self.csharp_using_targets(visible, directive, spelling) {
        if target.alias_outside_walk {
          continue;
        }
        if directive.csharp_static {
          let owners = match self.csharp_absolute(target.path, spelling.clone()) {
            BaseRef::One(owner) => vec![owner],
            BaseRef::Several { candidates, .. } => candidates,
            _ => continue,
          };
          imported.extend(candidates.iter().copied().filter(|&candidate| {
            owners
              .iter()
              .any(|&owner| self.types[candidate].owner == Some(self.types[owner].identity))
              && self.csharp_can_access_member(candidate)
          }));
        } else {
          let namespace = target.path.segments.join(".");
          imported.extend(self.csharp_namespace_types(&namespace, candidates));
        }
      }
    }
    imported.sort_unstable();
    imported.dedup();
    imported
  }

  fn csharp_declared_path(&self, candidate: usize) -> TypeReference {
    let mut path = TypeReference::parse(&self.types[candidate].qname);
    for (arity, ty) in path
      .arities
      .iter_mut()
      .rev()
      .zip(std::iter::successors(Some(candidate), |&ty| {
        self.types[ty].owner
      }))
    {
      *arity = self.types[ty].type_parameter_count;
    }
    path
  }
}

fn namespace_chain(namespace: &str) -> impl Iterator<Item = &str> {
  std::iter::successors(Some(namespace), |scope| {
    (!scope.is_empty()).then(|| scope.rsplit_once('.').map_or("", |(outer, _)| outer))
  })
}

pub(super) fn has_alias_qualifier(written: &str, head: &str) -> bool {
  written
    .trim_start()
    .strip_prefix(head)
    .is_some_and(|tail| tail.trim_start().starts_with("::"))
}

fn prefix_namespace(namespace: &str, reference: &TypeReference) -> TypeReference {
  extend_path(TypeReference::parse(namespace), reference, 0)
}

fn extend_path(mut prefix: TypeReference, reference: &TypeReference, skip: usize) -> TypeReference {
  prefix
    .segments
    .extend_from_slice(&reference.segments[skip..]);
  prefix.arities.extend_from_slice(&reference.arities[skip..]);
  prefix
}

fn directives_at<'a>(
  visible: &'a [FileImport],
  namespace: &'a str,
) -> impl Iterator<Item = &'a FileImport> {
  visible.iter().filter(move |directive| {
    matches!(&directive.scope, ImportScope::CSharp { namespace: scope, .. } if scope == namespace)
  })
}

fn aliases_at<'a>(
  visible: &'a [FileImport],
  namespace: &'a str,
  name: &'a str,
) -> impl Iterator<Item = &'a FileImport> {
  let mut aliases = directives_at(visible, namespace)
    .filter(move |directive| matches!(&directive.binds, Bind::Name(alias) if alias == name))
    .peekable();
  let span = aliases.peek().map(|directive| directive.scope_span);
  aliases.take_while(move |directive| Some(directive.scope_span) == span)
}
