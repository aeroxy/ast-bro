//! The functions a call may reach, prepared once for every call of a name.
//!
//! A name like `get` has hundreds of functions and tens of thousands of
//! calls, so passes B and C look at a candidate far more often than there
//! are candidates: 60 million times in VS Code, for 161 thousand functions.
//! What their rules ask about one (its language, its file, whether it is
//! test code) is worked out here once per function, and a rule drops
//! candidates from a list of references.

use crate::calls::graph::{type_key, CallableMeta, Candidates, Qn};
use crate::calls::pass::file_rel;
use crate::calls::receiver::owner_type;
use crate::calls::resolve::qn_lang;
use crate::deps::resolver::Lang;
use crate::deps::DepGraph;
use crate::test_marks::TestMarks;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// One function, with what the rules of passes B and C read of it.
pub(crate) struct Cand<'a> {
  pub qn: &'a Qn,
  pub lang: Option<Lang>,
  pub meta: Option<&'a CallableMeta>,
  pub is_test: bool,
  /// `receiver::owner_type`, as written and as a type key. The key is the
  /// one of every language but Elixir, whose calls take no receiver rule.
  owner: Option<(&'a str, String)>,
  /// Its place among all functions, for [`Lists`].
  id: u32,
  /// Its file's number in [`Reach`]; `None` where the file's path is not
  /// UTF-8, so that no qn names it.
  file: Option<u32>,
}

impl Cand<'_> {
  pub(crate) fn owner(&self) -> Option<&str> {
    self.owner.as_ref().map(|(o, _)| *o)
  }

  pub(crate) fn owner_key(&self) -> Option<&str> {
    self.owner.as_ref().map(|(_, key)| key.as_str())
  }
}

/// The project's functions by name (`CallGraph::symbol_table`).
pub(crate) struct Symbols<'a> {
  by_name: HashMap<&'a str, Vec<Cand<'a>>>,
}

impl<'a> Symbols<'a> {
  pub(crate) fn new(
    symbol_table: &'a HashMap<String, Vec<Qn>>,
    callable_meta: &'a HashMap<Qn, CallableMeta>,
    marks: &TestMarks,
    reach: &Reach,
  ) -> Self {
    let mut id = 0;
    let by_name = symbol_table
      .iter()
      .map(|(name, qns)| {
        let cands = qns
          .iter()
          .map(|qn| {
            id += 1;
            Cand {
              qn,
              lang: qn_lang(qn),
              meta: callable_meta.get(qn),
              is_test: marks.is_test(Path::new(qn.file()), qn),
              owner: owner_type(qn).map(|o| (o, type_key(None, o))),
              id,
              file: reach.names.get(qn.file()).copied(),
            }
          })
          .collect();
        (name.as_str(), cands)
      })
      .collect();
    Symbols { by_name }
  }

  /// Every function named `name`.
  pub(crate) fn named(&self, name: &str) -> &[Cand<'a>] {
    self.by_name.get(name).map_or(&[], Vec::as_slice)
  }
}

/// The candidate lists of the unresolved edges, each held once: VS Code's
/// 356 thousand such edges share 31 thousand lists.
#[derive(Default)]
pub(crate) struct Lists(Mutex<HashMap<Vec<u32>, Candidates>>);

impl Lists {
  pub(crate) fn share(&self, cands: &[&Cand]) -> Candidates {
    let ids = cands.iter().map(|c| c.id).collect();
    self
      .0
      .lock()
      .unwrap()
      .entry(ids)
      .or_insert_with(|| cands.iter().map(|c| c.qn.clone()).collect())
      .clone()
  }
}

/// Which files each file's imports lead to.
pub(crate) struct Reach<'a> {
  numbers: HashMap<&'a Path, u32>,
  /// The numbers by the path a qn starts with. A file whose path below the
  /// root is not UTF-8 has none, as its qn names another path.
  names: HashMap<String, u32>,
  /// By number, the files a file imports when it loads, and those that it imports later.
  imports: Vec<[Vec<u32>; 2]>,
}

impl<'a> Reach<'a> {
  pub(crate) fn new(root: &Path, deps: &'a DepGraph) -> Self {
    let mut numbers: HashMap<&'a Path, u32> = HashMap::new();
    let mut number = |file: &'a Path| {
      let next = numbers.len() as u32;
      *numbers.entry(file).or_insert(next)
    };
    let edges: Vec<(u32, [Vec<u32>; 2])> = deps
      .forward
      .iter()
      .map(|(file, edges)| {
        let from = number(file);
        let mut targets = [Vec::new(), Vec::new()];
        for e in edges {
          targets[usize::from(e.scope.is_late())].push(number(&e.target));
        }
        (from, targets)
      })
      .collect();
    let mut imports = vec![[Vec::new(), Vec::new()]; numbers.len()];
    for (from, targets) in edges {
      imports[from as usize] = targets;
    }
    let names = numbers
      .iter()
      .filter(|(file, _)| file.strip_prefix(root).unwrap_or(file).to_str().is_some())
      .map(|(file, n)| (file_rel(root, file), *n))
      .collect();
    Reach {
      numbers,
      names,
      imports,
    }
  }

  /// `from` and every file it reaches in at most 8 imports: the files of
  /// `traverse::forward(deps, from, 8)`, but for what another file than `from`
  /// imports in a function or later still, whose names are its own. That walk
  /// clones each file's edge list and builds a hit per file, and resolved barrel
  /// imports put whole packages in a closure.
  pub(crate) fn closure(&self, from: &Path) -> Closure {
    let mut seen = Closure(vec![0; self.imports.len().div_ceil(64)]);
    let mut frontier: Vec<u32> = self.numbers.get(from).copied().into_iter().collect();
    for &file in &frontier {
      seen.insert(file);
    }
    for step in 0..8 {
      let mut next = Vec::new();
      for file in frontier {
        let [now, late] = &self.imports[file as usize];
        let late = late.iter().filter(|_| step == 0);
        for &target in now.iter().chain(late) {
          if seen.insert(target) {
            next.push(target);
          }
        }
      }
      if next.is_empty() {
        break;
      }
      frontier = next;
    }
    seen
  }

  /// Whether `closure` holds one of `files`.
  pub(crate) fn holds_any(&self, closure: &Closure, files: &HashSet<PathBuf>) -> bool {
    files
      .iter()
      .filter_map(|f| self.numbers.get(f.as_path()))
      .any(|&n| closure.has(n))
  }
}

/// The files the imports of one file lead to, itself included: a bit per
/// file number.
pub(crate) struct Closure(Vec<u64>);

impl Closure {
  /// Add `n`; whether it was missing.
  fn insert(&mut self, n: u32) -> bool {
    let word = &mut self.0[n as usize / 64];
    let bit = 1 << (n % 64);
    let missing = *word & bit == 0;
    *word |= bit;
    missing
  }

  fn has(&self, n: u32) -> bool {
    self.0[n as usize / 64] & (1 << (n % 64)) != 0
  }

  pub(crate) fn contains(&self, cand: &Cand) -> bool {
    cand.file.is_some_and(|n| self.has(n))
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// A qn names a file by its path as text, which is not the path of a file
  /// whose name is not UTF-8: it does not stand for that file, nor for
  /// another with the same text.
  #[cfg(unix)]
  #[test]
  fn a_closure_tells_apart_files_whose_names_are_not_utf_8() {
    use std::os::unix::ffi::OsStrExt;
    // The root's own name is no part of a qn, so it may be anything.
    let root = Path::new(std::ffi::OsStr::from_bytes(b"/r\xfd"));
    let file = |name: &[u8]| root.join(std::ffi::OsStr::from_bytes(name));
    let edge = |target: PathBuf| crate::deps::DepEdge {
      target,
      kind: crate::deps::graph::ImportKind::Bare,
      scope: crate::deps::extract::UseScope::default(),
      line: 1,
      local_name: None,
      raw_path: None,
    };
    let mut deps = DepGraph::empty(root.to_path_buf());
    deps
      .forward
      .insert(file(b"a\xfe.py"), vec![edge(file(b"x.py"))]);
    deps
      .forward
      .insert(file(b"a\xff.py"), vec![edge(file(b"y.py"))]);
    let reach = Reach::new(root, &deps);
    let reaches = |from: &[u8], name: &str| {
      let closure = reach.closure(&file(from));
      reach.names.get(name).is_some_and(|&n| closure.has(n))
    };
    assert!(reaches(b"a\xfe.py", "x.py"));
    assert!(reaches(b"a\xff.py", "y.py"));
    assert!(!reaches(b"a\xff.py", "x.py"));
    assert!(!reaches(b"a\xff.py", "a\u{fffd}.py"));
  }
}
