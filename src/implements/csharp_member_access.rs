use super::{CSharpProject, HierarchyImports, Lookup};
use crate::core::DeclarationKind;
use crate::deps::extract::CSharpMemberAccess;
use std::collections::HashSet;

impl Lookup<'_, '_> {
  pub(super) fn csharp_can_access_member(&self, candidate: usize) -> bool {
    let ty = &self.types[candidate];
    let Some(owner) = ty.owner else { return true };
    let HierarchyImports::CSharp { member_access, .. } =
      &self.imports.results[ty.file].hierarchy_imports
    else {
      return true;
    };
    let Some(&access) = member_access.get(&ty.decl.start_byte) else {
      return true;
    };
    if access == CSharpMemberAccess::Public
      || self
        .csharp_enclosing_types()
        .any(|context| context == owner)
    {
      return true;
    }
    match access {
      CSharpMemberAccess::Public => true,
      CSharpMemberAccess::Internal => self.csharp_same_assembly(candidate),
      CSharpMemberAccess::Protected => self.csharp_in_derived_type(owner),
      CSharpMemberAccess::ProtectedInternal => {
        self.csharp_same_assembly(candidate) || self.csharp_in_derived_type(owner)
      }
      CSharpMemberAccess::PrivateProtected => {
        self.csharp_same_assembly(candidate) && self.csharp_in_derived_type(owner)
      }
      CSharpMemberAccess::Private => false,
    }
  }

  /// True when `candidate` was rejected solely because the approximate assembly
  /// boundary (`csharp_same_assembly`) could not confirm access — e.g. an
  /// `internal` member reachable via `InternalsVisibleTo` or under multiple
  /// `.csproj` files in one directory.
  pub(super) fn csharp_blocked_only_by_assembly(&self, candidate: usize) -> bool {
    let ty = &self.types[candidate];
    let Some(owner) = ty.owner else { return false };
    let HierarchyImports::CSharp { member_access, .. } =
      &self.imports.results[ty.file].hierarchy_imports
    else {
      return false;
    };
    let Some(&access) = member_access.get(&ty.decl.start_byte) else {
      return false;
    };
    if self.csharp_same_assembly(candidate) {
      return false;
    }
    match access {
      CSharpMemberAccess::Internal | CSharpMemberAccess::ProtectedInternal => true,
      CSharpMemberAccess::PrivateProtected => self.csharp_in_derived_type(owner),
      _ => false,
    }
  }

  pub(super) fn csharp_inherits_members(&self, owner: usize, parent: usize) -> bool {
    use DeclarationKind::*;

    matches!(
      (self.types[owner].decl.kind, self.types[parent].decl.kind),
      (Class | Record, Class | Record) | (Interface, Interface)
    )
  }

  fn csharp_enclosing_types(&self) -> impl Iterator<Item = usize> + '_ {
    std::iter::successors(self.types[self.from].owner, |&owner| {
      self.types[owner].owner
    })
  }

  fn csharp_same_assembly(&self, candidate: usize) -> bool {
    let from = &self.types[self.from];
    let to = &self.types[candidate];
    from.file == to.file
      || from.project == to.project
        && matches!(
          from.project,
          CSharpProject::One(_) | CSharpProject::NoManifest
        )
  }

  fn csharp_in_derived_type(&self, declaring_type: usize) -> bool {
    let mut pending: Vec<_> = self.csharp_enclosing_types().collect();
    let mut seen = HashSet::new();
    while let Some(owner) = pending.pop() {
      if owner == declaring_type {
        return true;
      }
      if seen.insert(owner) {
        pending.extend(self.member_parents(owner));
      }
    }
    false
  }
}
