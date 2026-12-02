//! Which callers are tests, decided per declaration rather than per file.
//!
//! A path tells a test file apart (`tests/`, `foo_test.go`), but Rust keeps
//! its unit tests inside the file they test, in a `#[cfg(test)]` module, or
//! in a file its parent loads with `#[cfg(test)] mod tests;`, and neither can
//! be seen from a path (#186). [`TestMarks`] answers from the call graph,
//! which records the declarations that are tests by their own marks
//! (`CallGraph::tests`) as it is built, so a query parses nothing.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::calls::graph::{CallGraph, Qn};

pub(crate) struct TestMarks<'g> {
  graph: &'g CallGraph,
  /// Per Rust file, whether its parent module declares it as test code.
  test_modules: RefCell<HashMap<PathBuf, bool>>,
}

impl<'g> TestMarks<'g> {
  pub(crate) fn new(graph: &'g CallGraph) -> Self {
    TestMarks {
      graph,
      test_modules: RefCell::new(HashMap::new()),
    }
  }

  /// Whether `caller`, declared in the repo-relative `file`, is test code:
  /// its file is, it is a test or sits inside one, or a module enclosing it
  /// is named `tests` or `test`. The declaration's own name is not a module:
  /// a plain `fn test()` in the library is not a test.
  pub(crate) fn is_test(&self, file: &Path, caller: &Qn) -> bool {
    let segments: Vec<&str> = caller.as_str().split("::").collect();
    let scopes = segments
      .get(1..segments.len().saturating_sub(1))
      .unwrap_or_default();
    self.graph.tests.contains(caller)
      || scopes.iter().any(|seg| *seg == "tests" || *seg == "test")
      || self.is_test_file(file)
  }

  /// Whether `file` is test code as a whole: a test file by its path, or a
  /// Rust module its parent declares as a test module. `file` is relative to
  /// the root, or absolute under it.
  pub(crate) fn is_test_file(&self, file: &Path) -> bool {
    let root = self.graph.root.as_path();
    let file = file.strip_prefix(root).unwrap_or(file);
    crate::file_filter::is_test_file(&root.join(file), root) || self.is_test_module_file(file)
  }

  /// Whether `file` is a Rust module its parent declares as a test module
  /// (`#[cfg(test)] mod tests;` in `src/lib.rs` for `src/tests.rs`), or one
  /// a test file declares. The parent is the file that can declare it:
  /// `lib.rs`, `main.rs` or `mod.rs` beside it, or `<dir>.rs` beside its
  /// directory.
  fn is_test_module_file(&self, file: &Path) -> bool {
    // A path outside the root has no parent module in the graph.
    if file.is_absolute() || file.extension().and_then(|e| e.to_str()) != Some("rs") {
      return false;
    }
    if let Some(&known) = self.test_modules.borrow().get(file) {
      return known;
    }
    // Recorded as not a test first, so a module tree that names itself
    // cannot recurse forever.
    self
      .test_modules
      .borrow_mut()
      .insert(file.to_path_buf(), false);
    let answer = self.declared_under_test(file);
    self
      .test_modules
      .borrow_mut()
      .insert(file.to_path_buf(), answer);
    answer
  }

  fn declared_under_test(&self, file: &Path) -> bool {
    let stem = file
      .file_stem()
      .and_then(|s| s.to_str())
      .unwrap_or_default();
    // A module's own file: `dir/name.rs`, or `dir/name/mod.rs`. Crate roots
    // declare modules but are none.
    let (name, dir) = match stem {
      "lib" | "main" => return false,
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
    let mut parents: Vec<PathBuf> = ["lib.rs", "main.rs", "mod.rs"]
      .iter()
      .map(|p| dir.join(p))
      .collect();
    if let (Some(up), Some(dir_name)) = (dir.parent(), dir.file_name()) {
      parents.push(up.join(format!("{}.rs", dir_name.to_string_lossy())));
    }
    parents.into_iter().any(|parent| {
      let module = Qn::new(format!(
        "{}::{}",
        parent.to_string_lossy().replace('\\', "/"),
        name
      ));
      self.graph.tests.contains(&module)
        || (self.graph.namespaces.contains(&module) && self.is_test_file(&parent))
    })
  }
}
