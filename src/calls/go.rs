//! Go in the call graph: composite literals and calls without a receiver,
//! which Go looks up by package rather than by import.
//!
//! A literal (`T{}`, `pkg.T{}`) names a type, never a function: Go has no
//! constructors, and a getter often shares its type's name
//! (`func (d *DB) Message() Message`), so the name-based passes would bind
//! the literal to the getter. A literal resolves here instead, by package: a
//! bare `T` is the type declared in the literal's own package, and `pkg.T`
//! is the type declared in the directory the file imports as `pkg` (its
//! alias, or the package name the imported files declare). A dot import
//! brings its package's types in bare.
//!
//! A bare call (`Helper()`) takes the same scope: the caller's own package,
//! then the packages it dot-imports. The name-based passes kept the
//! candidates the caller's imports reach, which never include the files of
//! its own package, so `Helper()` bound to an imported package's `Helper`
//! and a builtin `min(1, 2)` to another package's `min` (#171).

use crate::calls::candidates::Cand;
use crate::calls::graph::{CallKindCompat, CallTarget, CallableMeta, Confidence, Qn};
use crate::deps::resolver::Lang;
use crate::deps::{DepEdge, DepGraph};
use crate::test_marks::TestMarks;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Whether an edge of `kind`, written in `lang`, is a Go literal, which
/// resolves through [`resolve_literal`] and is no call of a function.
pub(crate) fn is_literal(lang: Option<Lang>, kind: CallKindCompat) -> bool {
  lang == Some(Lang::Go) && matches!(kind, CallKindCompat::Construct)
}

/// The type that a literal naming `name`, qualified by `receiver`, in the
/// absolute path `file` and the function `source`, constructs. A directory
/// can hold two packages (`models` and its external test package
/// `models_test`): a bare name is looked up in the source's own package,
/// and an import names a type a `_test.go` file declares only from a test
/// file of the same directory: `go test` compiles the package's own test
/// files (`export_test.go`) into the package its external tests import,
/// and no other import sees them. A file never imports its own package,
/// so the external test package's own types (`package models_test` in a
/// `_test.go` file) are never imported, whatever the package is named. A dot
/// import brings in exported
/// names only. One type is `Exact`. None
/// (a type from outside the project) leaves the edge unresolved by name;
/// several (one declaration per build tag) leave it unresolved with them as
/// candidates.
#[allow(clippy::too_many_arguments)] // resolution context is genuinely wide
pub(crate) fn resolve_literal(
  root: &Path,
  deps: &DepGraph,
  file: &Path,
  source: &Qn,
  receiver: Option<&str>,
  name: &str,
  type_by_name: &HashMap<String, Vec<Qn>>,
  callable_meta: &HashMap<Qn, CallableMeta>,
) -> (CallTarget, Confidence, Vec<Qn>) {
  let scope = Scope::new(root, deps, file, source);
  let types = type_by_name.get(name).map_or(&[][..], Vec::as_slice);
  let go = types
    .iter()
    .filter(|qn| crate::calls::resolve::qn_lang(qn) == Some(Lang::Go));
  let exported = is_exported(name);
  let aliased = aliased_dirs(deps, file, receiver);
  let mut found: Vec<Qn> = match receiver {
    None => go
      .filter(|qn| scope.finds_bare(qn, exported))
      .cloned()
      .collect(),
    Some(pkg) => go
      .filter(|qn| {
        let dir = scope.dir_of(qn);
        scope.importable(qn)
          && scope.imports.iter().any(|e| {
            let binds = match &e.local_name {
              Some(alias) => alias == pkg,
              None => package_of(qn) == Some(pkg),
            };
            binds && e.target.parent() == dir.as_deref()
          })
          || (scope.importable(qn) && dir.as_ref().is_some_and(|d| aliased.contains(d)))
      })
      .cloned()
      .collect(),
  };
  found.sort();
  found.dedup();
  match found.len() {
    // A callable that shares the type's qn: an edge to that qn would read
    // as a call of it everywhere a qn is looked up, so the literal keeps
    // the type as its one candidate instead. Since #183 a method is named
    // under its receiver type even when declared apart from it, so this is
    // left for a method whose receiver the adapter cannot read, which stays
    // at package level.
    1 if callable_meta.contains_key(&found[0]) => (
      CallTarget::Bare(name.to_string()),
      Confidence::Ambiguous,
      found,
    ),
    1 => (
      CallTarget::Resolved(found.remove(0)),
      Confidence::Exact,
      Vec::new(),
    ),
    0 => (
      CallTarget::Bare(name.to_string()),
      Confidence::Ambiguous,
      Vec::new(),
    ),
    _ => (
      CallTarget::Bare(name.to_string()),
      Confidence::Ambiguous,
      found,
    ),
  }
}

/// Whether an edge of `kind` with `receiver`, written in `lang`, is a Go
/// call without a receiver, which resolves through [`resolve_bare`].
pub(crate) fn is_bare_call(
  lang: Option<Lang>,
  receiver: Option<&str>,
  kind: CallKindCompat,
) -> bool {
  lang == Some(Lang::Go) && receiver.is_none() && matches!(kind, CallKindCompat::Call)
}

/// The function a bare call of `name` from `source`, in the absolute path
/// `file`, reaches: one declared in the caller's own package, or else an
/// exported one of a package the file dot-imports. Go never looks a bare
/// name up through another import: `Helper()` beside `import "shop/util"`
/// is the package's own `Helper`, and `min(1, 2)` in a package that
/// declares no `min` is the builtin. A method is never one, since Go calls
/// a method through its receiver, and a production caller does not reach a
/// test file's function (`resolve::drop_test_only`). One function is
/// `Exact`. None leaves the call unresolved by name: a builtin or code
/// outside the project. Several (one per build tag) leave it unresolved
/// with them as candidates.
#[allow(clippy::too_many_arguments)] // resolution context is genuinely wide
pub(crate) fn resolve_bare(
  root: &Path,
  deps: &DepGraph,
  file: &Path,
  source: &Qn,
  name: &str,
  symbol_table: &HashMap<String, Vec<Qn>>,
  callable_meta: &HashMap<Qn, CallableMeta>,
  marks: &TestMarks,
) -> (CallTarget, Confidence, Vec<Qn>) {
  let scope = Scope::new(root, deps, file, source);
  let exported = is_exported(name);
  let mut found: Vec<Qn> = symbol_table
    .get(name)
    .map_or(&[][..], Vec::as_slice)
    .iter()
    .filter(|qn| {
      crate::calls::resolve::qn_lang(qn) == Some(Lang::Go)
        && callable_meta
          .get(*qn)
          .is_some_and(|meta| meta.kind == "function")
        && scope.finds_bare(qn, exported)
    })
    .cloned()
    .collect();
  if !marks.is_test(file, source) {
    found.retain(|qn| !marks.is_test(Path::new(qn.file()), qn));
  }
  found.sort();
  found.dedup();
  match found.len() {
    1 => (
      CallTarget::Resolved(found.remove(0)),
      Confidence::Exact,
      Vec::new(),
    ),
    0 => (
      CallTarget::Bare(name.to_string()),
      Confidence::Ambiguous,
      Vec::new(),
    ),
    _ => (
      CallTarget::Bare(name.to_string()),
      Confidence::Ambiguous,
      found,
    ),
  }
}

/// Pass B's rule for a Go call through a receiver, from `source` in the
/// absolute path `file`: a name that starts in lower case is unexported, so
/// only its own package reaches it. `util.min()` or `v.flush()` on another
/// package's value is no call of that package's `min` or `flush`.
pub(crate) fn drop_unexported<'a>(
  lang: Option<Lang>,
  root: &Path,
  deps: &DepGraph,
  file: &Path,
  source: &Qn,
  name: &str,
  mut cands: Vec<&'a Cand<'a>>,
) -> Vec<&'a Cand<'a>> {
  if lang != Some(Lang::Go) || is_exported(name) || cands.is_empty() {
    return cands;
  }
  let scope = Scope::new(root, deps, file, source);
  cands.retain(|c| scope.own(c.qn));
  cands
}

/// Whether Go exports `name`: it starts with an upper-case letter.
fn is_exported(name: &str) -> bool {
  name.chars().next().is_some_and(char::is_uppercase)
}

/// Where a name in one Go file, inside the function `source`, finds its
/// declaration. A package is a directory and a package name, since one
/// directory can hold two: `models` and its external test package
/// `models_test`.
struct Scope<'a> {
  root: &'a Path,
  file: &'a Path,
  imports: &'a [DepEdge],
  /// The directories the file dot-imports, read from its imports rather
  /// than its edges: the dep graph keeps one edge per target file, under
  /// the first import's name, so `u "shop/a"` before `. "shop/a"` leaves
  /// no `.` edge (see [`aliased_dirs`]).
  dot_dirs: Vec<PathBuf>,
  source: &'a Qn,
  in_test: bool,
}

impl<'a> Scope<'a> {
  fn new(root: &'a Path, deps: &'a DepGraph, file: &'a Path, source: &'a Qn) -> Self {
    Self {
      root,
      file,
      imports: deps.forward.get(file).map_or(&[][..], Vec::as_slice),
      dot_dirs: aliased_dirs(deps, file, Some(".")),
      source,
      in_test: file.to_string_lossy().ends_with("_test.go"),
    }
  }

  /// The absolute directory `qn` is declared in.
  fn dir_of(&self, qn: &Qn) -> Option<PathBuf> {
    let path = self
      .root
      .join(qn.file().replace('/', std::path::MAIN_SEPARATOR_STR));
    path.parent().map(Path::to_path_buf)
  }

  /// Whether `qn` is declared in the file's own package.
  fn own(&self, qn: &Qn) -> bool {
    in_package_of(self.source)(qn)
  }

  /// Whether an import of `qn`'s package sees it. A `_test.go` file's
  /// declarations are seen only from a test file of the same directory in
  /// another package: `go test` compiles the package's own test files
  /// (`export_test.go`) into the package its external tests import, and no
  /// other import sees them.
  fn importable(&self, qn: &Qn) -> bool {
    !qn.file().ends_with("_test.go")
      || (self.in_test
        && self.dir_of(qn).as_deref() == self.file.parent()
        && package_of(qn) != package_of(self.source))
  }

  /// Whether a bare name finds `qn`: declared in the file's own package, or
  /// `exported` by a package the file dot-imports (`import . "shop/a"`).
  fn finds_bare(&self, qn: &Qn, exported: bool) -> bool {
    self.own(qn)
      || (exported
        && self.importable(qn)
        && self
          .dir_of(qn)
          .is_some_and(|dir| self.dot_dirs.contains(&dir)))
  }
}

/// The directories that `receiver` names as the alias of an import whose
/// path `file` also imports under another name (`a "shop/m"`, `b "shop/m"`):
/// the dep graph keeps one edge per target file, with the first import's
/// name, so the edge of `b` is the one `a` made. An edge carries its import
/// path, which tells it apart from the other imports of its line.
fn aliased_dirs(deps: &DepGraph, file: &Path, receiver: Option<&str>) -> Vec<PathBuf> {
  let (Some(alias), Some(raw)) = (receiver, deps.imports.get(file)) else {
    return Vec::new();
  };
  let edges = deps.forward.get(file).map_or(&[][..], Vec::as_slice);
  raw
    .iter()
    .filter(|i| i.local_name.as_deref() == Some(alias))
    .flat_map(|i| {
      edges
        .iter()
        .filter(move |e| e.raw_path.as_deref() == Some(i.spec.as_str()))
    })
    .filter_map(|e| e.target.parent().map(Path::to_path_buf))
    .collect()
}

/// Whether a Go call's `receiver` starts with a name an import of `file`
/// binds (`http.Get`, `lib.X.Read`): its alias, or the package name its path
/// ends in (`net/http` binds `http`, `github.com/go-chi/chi/v5` binds `chi`,
/// `gopkg.in/yaml.v3` binds `yaml`). Such a call is that package's, never
/// one of the caller's own package.
pub(crate) fn names_an_import(deps: &DepGraph, file: &Path, receiver: Option<&str>) -> bool {
  // `(http.DefaultClient).Get()` names `http` too, and so does
  // `( http.DefaultClient ).Get()`.
  let not_a_name = |c: char| !c.is_alphanumeric() && c != '_';
  let Some(first) =
    receiver.and_then(|r| r.trim_start_matches(not_a_name).split(not_a_name).next())
  else {
    return false;
  };
  deps.imports.get(file).is_some_and(|imports| {
    imports.iter().any(|i| match i.local_name.as_deref() {
      Some(alias) => alias == first,
      None => package_name(&i.spec) == first,
    })
  })
}

/// The package name an import path conventionally binds: its last segment,
/// or the one before a major version (`/v5`), without a `.v3` suffix.
fn package_name(spec: &str) -> &str {
  let mut segments = spec.trim_matches('"').rsplit('/');
  let last = segments.next().unwrap_or_default();
  let is_version = |s: &str| {
    s.strip_prefix('v')
      .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
  };
  let name = if is_version(last) {
    segments.next().unwrap_or(last)
  } else {
    last
  };
  match name.rsplit_once('.') {
    Some((stem, suffix)) if is_version(suffix) => stem,
    _ => name,
  }
}

/// Tells whether a qn is declared in the package of `source`, a Go qn: a Go
/// file sees every name its package declares, in any of its files, without
/// an import, as pass C's import closure holds the caller's own file (#183).
/// A method split from its type across the package's files is the common
/// case: `s.listen()` in `server.go`, with `listen` in `server_ops.go`. A
/// package is a directory and a name, since one directory can hold two:
/// `models` and its external test package `models_test`.
///
/// Reads the two qns alone, and turns most away on the directory: pass C
/// asks it of every candidate of every call the imports do not answer.
pub(crate) fn in_package_of(source: &Qn) -> impl Fn(&Qn) -> bool + '_ {
  let dir = &source.0[..source.file().rfind('/').map_or(0, |i| i + 1)];
  let package = package_of(source);
  move |qn| {
    let rest = qn.0.strip_prefix(dir).and_then(|r| r.split_once("::"));
    rest.is_some_and(|(file, _)| !file.contains('/'))
      && package.is_some()
      && package_of(qn) == package
  }
}

/// The package a Go qn declares it in (`a/a.go::a::Config` → `a`).
fn package_of(qn: &Qn) -> Option<&str> {
  let mut segments = qn.0.split("::");
  segments.next()?;
  let package = segments.next()?;
  segments.next().map(|_| package)
}

#[cfg(test)]
mod tests {
  use super::package_name;

  #[test]
  fn an_import_path_binds_its_package_name() {
    assert_eq!(package_name("\"net/http\""), "http");
    assert_eq!(package_name("github.com/go-chi/chi/v5"), "chi");
    assert_eq!(package_name("gopkg.in/yaml.v3"), "yaml");
    assert_eq!(package_name("github.com/x/go.vim"), "go.vim");
    assert_eq!(package_name("example.com/m/v2go"), "v2go");
  }
}
