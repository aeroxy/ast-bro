use super::{
  _candidates_for, _type_candidates_for, BaseRef, Bind, FileImport, HierarchyImports, Lookup,
  Spelling, TypeReference,
};

impl Lookup<'_, '_> {
  pub(super) fn resolve_java(&self, visible: &[FileImport], spelling: Spelling) -> BaseRef {
    let segments = &spelling.reference.segments;
    let head = &segments[0];
    if let Some(members) = self.inherited_lexical_member(head, 0) {
      return self.nested_type(members, spelling);
    }
    if let Some(bound) = self.java_bound(visible, &spelling) {
      return bound;
    }
    let candidates = if segments.len() > 1 {
      _type_candidates_for(self.types, self.index, self.from, head)
    } else {
      _candidates_for(self.types, self.index, self.from, head)
    };
    let local = self.java_package_heads(&self.types[self.from].package, &candidates);
    if !local.is_empty() {
      return self.nested_type(local, spelling);
    }
    let (known, possible) = self.java_on_demand(visible, &spelling, &candidates);
    if !known.is_empty() {
      return known.follow(self, spelling);
    }
    if segments.len() > 1 {
      let absolute = self.absolute_type(spelling.clone());
      if possible.is_empty() || !matches!(absolute, BaseRef::External(_)) {
        return absolute;
      }
      let mut alternatives = Heads::default();
      alternatives.push(possible.follow(self, spelling.clone()));
      alternatives.push(absolute);
      return alternatives.into_base(self, spelling);
    }
    if !possible.is_empty() {
      return possible.follow(self, spelling);
    }
    let tops: Vec<_> = candidates
      .into_iter()
      .filter(|&c| self.types[c].owner.is_none())
      .collect();
    if tops.len() > 1 {
      return self.finish(tops, spelling);
    }
    BaseRef::External(spelling)
  }

  fn java_bound(&self, visible: &[FileImport], spelling: &Spelling) -> Option<BaseRef> {
    let head = &spelling.reference.segments[0];
    let mut bound = Heads::default();
    for directive in visible
      .iter()
      .filter(|i| matches!(&i.binds, Bind::Name(name) if name == head))
    {
      let prefix = &directive.segments[..directive.segments.len() - 1];
      bound.push(self.java_imported_head(directive, prefix, head, spelling));
    }
    (!bound.is_empty()).then(|| bound.follow(self, spelling.clone()))
  }

  fn java_on_demand(
    &self,
    visible: &[FileImport],
    spelling: &Spelling,
    candidates: &[usize],
  ) -> (Heads, Heads) {
    let head = &spelling.reference.segments[0];
    let platform = self.java_package_heads("java.lang", candidates);
    let mut known = Heads {
      local: platform,
      ..Heads::default()
    };
    let mut possible = Heads::default();
    if known.local.is_empty() && platform_type(head) {
      known
        .outside
        .push(java_path(spelling, ["java", "lang", head]));
    }
    for directive in visible.iter().filter(|i| i.binds == Bind::OnDemand) {
      let result = self.java_imported_head(directive, &directive.segments, head, spelling);
      match &result {
        BaseRef::External(_) => possible.push(result),
        BaseRef::Several { candidates, .. } if candidates.is_empty() => possible.push(result),
        _ => known.push(result),
      }
    }
    (known, possible)
  }

  fn java_package_heads(&self, package: &str, candidates: &[usize]) -> Vec<usize> {
    candidates
      .iter()
      .copied()
      .filter(|&c| self.types[c].owner.is_none() && self.types[c].package == package)
      .collect()
  }

  fn java_imported_head(
    &self,
    directive: &FileImport,
    prefix: &[String],
    head: &str,
    spelling: &Spelling,
  ) -> BaseRef {
    let mut result = Heads::default();
    let imported_from = java_path(spelling, prefix.iter().map(String::as_str));
    let head_is_owner = spelling.reference.segments.len() > 1;
    match self.absolute_owner(imported_from) {
      BaseRef::One(owner) => result.local.extend(self.java_imported_members(
        owner,
        head,
        directive.java_static,
        head_is_owner,
      )),
      BaseRef::SameType(owners) => {
        result.local.extend(owners.into_iter().flat_map(|owner| {
          self.java_imported_members(owner, head, directive.java_static, head_is_owner)
        }));
      }
      BaseRef::Several {
        candidates,
        outside,
      } => {
        result
          .local
          .extend(candidates.into_iter().flat_map(|owner| {
            self.java_imported_members(owner, head, directive.java_static, head_is_owner)
          }));
        result.outside.extend(
          outside
            .into_iter()
            .map(|path| append_java_path(path, [head])),
        );
      }
      BaseRef::External(owner) => {
        if !directive.java_static {
          let candidates = if head_is_owner {
            _type_candidates_for(self.types, self.index, self.from, head)
          } else {
            _candidates_for(self.types, self.index, self.from, head)
          };
          result.local = self.java_package_heads(&prefix.join("."), &candidates);
          if !result.local.is_empty() {
            result
              .local
              .retain(|&member| self.java_import_can_see(member));
            return if head_is_owner {
              result.into_owner_base(self, spelling.clone())
            } else {
              result.into_base(self, spelling.clone())
            };
          }
        }
        if result.local.is_empty() {
          result.outside.push(append_java_path(owner, [head]));
        }
      }
      BaseRef::None => {}
    }
    if head_is_owner {
      result.into_owner_base(self, spelling.clone())
    } else {
      result.into_base(self, spelling.clone())
    }
  }

  fn java_imported_members(
    &self,
    owner: usize,
    head: &str,
    is_static: bool,
    head_is_owner: bool,
  ) -> Vec<usize> {
    if is_static {
      return self.java_static_members(owner, head);
    }
    // An ordinary import uses the member's canonical enclosing type.
    let owner = self.types[owner].identity;
    let raw = if head_is_owner {
      _type_candidates_for(self.types, self.index, self.from, head)
    } else {
      _candidates_for(self.types, self.index, self.from, head)
    };
    raw
      .into_iter()
      .filter(|&member| self.types[member].owner == Some(owner) && self.java_import_can_see(member))
      .collect()
  }

  fn java_import_can_see(&self, member: usize) -> bool {
    let member = &self.types[member];
    if member.decl.visibility == "private" {
      return false;
    }
    if member.lang == "java" && member.decl.visibility == "internal" {
      return member.package == self.types[self.from].package;
    }
    true
  }

  fn java_static_members(&self, owner: usize, head: &str) -> Vec<usize> {
    self
      .member_types(self.types[owner].identity, head, 0)
      .into_iter()
      .filter(|&member| {
        let ty = &self.types[member];
        self.java_import_can_see(member)
          && match &self.imports.results[ty.file].hierarchy_imports {
            HierarchyImports::Java {
              static_member_types,
            } => static_member_types.contains(&ty.decl.start_byte),
            _ if ty.lang == "kotlin" => !ty.decl.modifiers.iter().any(|m| m == "inner"),
            _ if ty.lang == "scala" => true,
            _ => false,
          }
      })
      .collect()
  }
}

#[derive(Default)]
pub(super) struct Heads {
  pub(super) local: Vec<usize>,
  pub(super) outside: Vec<Spelling>,
}

impl Heads {
  pub(super) fn is_empty(&self) -> bool {
    self.local.is_empty() && self.outside.is_empty()
  }

  pub(super) fn push(&mut self, resolution: BaseRef) {
    match resolution {
      BaseRef::One(decl) => self.local.push(decl),
      BaseRef::SameType(decls) => self.local.extend(decls),
      BaseRef::External(path) => self.outside.push(path),
      BaseRef::Several {
        candidates,
        outside,
      } => {
        self.local.extend(candidates);
        self.outside.extend(outside);
      }
      BaseRef::None => {}
    }
  }

  pub(super) fn follow(self, lookup: &Lookup<'_, '_>, spelling: Spelling) -> BaseRef {
    let tail = &spelling.reference.segments[1..];
    let mut resolved = Self {
      local: Vec::new(),
      outside: self
        .outside
        .into_iter()
        .map(|path| append_java_path(path, tail.iter().map(String::as_str)))
        .collect(),
    };
    if !self.local.is_empty() {
      resolved.push(lookup.nested_type(self.local, spelling.clone()));
    }
    resolved.into_base(lookup, spelling)
  }

  pub(super) fn into_owner_base(mut self, lookup: &Lookup<'_, '_>, fallback: Spelling) -> BaseRef {
    self.local.sort_unstable();
    self.local.dedup();
    self
      .outside
      .sort_unstable_by(|a, b| a.reference.segments.cmp(&b.reference.segments));
    self.outside.dedup();
    match (self.local.as_slice(), self.outside.len()) {
      ([one], 0) => BaseRef::One(*one),
      ([], 1) => BaseRef::External(self.outside.pop().unwrap()),
      ([], 0) => BaseRef::None,
      (_, 0) => lookup.finish_raw(self.local, fallback),
      _ => BaseRef::Several {
        candidates: self.local,
        outside: self.outside,
      },
    }
  }

  pub(super) fn into_base(mut self, lookup: &Lookup<'_, '_>, fallback: Spelling) -> BaseRef {
    self.local.sort_unstable();
    self.local.dedup();
    self
      .outside
      .sort_unstable_by(|a, b| a.reference.segments.cmp(&b.reference.segments));
    self.outside.dedup();
    match (self.local.as_slice(), self.outside.len()) {
      ([one], 0) => BaseRef::One(*one),
      ([], 1) => BaseRef::External(self.outside.pop().unwrap()),
      ([], 0) => BaseRef::None,
      (_, 0) => lookup.finish(self.local, fallback),
      _ => BaseRef::Several {
        candidates: self.local,
        outside: self.outside,
      },
    }
  }
}

pub(super) fn java_path<'a>(
  spelling: &Spelling,
  segments: impl IntoIterator<Item = &'a str>,
) -> Spelling {
  let segments: Vec<_> = segments.into_iter().map(str::to_owned).collect();
  Spelling {
    reference: TypeReference {
      arities: vec![0; segments.len()],
      segments,
    },
    ..spelling.clone()
  }
}

pub(super) fn append_java_path<'a>(
  mut spelling: Spelling,
  tail: impl IntoIterator<Item = &'a str>,
) -> Spelling {
  spelling
    .reference
    .segments
    .extend(tail.into_iter().map(str::to_owned));
  spelling
    .reference
    .arities
    .resize(spelling.reference.segments.len(), 0);
  spelling
}

pub(super) fn platform_type(name: &str) -> bool {
  // Public non-preview top-level types in the Java SE 21 java.lang API.
  matches!(
    name,
    "AbstractMethodError"
      | "Appendable"
      | "ArithmeticException"
      | "ArrayIndexOutOfBoundsException"
      | "ArrayStoreException"
      | "AssertionError"
      | "AutoCloseable"
      | "Boolean"
      | "BootstrapMethodError"
      | "Byte"
      | "CharSequence"
      | "Character"
      | "Class"
      | "ClassCastException"
      | "ClassCircularityError"
      | "ClassFormatError"
      | "ClassLoader"
      | "ClassNotFoundException"
      | "ClassValue"
      | "CloneNotSupportedException"
      | "Cloneable"
      | "Comparable"
      | "Deprecated"
      | "Double"
      | "Enum"
      | "EnumConstantNotPresentException"
      | "Error"
      | "Exception"
      | "ExceptionInInitializerError"
      | "Float"
      | "FunctionalInterface"
      | "IllegalAccessError"
      | "IllegalAccessException"
      | "IllegalArgumentException"
      | "IllegalCallerException"
      | "IllegalMonitorStateException"
      | "IllegalStateException"
      | "IllegalThreadStateException"
      | "IncompatibleClassChangeError"
      | "IndexOutOfBoundsException"
      | "InheritableThreadLocal"
      | "InstantiationError"
      | "InstantiationException"
      | "Integer"
      | "InternalError"
      | "InterruptedException"
      | "Iterable"
      | "LayerInstantiationException"
      | "LinkageError"
      | "Long"
      | "MatchException"
      | "Math"
      | "Module"
      | "ModuleLayer"
      | "NegativeArraySizeException"
      | "NoClassDefFoundError"
      | "NoSuchFieldError"
      | "NoSuchFieldException"
      | "NoSuchMethodError"
      | "NoSuchMethodException"
      | "NullPointerException"
      | "Number"
      | "NumberFormatException"
      | "Object"
      | "OutOfMemoryError"
      | "Override"
      | "Package"
      | "Process"
      | "ProcessBuilder"
      | "ProcessHandle"
      | "Readable"
      | "Record"
      | "ReflectiveOperationException"
      | "Runnable"
      | "Runtime"
      | "RuntimeException"
      | "RuntimePermission"
      | "SafeVarargs"
      | "SecurityException"
      | "SecurityManager"
      | "Short"
      | "StackOverflowError"
      | "StackTraceElement"
      | "StackWalker"
      | "StrictMath"
      | "String"
      | "StringBuffer"
      | "StringBuilder"
      | "StringIndexOutOfBoundsException"
      | "SuppressWarnings"
      | "System"
      | "Thread"
      | "ThreadDeath"
      | "ThreadGroup"
      | "ThreadLocal"
      | "Throwable"
      | "TypeNotPresentException"
      | "UnknownError"
      | "UnsatisfiedLinkError"
      | "UnsupportedClassVersionError"
      | "UnsupportedOperationException"
      | "VerifyError"
      | "VirtualMachineError"
      | "Void"
      | "WrongThreadException"
  )
}
