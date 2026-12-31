//! Which callers are tests, decided per declaration rather than per file.
//!
//! A path tells a test file apart (`tests/`, `foo_test.go`), but Rust keeps
//! its unit tests inside the file they test, in a `#[cfg(test)]` module, or
//! in a file its parent loads with `#[cfg(test)] mod tests;`, and neither can
//! be seen from a path (#186). [`TestMarks`] answers from the call graph,
//! which records the declarations that are tests by their own marks
//! (`CallGraph::tests`) as it is built, so a query parses nothing.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::calls::graph::{CallGraph, Qn};

pub(crate) struct TestMarks<'g> {
  root: &'g Path,
  /// `CallGraph::tests`, `namespaces` and `external_modules`.
  tests: &'g HashSet<Qn>,
  namespaces: &'g HashSet<Qn>,
  external_modules: &'g HashSet<Qn>,
  /// One lock around a whole answer: a module tree is walked with entries
  /// that are not final yet, which another thread must not read.
  files: Mutex<FileMarks>,
}

/// What is known about the files so far.
#[derive(Default)]
struct FileMarks {
  /// Per Rust file, whether its parent module declares it as test code.
  test_modules: HashMap<PathBuf, bool>,
  /// Whether a file is a test file by its path. The resolver asks for every
  /// function and every file, so each path is judged once.
  test_paths: HashMap<PathBuf, bool>,
}

impl<'g> TestMarks<'g> {
  pub(crate) fn new(graph: &'g CallGraph) -> Self {
    Self::of(
      &graph.root,
      &graph.tests,
      &graph.namespaces,
      &graph.external_modules,
    )
  }

  /// Marks read from the sets a graph is built from, for the resolver,
  /// which judges callers before the graph exists.
  pub(crate) fn of(
    root: &'g Path,
    tests: &'g HashSet<Qn>,
    namespaces: &'g HashSet<Qn>,
    external_modules: &'g HashSet<Qn>,
  ) -> Self {
    TestMarks {
      root,
      tests,
      namespaces,
      external_modules,
      files: Mutex::default(),
    }
  }

  /// `CallGraph::namespaces`: the module and namespace declarations.
  pub(crate) fn namespaces(&self) -> &'g HashSet<Qn> {
    self.namespaces
  }

  /// `CallGraph::external_modules`: the Rust `mod x;` declarations.
  pub(crate) fn external_modules(&self) -> &'g HashSet<Qn> {
    self.external_modules
  }

  /// Whether `caller`, declared in the repo-relative `file`, is test code:
  /// its file is, it is a test or sits inside one, or a module enclosing it
  /// is named `tests` or `test`. The declaration's own name is not a module
  /// (a plain `fn test()` in the library is not a test), and neither is a
  /// type's.
  pub(crate) fn is_test(&self, file: &Path, caller: &Qn) -> bool {
    self.is_marked(caller) || self.is_test_file(file)
  }

  /// [`Self::is_test`] without the file: whether `caller` is a test, sits
  /// inside one, or in a module named `tests` or `test`.
  pub(crate) fn is_marked(&self, caller: &Qn) -> bool {
    let segments: Vec<&str> = caller.as_str().split("::").collect();
    let in_test_module = (1..segments.len().saturating_sub(1)).any(|i| {
      matches!(segments[i], "tests" | "test")
        && self
          .namespaces
          .contains(&Qn::new(segments[..=i].join("::")))
    });
    self.tests.contains(caller) || in_test_module
  }

  /// Whether `file` is test code as a whole: a test file by its path, or a
  /// Rust module its parent declares as a test module. `file` is relative to
  /// the root, or absolute under it.
  pub(crate) fn is_test_file(&self, file: &Path) -> bool {
    self.file_is_test(file, &mut self.files.lock().unwrap())
  }

  fn file_is_test(&self, file: &Path, known: &mut FileMarks) -> bool {
    let root = self.root;
    let file = file.strip_prefix(root).unwrap_or(file);
    let by_path = known.test_paths.get(file).copied().unwrap_or_else(|| {
      let answer = crate::file_filter::is_test_file(&root.join(file), root);
      known.test_paths.insert(file.to_path_buf(), answer);
      answer
    });
    by_path || self.is_test_module_file(file, known)
  }

  /// Whether `file` is a Rust module that only test code loads: every
  /// `mod` declaring it is under test (`#[cfg(test)] mod tests;` in
  /// `src/lib.rs` for `src/tests.rs`) or in a test file, and there is one.
  /// A file the library also loads is compiled outside tests too.
  fn is_test_module_file(&self, file: &Path, known: &mut FileMarks) -> bool {
    // A path outside the root has no parent module in the graph.
    if file.is_absolute() || file.extension().and_then(|e| e.to_str()) != Some("rs") {
      return false;
    }
    if let Some(&answer) = known.test_modules.get(file) {
      return answer;
    }
    // Recorded as not a test first, so a module tree that names itself
    // cannot recurse forever.
    known.test_modules.insert(file.to_path_buf(), false);
    let answer = self.declared_under_test(file, known);
    known.test_modules.insert(file.to_path_buf(), answer);
    answer
  }

  fn declared_under_test(&self, file: &Path, known: &mut FileMarks) -> bool {
    let stem = file
      .file_stem()
      .and_then(|s| s.to_str())
      .unwrap_or_default();
    // `src/lib.rs` and `src/main.rs` are the crate roots Cargo builds, which
    // no `mod` of another crate turns into test code; a `lib.rs` elsewhere
    // may be a module, and is looked up like any other.
    if matches!(stem, "lib" | "main")
      && file.parent().and_then(|p| p.file_name()) == Some("src".as_ref())
    {
      return false;
    }
    // A module's own file: `dir/name.rs`, or `dir/name/mod.rs`.
    let (name, dir) = match stem {
      "mod" => match file.parent() {
        Some(own) => (
          own.file_name().and_then(|s| s.to_str()).unwrap_or_default(),
          own.parent().unwrap_or(Path::new("")),
        ),
        None => return false,
      },
      _ => (stem, file.parent().unwrap_or(Path::new(""))),
    };
    if name.is_empty() {
      return false;
    }
    // The files whose modules live in `dir` declare `name`: `lib.rs`,
    // `main.rs` or `mod.rs` in it, or `<dir>.rs` beside it. One level up,
    // an inline module declares it (`mod checks { mod fixtures; }` in
    // `src/lib.rs` for `src/checks/fixtures.rs`), and so on to the root.
    let mut declared = false;
    let mut path = vec![name.to_string()];
    let mut at = Some(dir);
    while let Some(d) = at {
      let mut parents: Vec<PathBuf> = ["lib.rs", "main.rs", "mod.rs"]
        .iter()
        .map(|p| d.join(p))
        .collect();
      if let (Some(up), Some(dir_name)) = (d.parent(), d.file_name()) {
        parents.push(up.join(format!("{}.rs", dir_name.to_string_lossy())));
      }
      for parent in parents {
        let module = Qn::new(format!(
          "{}::{}",
          parent.to_string_lossy().replace('\\', "/"),
          path.join("::")
        ));
        if !self.external_modules.contains(&module) {
          continue;
        }
        declared = true;
        // A module named `tests` or `test` is test code, as a scope is.
        let named_test = path.iter().any(|seg| seg == "tests" || seg == "test");
        if !named_test && !self.tests.contains(&module) && !self.file_is_test(&parent, known) {
          return false;
        }
      }
      let Some(dir_name) = d.file_name() else {
        break;
      };
      path.insert(0, dir_name.to_string_lossy().into_owned());
      at = d.parent();
    }
    declared
  }
}
