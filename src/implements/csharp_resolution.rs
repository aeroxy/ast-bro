use super::{
  _candidates_for, _join_dot, _one_type, _same_qualified_type, BaseRef, Bind, FileImport,
  ImportScope, Lookup, Spelling, TypeReference,
};

struct UsingTarget {
  path: TypeReference,
  alias_outside_walk: bool,
  speculative: bool,
}

impl UsingTarget {
  fn path(path: TypeReference) -> Self {
    Self {
      path,
      alias_outside_walk: false,
      speculative: false,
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
    let mut assembly_blocked = self.inherited_lexical_member_blocked_by_assembly(head, arity);
    let mut out_of_project = Vec::new();
    for scope in namespace_chain(namespace) {
      let members = self.csharp_namespace_types(scope, &candidates);
      if !members.is_empty() {
        let found = self.nested_type(members, spelling);
        return self.finish_with_out_of_project(out_of_project, found);
      }
      if arity == 0 {
        if reference.segments.len() > 1 {
          let ns = _join_dot(scope, head);
          if self.csharp_namespace_in_project(&ns) {
            let found = self.csharp_absolute(prefix_namespace(scope, reference), spelling);
            return self.finish_with_out_of_project(out_of_project, found);
          }
          if self.csharp_namespace_anywhere(&ns) {
            let resolved =
              self.csharp_absolute(prefix_namespace(scope, reference), spelling.clone());
            if !matches!(resolved, BaseRef::External(_)) {
              if scope.is_empty() {
                return self.finish_with_out_of_project(out_of_project, resolved);
              }
              out_of_project.push(resolved);
            }
          }
        }
        if let Some(bound) = self.csharp_alias(visible, scope, &spelling, false) {
          return self.finish_with_out_of_project(out_of_project, bound);
        }
      }
      let (imported, blocked) =
        self.csharp_imported_heads_with_blocked(visible, scope, &candidates, &spelling);
      if !imported.is_empty() {
        let found = self.nested_type(imported, spelling);
        return self.finish_with_out_of_project(out_of_project, found);
      }
      assembly_blocked.extend(blocked);
    }
    if !assembly_blocked.is_empty() {
      assembly_blocked.sort_unstable();
      assembly_blocked.dedup();
      let blocked_ref = if spelling.reference.segments.len() == 1 {
        BaseRef::Several {
          candidates: assembly_blocked,
          outside: vec![spelling],
        }
      } else {
        let nested = self.nested_type(assembly_blocked, spelling.clone());
        match nested {
          BaseRef::One(one) => BaseRef::Several {
            candidates: vec![one],
            outside: vec![spelling],
          },
          BaseRef::SameType(copies) => BaseRef::Several {
            candidates: copies,
            outside: vec![spelling],
          },
          BaseRef::Several {
            candidates,
            mut outside,
          } => {
            if !outside.contains(&spelling) {
              outside.push(spelling);
            }
            BaseRef::Several {
              candidates,
              outside,
            }
          }
          other => other,
        }
      };
      return self.finish_with_out_of_project(out_of_project, blocked_ref);
    }
    if !out_of_project.is_empty() {
      return self.combine_csharp_results(out_of_project);
    }
    self.nested_type(
      candidates
        .into_iter()
        .filter(|&candidate| self.types[candidate].owner.is_none())
        .collect(),
      spelling,
    )
  }

  fn finish_with_out_of_project(
    &self,
    mut out_of_project: Vec<BaseRef>,
    found: BaseRef,
  ) -> BaseRef {
    if out_of_project.is_empty() {
      return found;
    }
    out_of_project.push(found);
    self.combine_csharp_results(out_of_project)
  }

  fn combine_csharp_results(&self, mut results: Vec<BaseRef>) -> BaseRef {
    if results.len() == 1 {
      return results.pop().unwrap();
    }
    let mut candidates = Vec::new();
    let mut outside = Vec::new();
    let mut unpinned = false;
    for res in results {
      match res {
        BaseRef::One(c) => candidates.push(c),
        BaseRef::SameType(cs) => candidates.extend(cs),
        BaseRef::Several {
          candidates: cs,
          outside: os,
        } => {
          unpinned = true;
          candidates.extend(cs);
          for path in os {
            if !outside.contains(&path) {
              outside.push(path);
            }
          }
        }
        BaseRef::External(path) => {
          if !outside.contains(&path) {
            outside.push(path);
          }
        }
        BaseRef::None => {}
      }
    }
    candidates.sort_unstable();
    candidates.dedup();
    match (candidates.as_slice(), outside.len(), unpinned) {
      ([one], 0, false) => BaseRef::One(*one),
      (_, 0, false) => {
        if let Some(one) = _one_type(self.types, &candidates) {
          BaseRef::One(one)
        } else if _same_qualified_type(self.types, &candidates) {
          BaseRef::SameType(candidates)
        } else {
          BaseRef::Several {
            candidates,
            outside,
          }
        }
      }
      ([], 1, false) => BaseRef::External(outside.pop().unwrap()),
      ([], 0, _) => BaseRef::None,
      _ => BaseRef::Several {
        candidates,
        outside,
      },
    }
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

  fn csharp_namespace_in_project(&self, name: &str) -> bool {
    let project = self.types[self.from].project;
    let own_only = matches!(project, super::CSharpProject::One(_))
      || (project == super::CSharpProject::NoManifest && self.imports.csharp_namespaces.len() == 1);
    own_only
      && self
        .imports
        .csharp_namespaces
        .get(&project)
        .is_some_and(|names| names.contains(name))
  }

  fn csharp_namespace_anywhere(&self, name: &str) -> bool {
    self
      .imports
      .csharp_namespaces
      .values()
      .any(|names| names.contains(name))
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
    let mut unpinned = false;
    for directive in aliases {
      let targets = self.csharp_using_targets(visible, directive, spelling);
      let has_speculative = targets.iter().any(|t| t.speculative);
      let mut dir_candidates = Vec::new();
      let mut dir_external = Vec::new();
      let mut dir_incompatible = false;
      let mut dir_unpinned = false;
      for target in targets {
        if !target.alias_outside_walk
          && (self.csharp_reference_names_namespace(&target.path)
            && reference.segments.len() == 1
            && matches!(
              self.csharp_absolute(target.path.clone(), spelling.clone()),
              BaseRef::External(_)
            )
            || namespace_only && !self.csharp_can_qualify_alias(&target.path, spelling))
        {
          if !target.speculative {
            dir_incompatible = true;
          }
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
          BaseRef::One(candidate) => dir_candidates.push(candidate),
          BaseRef::SameType(copies) => dir_candidates.extend(copies),
          BaseRef::Several {
            candidates: more,
            outside,
          } => {
            dir_unpinned = true;
            dir_candidates.extend(more);
            for path in outside {
              if !dir_external.contains(&path) {
                dir_external.push(path);
              }
            }
          }
          BaseRef::External(path) => {
            if !dir_external.contains(&path) {
              dir_external.push(path);
            }
          }
          BaseRef::None => {}
        }
      }
      if has_speculative && !dir_candidates.is_empty() {
        // When an out-of-project namespace and an outer/root target were both
        // tried for one directive and at least one resolved to a walked type,
        // drop the non-matching external spelling from the alternative branch.
        dir_external.clear();
      } else if dir_incompatible {
        unpinned = true;
      }
      if dir_unpinned {
        unpinned = true;
      }
      candidates.extend(dir_candidates);
      for path in dir_external {
        if !external.contains(&path) {
          external.push(path);
        }
      }
    }
    candidates.sort_unstable();
    candidates.dedup();
    Some(match (candidates.as_slice(), external.len(), unpinned) {
      ([one], 0, false) => BaseRef::One(*one),
      (_, 0, false) => {
        if let Some(one) = _one_type(self.types, &candidates) {
          BaseRef::One(one)
        } else if _same_qualified_type(self.types, &candidates) {
          BaseRef::SameType(candidates)
        } else {
          BaseRef::Several {
            candidates,
            outside: external,
          }
        }
      }
      ([], 1, false) => BaseRef::External(external.pop().unwrap()),
      ([], 0, _) => BaseRef::None,
      _ => BaseRef::Several {
        candidates,
        outside: external,
      },
    })
  }

  fn csharp_reference_names_namespace(&self, path: &TypeReference) -> bool {
    path.arities.iter().all(|&arity| arity == 0)
      && self.csharp_namespace_anywhere(&path.segments.join("."))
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
    let mut out_of_project = Vec::new();
    for scope in namespace_chain(namespace) {
      if !directive.csharp_target_alias {
        if !self.csharp_namespace_types(scope, &candidates).is_empty()
          || (arity == 0 && self.csharp_namespace_in_project(&_join_dot(scope, head)))
        {
          let mut result = out_of_project;
          result.push(UsingTarget::path(prefix_namespace(scope, &reference)));
          return result;
        }
        if arity == 0
          && !scope.is_empty()
          && self.csharp_namespace_anywhere(&_join_dot(scope, head))
        {
          let prefixed = prefix_namespace(scope, &reference);
          if self.csharp_reference_names_namespace(&prefixed)
            || !matches!(
              self.csharp_absolute(prefixed.clone(), spelling.clone()),
              BaseRef::External(_)
            )
          {
            out_of_project.push(UsingTarget {
              path: prefixed,
              alias_outside_walk: false,
              speculative: true,
            });
          }
        }
      }
      // A directive's right-hand side can see directives only in enclosing scopes.
      if scope == namespace {
        continue;
      }
      if arity == 0 {
        let mut aliases = aliases_at(visible, scope, head).peekable();
        if aliases.peek().is_some() {
          let mut result = out_of_project;
          result.extend(
            aliases
              .flat_map(|alias| self.csharp_using_targets(visible, alias, spelling))
              .filter(|target| {
                !directive.csharp_target_alias
                  || target.alias_outside_walk
                  || self.csharp_can_qualify_alias(&target.path, spelling)
              })
              .map(|target| target.with_tail(&reference)),
          );
          return result;
        }
      }
      if directive.csharp_target_alias {
        continue;
      }
      let imported = self.csharp_imported_heads(visible, scope, &candidates, spelling);
      if !imported.is_empty() {
        let mut result = out_of_project;
        result.extend(imported.into_iter().map(|candidate| {
          UsingTarget::path(self.csharp_declared_path(candidate)).with_tail(&reference)
        }));
        return result;
      }
    }
    let mut result = out_of_project;
    result.push(UsingTarget {
      path: reference,
      alias_outside_walk: directive.csharp_target_alias,
      speculative: false,
    });
    result
  }

  fn csharp_imported_heads(
    &self,
    visible: &[FileImport],
    scope: &str,
    candidates: &[usize],
    spelling: &Spelling,
  ) -> Vec<usize> {
    self
      .csharp_imported_heads_with_blocked(visible, scope, candidates, spelling)
      .0
  }

  fn csharp_imported_heads_with_blocked(
    &self,
    visible: &[FileImport],
    scope: &str,
    candidates: &[usize],
    spelling: &Spelling,
  ) -> (Vec<usize>, Vec<usize>) {
    if candidates.is_empty() {
      return (Vec::new(), Vec::new());
    }
    let mut imported = Vec::new();
    let mut blocked = Vec::new();
    for directive in directives_at(visible, scope).filter(|i| i.binds == Bind::OnDemand) {
      for target in self.csharp_using_targets(visible, directive, spelling) {
        if target.alias_outside_walk {
          continue;
        }
        if directive.csharp_static {
          let (owners, owner_blocked) = match self.csharp_absolute(target.path, spelling.clone()) {
            BaseRef::One(owner) => (vec![owner], false),
            BaseRef::SameType(owners) => (owners, false),
            BaseRef::Several {
              candidates,
              outside,
            } => (candidates, !outside.is_empty()),
            BaseRef::External(_) | BaseRef::None => continue,
          };
          for &candidate in candidates {
            if !owners
              .iter()
              .any(|&owner| self.types[candidate].owner == Some(self.types[owner].identity))
            {
              continue;
            }
            if !owner_blocked && self.csharp_can_access_member(candidate) {
              imported.push(candidate);
            } else if owner_blocked || self.csharp_blocked_only_by_assembly(candidate) {
              blocked.push(candidate);
            }
          }
        } else {
          let namespace = target.path.segments.join(".");
          imported.extend(self.csharp_namespace_types(&namespace, candidates));
        }
      }
    }
    imported.sort_unstable();
    imported.dedup();
    blocked.sort_unstable();
    blocked.dedup();
    (imported, blocked)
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
