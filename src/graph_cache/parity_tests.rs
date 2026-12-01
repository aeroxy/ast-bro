//! An incremental update must give the call graph a cold build gives.
//!
//! The end-to-end tests compare one symbol's answer before and after a
//! change, so they check the edge their author thought of. These tests
//! compare the whole call graph: every edge, its confidence and
//! candidates, the reverse index, the symbol tables, and the counts. A
//! change that leaves any other edge stale fails here too.

use super::{cache, ensure_with_calls, get_or_init, shared};
use serde_json::Value;
use std::path::Path;

fn write(root: &Path, rel: &str, body: &str) {
  let p = root.join(rel);
  std::fs::create_dir_all(p.parent().unwrap()).unwrap();
  std::fs::write(p, body).unwrap();
}

fn remove(root: &Path, rel: &str) {
  std::fs::remove_file(root.join(rel)).unwrap();
}

/// Copy the source tree, not the cache, so a cold build of the same
/// content leaves the incremental cache in `from` untouched.
fn copy_tree(from: &Path, to: &Path) {
  for entry in std::fs::read_dir(from).unwrap() {
    let entry = entry.unwrap();
    if entry.file_name() == ".ast-bro" {
      continue;
    }
    let (src, dst) = (entry.path(), to.join(entry.file_name()));
    if entry.file_type().unwrap().is_dir() {
      std::fs::create_dir_all(&dst).unwrap();
      copy_tree(&src, &dst);
    } else {
      std::fs::copy(&src, &dst).unwrap();
    }
  }
}

/// Sort what has no order by contract: map keys, and the members of the
/// edge lists, sets and name tables a `HashMap` or a walk fills.
fn normalize(v: Value) -> Value {
  match v {
    Value::Object(m) => {
      let mut pairs: Vec<(String, Value)> = m.into_iter().map(|(k, v)| (k, normalize(v))).collect();
      pairs.sort_by(|a, b| a.0.cmp(&b.0));
      Value::Object(pairs.into_iter().collect())
    }
    Value::Array(a) => {
      let mut items: Vec<Value> = a.into_iter().map(normalize).collect();
      items.sort_by_key(|x| x.to_string());
      Value::Array(items)
    }
    other => other,
  }
}

/// The call graph as an answer: everything but the build's own bookkeeping
/// (where and when it ran, how long it took).
fn calls_answer(root: &Path, rebuild: bool) -> Value {
  // The root a query uses, as `load_for_symbol_query` finds it.
  let root = &crate::project_root::find_root_for(root).unwrap();
  shared::forget(root);
  let graph = if rebuild {
    ensure_with_calls(root, true).unwrap()
  } else {
    // A cached graph without its calls half would be promoted by a fresh
    // build, and the comparison would test nothing.
    let graph = get_or_init(root).unwrap();
    assert!(
      graph.calls.is_some(),
      "the cache lost its call graph, so the update was not exercised"
    );
    graph
  };
  let mut v = serde_json::to_value(graph.calls.as_ref().unwrap()).unwrap();
  let obj = v.as_object_mut().unwrap();
  obj.remove("root");
  obj.remove("built_at");
  obj["stats"].as_object_mut().unwrap().remove("build_ms");
  normalize(v)
}

/// Describe the first difference between two answers, so a failure names
/// the stale entry instead of printing two whole graphs.
fn first_difference(path: &str, a: &Value, b: &Value) -> Option<String> {
  match (a, b) {
    (Value::Object(x), Value::Object(y)) => {
      let keys: std::collections::BTreeSet<&String> = x.keys().chain(y.keys()).collect();
      keys.into_iter().find_map(|k| {
        let (l, r) = (
          x.get(k).unwrap_or(&Value::Null),
          y.get(k).unwrap_or(&Value::Null),
        );
        first_difference(&format!("{path}.{k}"), l, r)
      })
    }
    _ if a == b => None,
    _ => Some(format!("{path}\n  incremental: {a}\n  cold:        {b}")),
  }
}

/// Build the cache with its call graph, then apply each step in turn. After
/// each step, the updated call graph must equal a cold build of a copy of
/// the same tree. The updates chain: step two patches what step one left.
fn incremental_matches_cold(root: &Path, steps: &[&dyn Fn(&Path)]) {
  calls_answer(root, true);
  for (i, step) in steps.iter().enumerate() {
    step(root);
    assert!(
      matches!(
        cache::load_with_delta(root),
        cache::LoadOutcome::Stale { .. }
      ),
      "step {i}: the cache saw no change, so the update was not exercised"
    );
    let incremental = calls_answer(root, false);
    let copy = tempfile::tempdir().unwrap();
    copy_tree(root, copy.path());
    let cold = calls_answer(copy.path(), true);
    if let Some(diff) = first_difference("calls", &incremental, &cold) {
      panic!("step {i}: the update and a cold build differ at {diff}");
    }
  }
}

#[test]
fn a_go_package_added_after_its_importer() {
  // The importer calls through an alias of a package that does not exist
  // yet; the package then arrives, then leaves again.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(root, "go.mod", "module example.com/m\n\ngo 1.21\n");
  write(
    root,
    "main.go",
    "package main\n\nimport x \"example.com/m/util\"\n\nfunc main() { x.Helper() }\n",
  );
  incremental_matches_cold(
    root,
    &[
      &|r| write(r, "util/u.go", "package util\n\nfunc Helper() {}\n"),
      &|r| remove(r, "util/u.go"),
    ],
  );
}

#[test]
fn a_typescript_import_whose_module_leaves_and_returns() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(root, "package.json", "{\"name\": \"app\"}\n");
  write(root, "src/a.ts", "export function real() {}\n");
  write(
    root,
    "src/b.ts",
    "import { real as alias } from './a';\nexport function go() { alias(); }\n",
  );
  incremental_matches_cold(
    root,
    &[
      &|r| remove(r, "src/a.ts"),
      &|r| write(r, "src/a.ts", "export function real() {}\n"),
      &|r| {
        write(
          r,
          "src/a.ts",
          "export class A { real() {} }\nexport function real() {}\n",
        )
      },
    ],
  );
}

#[test]
fn a_python_class_named_like_its_import_through_unrelated_edits() {
  // The local subclass shadows the imported base; an edit elsewhere must
  // keep the binding pass A made in the caller's own file.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    root,
    "base.py",
    "class Client:\n    def send(self):\n        pass\n",
  );
  write(
    root,
    "app.py",
    "from base import Client\n\nclass Client(Client):\n    def send(self):\n        pass\n\ndef run():\n    Client().send()\n",
  );
  write(root, "other.py", "def noop():\n    pass\n");
  incremental_matches_cold(
    root,
    &[
      &|r| write(r, "other.py", "def noop():\n    return 1\n"),
      &|r| {
        write(
          r,
          "base.py",
          "class Client:\n    def send(self):\n        return 1\n",
        )
      },
    ],
  );
}
