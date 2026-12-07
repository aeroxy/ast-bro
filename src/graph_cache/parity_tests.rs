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

/// Sort map keys, at every depth: `serde_json` keeps insertion order, and a
/// `HashMap` inserts in no fixed order. Lists keep their order here.
fn sort_keys(v: Value) -> Value {
  match v {
    Value::Object(m) => {
      let mut pairs: Vec<(String, Value)> = m.into_iter().map(|(k, v)| (k, sort_keys(v))).collect();
      pairs.sort_by(|a, b| a.0.cmp(&b.0));
      Value::Object(pairs.into_iter().collect())
    }
    Value::Array(a) => Value::Array(a.into_iter().map(sort_keys).collect()),
    other => other,
  }
}

fn sort_list(v: &mut Value) {
  if let Value::Array(items) = v {
    items.sort_by_key(|x| x.to_string());
  }
}

/// Sort only the lists that have no order by contract: each value of the
/// maps that collect qns or edges as the walk meets them, and the
/// namespace set. A list inside an edge or a type keeps its order:
/// `nesting` is searched innermost first, `candidates` is the order rows
/// are shown in, and `bases` is the order a lookup tries.
fn normalize(v: Value) -> Value {
  let mut v = sort_keys(v);
  let obj = v.as_object_mut().unwrap();
  for map in [
    "forward",
    "reverse",
    "symbol_table",
    "type_by_name",
    "implementors",
  ] {
    for list in obj[map].as_object_mut().unwrap().values_mut() {
      sort_list(list);
    }
  }
  sort_list(&mut obj["namespaces"]);
  sort_list(&mut obj["tests"]);
  sort_list(&mut obj["external_modules"]);
  sort_list(&mut obj["type_aliases"]);
  sort_list(&mut obj["package_names"]);
  v
}

/// How the update reaches the cached graph.
#[derive(Clone, Copy, Debug)]
enum UpdatePath {
  /// A new process: the CLI loads `graph.bin` and patches it.
  Disk,
  /// A long session (`ast-bro mcp`): the registry's graph from the previous
  /// query is patched in memory.
  Session,
}

/// The call graph as an answer: everything but the build's own bookkeeping
/// (where and when it ran, how long it took).
fn calls_answer(root: &Path, rebuild: bool, via: UpdatePath) -> Value {
  // The root a query uses, as `load_for_symbol_query` finds it.
  let root = &crate::project_root::find_root_for(root).unwrap();
  let graph = if rebuild {
    shared::forget(root);
    ensure_with_calls(root, true).unwrap()
  } else {
    if let UpdatePath::Disk = via {
      shared::forget(root);
    }
    let patches = shared::IN_MEMORY_PATCHES.with(std::cell::Cell::get);
    // A build has no calls half, which the query would then promote by a
    // fresh build: the comparison would test nothing.
    let graph = get_or_init(root).unwrap();
    assert!(
      graph.calls.is_some(),
      "the cache lost its call graph, so the update was not exercised"
    );
    // A failed in-memory patch falls back to loading `graph.bin` and
    // patching that, which the Disk path tests already. Removing the file
    // cannot rule that out: a removed file tells the session to reload
    // (#164).
    if let UpdatePath::Session = via {
      assert_eq!(
        shared::IN_MEMORY_PATCHES.with(std::cell::Cell::get),
        patches + 1,
        "the session reloaded `graph.bin` instead of patching its graph"
      );
    }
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

/// For each update path: write the fixture with `setup` into a new
/// directory, build the cache with its call graph, then apply each step in
/// turn. After each step, the updated call graph must equal a cold build of
/// a copy of the same tree. The updates chain: step two patches what step
/// one left.
fn incremental_matches_cold(setup: &dyn Fn(&Path), steps: &[&dyn Fn(&Path)]) {
  for via in [UpdatePath::Disk, UpdatePath::Session] {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    // `find_root_for` stops at the nearest `.git`, even past a manifest.
    // Without one here, a temp directory inside a checkout would make the
    // checkout the root, and the Session path would delete its cache.
    std::fs::create_dir_all(root.join(".git")).unwrap();
    setup(root);
    calls_answer(root, true, via);
    for (i, step) in steps.iter().enumerate() {
      step(root);
      assert!(
        matches!(
          cache::load_with_delta(root),
          cache::LoadOutcome::Stale { .. }
        ),
        "{via:?}, step {i}: the cache saw no change, so the update was not exercised"
      );
      let incremental = calls_answer(root, false, via);
      let copy = tempfile::tempdir().unwrap();
      copy_tree(root, copy.path());
      let cold = calls_answer(copy.path(), true, via);
      if let Some(diff) = first_difference("calls", &incremental, &cold) {
        panic!("{via:?}, step {i}: the update and a cold build differ at {diff}");
      }
    }
  }
}

#[test]
fn a_go_package_added_after_its_importer() {
  // The importer calls through an alias of a package that does not exist
  // yet; the package then arrives, then leaves again.
  let setup = |root: &Path| {
    write(root, "go.mod", "module example.com/m\n\ngo 1.21\n");
    write(
      root,
      "main.go",
      "package main\n\nimport x \"example.com/m/util\"\n\nfunc main() { x.Helper() }\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "util/u.go", "package util\n\nfunc Helper() {}\n"),
      &|r| remove(r, "util/u.go"),
    ],
  );
}

#[test]
fn a_go_bare_call_whose_package_gains_and_loses_its_target() {
  // `Helper()` names the caller's own package, whose `Helper` arrives in a
  // sibling file, then gets a build-tag twin, then leaves. The imported
  // package's `Helper` never counts (#171).
  let setup = |root: &Path| {
    write(root, "go.mod", "module example.com/m\n\ngo 1.21\n");
    write(root, "util/u.go", "package util\n\nfunc Helper() {}\n");
    write(
      root,
      "app/a.go",
      "package app\n\nimport \"example.com/m/util\"\n\nfunc Run() { Helper(); util.Helper() }\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "app/b.go",
          "//go:build linux\n\npackage app\n\nfunc Helper() {}\n",
        )
      },
      &|r| {
        write(
          r,
          "app/c.go",
          "//go:build !linux\n\npackage app\n\nfunc Helper() {}\n",
        )
      },
      &|r| {
        remove(r, "app/b.go");
        remove(r, "app/c.go");
      },
    ],
  );
}

#[test]
fn a_cpp_function_that_gains_and_loses_internal_linkage() {
  // `b.cpp` calls the `log_it` it declares, which `a.cpp` defines, then
  // makes `static`, then moves into an unnamed namespace, then exposes
  // again: only the first and the last take the call (#172).
  let exposed = "int log_it(int x) { return x; }\nint use_a() { return log_it(1); }\n";
  let setup = move |root: &Path| {
    write(root, "a.cpp", exposed);
    write(
      root,
      "b.cpp",
      "int log_it(int x);\nint use_b() { return log_it(3); }\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "a.cpp",
          "static int log_it(int x) { return x; }\nint use_a() { return log_it(1); }\n",
        )
      },
      &|r| {
        write(
          r,
          "a.cpp",
          "namespace {\nint log_it(int x) { return x; }\n}\nint use_a() { return log_it(1); }\n",
        )
      },
      &move |r| write(r, "a.cpp", exposed),
    ],
  );
}

#[test]
fn a_cpp_homonym_that_loses_and_regains_internal_linkage() {
  // `c.cpp` calls `f`: `a.cpp`'s is the one candidate while `b.cpp`'s is
  // `static`, and the two are ambiguous once `b.cpp`'s is not (#172).
  let setup = |root: &Path| {
    write(root, "a.cpp", "int f(int x) { return x; }\n");
    write(root, "b.cpp", "static int f(int x) { return x; }\n");
    write(
      root,
      "c.cpp",
      "int f(int x);\nint use_c() { return f(1); }\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "b.cpp", "int f(int x) { return x; }\n"),
      &|r| write(r, "b.cpp", "static int f(int x) { return x; }\n"),
    ],
  );
}

#[test]
fn a_python_bare_call_whose_only_function_arrives_and_leaves() {
  // A method of the name stays throughout; a bare call never reaches it,
  // so the call binds only while the function exists (#167, #109).
  let setup = |root: &Path| {
    write(
      root,
      "store.py",
      "class Store:\n    def add(self, x):\n        return x\n",
    );
    write(root, "calc.py", "def total(a, b):\n    return add(a, b)\n");
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "ops.py", "def add(a, b):\n    return a + b\n"),
      &|r| remove(r, "ops.py"),
    ],
  );
}

#[test]
fn a_python_builtin_call_beside_a_module_that_gains_the_name() {
  // No import binds `open`, so it is the builtin, and a module that comes
  // to define an `open` is no target; a star import of it then is (#166).
  let setup = |root: &Path| {
    write(root, "app.py", "def go():\n    return open(\"x\")\n");
    write(root, "other.py", "def unrelated():\n    return 1\n");
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "tools.py", "def open(path):\n    return path\n"),
      &|r| {
        write(
          r,
          "app.py",
          "from tools import *\n\n\ndef go():\n    return open(\"x\")\n",
        )
      },
      &|r| remove(r, "tools.py"),
    ],
  );
}

#[test]
fn a_homonym_appears_beside_a_single_match() {
  // `shared()` binds the one `shared` there is; a second one in a new file
  // leaves a cold build ambiguous, and the update has to agree (#239).
  let setup = |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    );
    write(root, "src/lib.rs", "pub mod a;\npub mod b;\n");
    write(root, "src/a.rs", "pub fn shared() -> i32 { 1 }\n");
    write(root, "src/b.rs", "pub fn run() -> i32 { shared() }\n");
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(r, "src/lib.rs", "pub mod a;\npub mod b;\npub mod c;\n");
        write(r, "src/c.rs", "pub fn shared() -> i32 { 2 }\n");
      },
      &|r| remove(r, "src/c.rs"),
    ],
  );
}

#[test]
fn a_homonym_arrives_as_another_language_s_leaves() {
  // A Python `shared` goes and a Rust one arrives in the same update: the
  // count of `shared`s is unchanged, and the Rust caller still gains a
  // candidate (#239).
  let setup = |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    );
    write(root, "src/lib.rs", "pub mod a;\npub mod b;\n");
    write(root, "src/a.rs", "pub fn shared() -> i32 { 1 }\n");
    write(root, "src/b.rs", "pub fn run() -> i32 { shared() }\n");
    write(root, "tool.py", "def shared():\n    return 3\n");
  };
  incremental_matches_cold(
    &setup,
    &[&|r| {
      remove(r, "tool.py");
      write(r, "src/lib.rs", "pub mod a;\npub mod b;\npub mod c;\n");
      write(r, "src/c.rs", "pub fn shared() -> i32 { 2 }\n");
    }],
  );
}

#[test]
fn a_typescript_import_whose_module_leaves_and_returns() {
  let setup = |root: &Path| {
    write(root, "package.json", "{\"name\": \"app\"}\n");
    write(root, "src/a.ts", "export function real() {}\n");
    write(
      root,
      "src/b.ts",
      "import { real as alias } from './a';\nexport function go() { alias(); }\n",
    );
  };
  incremental_matches_cold(
    &setup,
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
  // `Client.send(None)` names the local subclass, which pass A finds in
  // the caller's own file (Exact) although the name is also an import
  // binding. An edit elsewhere must keep that edge, as a cold build does. The first two
  // steps leave the graph as it is; the third adds a function.
  let setup = |root: &Path| {
    write(
      root,
      "base.py",
      "class Client:\n    def send(self):\n        pass\n",
    );
    write(
    root,
    "app.py",
    "from base import Client\n\nclass Client(Client):\n    def send(self):\n        pass\n\ndef run():\n    Client.send(None)\n",
  );
    write(root, "other.py", "def noop():\n    pass\n");
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "other.py", "def noop():\n    return 1\n"),
      &|r| {
        write(
          r,
          "base.py",
          "class Client:\n    def send(self):\n        return 1\n",
        )
      },
      // A change the graph must show, so an update that keeps the old
      // graph fails here too.
      &|r| {
        write(
          r,
          "base.py",
          "class Client:\n    def send(self):\n        return 1\n\ndef helper():\n    pass\n",
        )
      },
    ],
  );
}

#[test]
fn a_python_module_added_later_and_removed_again() {
  // While `vendor` is outside the project, `client.get()` can only be a
  // method. Once `vendor.py` arrives, `client` may be a module, and the
  // update must resolve the call again by the cold rules.
  let setup = |root: &Path| {
    write(
      root,
      "cli.py",
      "class Client:\n    def get(self):\n        pass\n",
    );
    write(root, "helpers.py", "def get():\n    pass\n");
    write(
      root,
      "main.py",
      "from vendor import client\nimport cli\nimport helpers\n\ndef go():\n    client.get()\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[&|r| write(r, "vendor.py", "client = None\n"), &|r| {
      remove(r, "vendor.py")
    }],
  );
}

#[test]
#[ignore = "#91"]
fn a_second_definition_in_a_new_file() {
  // `pct` has one definition, so the call resolves to it. A new file
  // with a second `pct` makes the call ambiguous.
  let setup = |root: &Path| {
    write(root, "caller.py", "def run():\n    return pct(1)\n");
    write(root, "zeta.py", "def pct(n):\n    return n\n");
  };
  incremental_matches_cold(
    &setup,
    &[&|r| write(r, "alpha.py", "def pct(n):\n    return n * 2\n")],
  );
}

#[test]
#[ignore = "#91"]
fn a_nearer_override_in_a_middle_class() {
  // `Dog.run` calls `self.speak()`, which only `Animal` defines. Once
  // `Mid` defines `speak` too, the call must resolve again.
  let setup = |root: &Path| {
    write(
      root,
      "animal.py",
      "class Animal:\n    def speak(self):\n        return 0\n",
    );
    write(
      root,
      "mid.py",
      "from animal import Animal\n\n\nclass Mid(Animal):\n    def other(self):\n        return 1\n",
    );
    write(
      root,
      "dog.py",
      "from mid import Mid\n\n\nclass Dog(Mid):\n    def run(self):\n        return self.speak()\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[&|r| {
      write(
        r,
        "mid.py",
        "from animal import Animal\n\n\nclass Mid(Animal):\n    def other(self):\n        return 1\n\n    def speak(self):\n        return 2\n",
      )
    }],
  );
}

#[test]
#[ignore = "#91"]
fn an_import_edit_in_a_third_file() {
  // `main.ts` defines nothing new and imports nothing new, but the
  // import closure of `main.ts` now reaches a second `save`.
  let setup = |root: &Path| {
    write(root, "package.json", "{\"name\": \"app\"}\n");
    write(
      root,
      "models.ts",
      "export class Cart {\n  save() { return 1; }\n}\n",
    );
    write(
      root,
      "store.ts",
      "export class Store {\n  save() { return 2; }\n}\n",
    );
    write(
      root,
      "service.ts",
      "import { Cart } from './models';\nexport function make() { return new Cart(); }\n",
    );
    write(
      root,
      "main.ts",
      "import { make } from './service';\nexport function run(obj: any) {\n  make();\n  return obj.save();\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[&|r| {
      write(
        r,
        "service.ts",
        "import { Cart } from './models';\nimport { Store } from './store';\nexport function make() { return new Cart(); }\nexport const s = Store;\n",
      )
    }],
  );
}

#[test]
fn a_rust_path_whose_first_name_the_project_gains_and_loses() {
  // `Vec::new()` and `std::fs::read()` start outside the project and are
  // `External`, until the project declares a `Vec` and a `std` module, with
  // no edit to the caller (#145). Then they go back.
  let setup = |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    );
    write(root, "src/lib.rs", "pub mod a;\npub mod b;\n");
    write(
      root,
      "src/a.rs",
      "pub struct Config;\nimpl Config {\n    pub fn new() -> Config { Config }\n}\npub fn read(p: &str) -> usize { p.len() }\n",
    );
    write(
      root,
      "src/b.rs",
      "use crate::a::Config;\n\
       pub fn run() -> usize {\n    let v: Vec<u8> = Vec::new();\n    std::fs::read(\"p\").map(|b| b.len()).unwrap_or(0) + v.len()\n}\n\
       pub fn make() -> Config { Config::new() }\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "src/c.rs",
          "pub struct Vec;\nimpl Vec {\n    pub fn new() -> Vec { Vec }\n}\n",
        );
        write(
          r,
          "src/std/fs.rs",
          "pub fn read(p: &str) -> usize { p.len() }\n",
        );
      },
      &|r| {
        remove(r, "src/c.rs");
        remove(r, "src/std/fs.rs");
      },
    ],
  );
}

#[test]
fn a_rust_use_whose_crate_becomes_a_project_module_and_goes() {
  // `WalkBuilder::new()` after `use ignore::WalkBuilder;` starts at
  // `ignore`, outside the project, until the project has an `ignore`
  // module (#145).
  let setup = |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    );
    write(root, "src/lib.rs", "pub mod a;\npub mod b;\n");
    write(
      root,
      "src/a.rs",
      "pub struct Config;\nimpl Config {\n    pub fn new() -> Config { Config }\n}\n",
    );
    write(
      root,
      "src/b.rs",
      "use crate::a::Config;\nuse ignore::WalkBuilder;\n\
       pub fn walk() -> Config {\n    WalkBuilder::new();\n    Config::new()\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "src/ignore.rs", "pub fn helper() {}\n"),
      &|r| remove(r, "src/ignore.rs"),
    ],
  );
}

#[test]
fn a_rust_type_alias_that_arrives_and_leaves() {
  // `Settings::new()` starts outside the project until a file declares
  // `type Settings`, with no edit to the caller (#145).
  let setup = |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    );
    write(root, "src/lib.rs", "pub mod a;\npub mod b;\n");
    write(
      root,
      "src/a.rs",
      "pub struct Config;\nimpl Config {\n    pub fn new() -> Config { Config }\n}\n",
    );
    write(
      root,
      "src/b.rs",
      "use crate::a::Config;\npub fn make() -> Config {\n    Settings::new()\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "src/c.rs", "pub type Settings = crate::a::Config;\n"),
      &|r| remove(r, "src/c.rs"),
    ],
  );
}

#[test]
fn a_rust_workspace_member_that_arrives_and_leaves() {
  // `foo_core::read()` starts outside the project until a member named
  // `foo-core` has a library root, with no edit to the caller (#145).
  let setup = |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[workspace]\nmembers = [\"crates/core\", \"crates/app\"]\n",
    );
    write(
      root,
      "crates/core/Cargo.toml",
      "[package]\nname = \"foo-core\"\nversion = \"0.1.0\"\n",
    );
    write(
      root,
      "crates/app/Cargo.toml",
      "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    );
    write(
      root,
      "crates/app/src/lib.rs",
      "pub fn read(p: &str) -> usize { p.len() }\npub fn run() -> usize {\n    foo_core::read(\"p\")\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "crates/core/src/lib.rs",
          "pub fn read(p: &str) -> usize { p.len() }\n",
        )
      },
      &|r| remove(r, "crates/core/src/lib.rs"),
    ],
  );
}

#[test]
fn a_rust_workspace_member_that_is_renamed() {
  // `foo_core::read()` starts in the project while the member in
  // `crates/core` is named `foo-core`, and outside it once the member is
  // renamed: an edit to a member manifest alone, with no source edit, has
  // to reach the cache (#145).
  let setup = |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[workspace]\nmembers = [\"crates/core\", \"crates/app\"]\n",
    );
    write(
      root,
      "crates/core/Cargo.toml",
      "[package]\nname = \"foo-core\"\nversion = \"0.1.0\"\n",
    );
    write(
      root,
      "crates/core/src/lib.rs",
      "pub fn read(p: &str) -> usize { p.len() }\n",
    );
    write(
      root,
      "crates/app/Cargo.toml",
      "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    );
    write(
      root,
      "crates/app/src/main.rs",
      "fn main() {\n    foo_core::read(\"p\");\n}\n",
    );
  };
  let named = |name: &'static str| {
    move |r: &Path| {
      write(
        r,
        "crates/core/Cargo.toml",
        &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n"),
      )
    }
  };
  incremental_matches_cold(&setup, &[&named("bar-core"), &named("foo-core")]);
}

#[test]
fn a_rust_lib_name_that_arrives_and_leaves() {
  // `public_api::read()` in a test crate starts in the project while the
  // manifest names the library `public_api`, and outside it before and
  // after: an edit to `[lib] name` alone has to reach the cache.
  let setup = |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"pkg\"\nversion = \"0.1.0\"\n",
    );
    write(
      root,
      "src/lib.rs",
      "pub fn read(p: &str) -> usize { p.len() }\n",
    );
    write(
      root,
      "tests/it.rs",
      "fn t() {\n    public_api::read(\"p\");\n}\n",
    );
  };
  let lib = |r: &Path| {
    write(
      r,
      "Cargo.toml",
      "[package]\nname = \"pkg\"\nversion = \"0.1.0\"\n\n[lib]\nname = \"public_api\"\n",
    )
  };
  let plain = |r: &Path| {
    write(
      r,
      "Cargo.toml",
      "[package]\nname = \"pkg\"\nversion = \"0.1.0\"\n",
    )
  };
  incremental_matches_cold(&setup, &[&lib, &plain]);
}

#[test]
fn a_rust_trait_call_whose_impl_arrives_and_leaves() {
  // `let o: Opts = Default::default();` names the project's `default`
  // methods while a file implements `Default`, is `External` without it,
  // and goes back to passes B and C when the project declares a `Default`
  // of its own (#145).
  let setup = |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    );
    write(root, "src/lib.rs", "pub mod a;\npub mod b;\n");
    write(root, "src/a.rs", "pub struct Opts {\n    pub a: u8,\n}\n");
    write(
      root,
      "src/b.rs",
      "use crate::a::Opts;\npub fn make() -> u8 {\n    let o: Opts = Default::default();\n    o.a\n}\n\
       pub fn literal() -> Opts {\n    Opts { ..Default::default() }\n}\n",
    );
  };
  let with_impl = |r: &Path| {
    write(
      r,
      "src/c.rs",
      "use crate::a::Opts;\nimpl Default for Opts {\n    fn default() -> Self {\n        Opts { a: 1 }\n    }\n}\n",
    )
  };
  incremental_matches_cold(
    &setup,
    &[
      &with_impl,
      &|r| write(r, "src/e.rs", "pub struct Default;\n"),
      &|r| remove(r, "src/e.rs"),
      &|r| {
        write(
          r,
          "src/d.rs",
          "use crate::a::Opts;\nimpl Opts {\n    pub fn default() -> Opts {\n        Opts { a: 2 }\n    }\n}\n",
        )
      },
      &|r| {
        remove(r, "src/c.rs");
        remove(r, "src/d.rs");
      },
    ],
  );
}

#[test]
fn a_rust_path_into_a_type_that_goes_and_returns() {
  // `Holder::new()` binds the project's `Holder::new` while `Holder` is
  // declared, and is `External` once the type and its module are gone
  // (#145).
  let setup = |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    );
    write(root, "src/lib.rs", "pub mod b;\npub mod holder;\n");
    write(
      root,
      "src/holder.rs",
      "pub struct Holder;\nimpl Holder {\n    pub fn new() -> Holder { Holder }\n}\n",
    );
    write(root, "src/b.rs", "pub fn make() {\n    Holder::new();\n}\n");
  };
  incremental_matches_cold(
    &setup,
    &[&|r| remove(r, "src/holder.rs"), &|r| {
      write(
        r,
        "src/holder.rs",
        "pub struct Holder;\nimpl Holder {\n    pub fn new() -> Holder { Holder }\n}\n",
      )
    }],
  );
}

const CARGO_X: &str = "[package]\nname = \"x\"\nversion = \"0.1.0\"\n";

#[test]
fn a_rust_module_path_whose_file_arrives_and_leaves() {
  // `crate::engine::compute()` and `super::engine::compute()` look their
  // name up in `src/engine.rs`, which arrives, gains a homonym in another
  // module, stops declaring the name, and leaves (#228).
  let setup = |root: &Path| {
    write(root, "Cargo.toml", CARGO_X);
    write(
      root,
      "src/lib.rs",
      "pub mod b;\npub mod engine;\npub mod other;\n",
    );
    write(root, "src/other.rs", "pub fn compute() {}\n");
    write(
      root,
      "src/b.rs",
      "pub fn go() {\n    crate::engine::compute();\n    super::engine::compute();\n    crate::engine::Engine::new();\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "src/engine.rs",
          "pub fn compute() {}\npub struct Engine;\nimpl Engine {\n    pub fn new() -> Engine { Engine }\n}\n",
        )
      },
      &|r| write(r, "src/third.rs", "pub fn compute() {}\n"),
      &|r| write(r, "src/engine.rs", "pub fn calculate() {}\n"),
      &|r| remove(r, "src/engine.rs"),
    ],
  );
}

#[test]
fn a_rust_module_file_that_moves_into_its_folder() {
  // `src/a/util.rs` becomes `src/a/util/mod.rs`, and the call follows; a
  // `src/util.rs` one level up is never the module (#135).
  let setup = |root: &Path| {
    write(root, "Cargo.toml", CARGO_X);
    write(root, "src/lib.rs", "mod a;\nmod util;\n");
    write(root, "src/util.rs", "pub fn helper() {}\n");
    write(root, "src/a.rs", "mod b;\nmod util;\n");
    write(root, "src/a/util.rs", "pub fn helper() {}\n");
    write(
      root,
      "src/a/b.rs",
      "use super::util;\npub fn go() {\n    util::helper();\n    super::util::helper();\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        remove(r, "src/a/util.rs");
        write(r, "src/a/util/mod.rs", "pub fn helper() {}\n");
      },
      &|r| remove(r, "src/a/util/mod.rs"),
    ],
  );
}

#[test]
fn a_rust_library_root_that_arrives_for_the_package_name() {
  // `x::run()` in `src/main.rs` names the library, which arrives later and
  // then leaves (#154).
  let setup = |root: &Path| {
    write(root, "Cargo.toml", CARGO_X);
    write(
      root,
      "src/main.rs",
      "mod other;\nfn main() {\n    x::run();\n}\n",
    );
    write(root, "src/other.rs", "pub fn run() {}\n");
  };
  incremental_matches_cold(
    &setup,
    &[&|r| write(r, "src/lib.rs", "pub fn run() {}\n"), &|r| {
      remove(r, "src/lib.rs")
    }],
  );
}

#[test]
fn a_rust_bare_module_path_whose_module_arrives_and_leaves() {
  // `engine::compute()` in the crate root starts outside the project until
  // `src/engine.rs` arrives, and then names that module.
  let setup = |root: &Path| {
    write(root, "Cargo.toml", CARGO_X);
    write(
      root,
      "src/lib.rs",
      "mod engine;\nmod other;\npub fn go() {\n    engine::compute();\n}\n",
    );
    write(root, "src/other.rs", "pub fn compute() {}\n");
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "src/engine.rs", "pub fn compute() {}\n"),
      &|r| remove(r, "src/engine.rs"),
    ],
  );
}

#[test]
fn a_rust_child_module_named_like_the_package_arrives_and_leaves() {
  // In package `engine`, `engine::run()` and `r()` after
  // `use engine::run as r;` in `src/lib.rs` name the child module once
  // `src/engine.rs` arrives, and the library again when it leaves or the
  // package is renamed.
  let setup = |root: &Path| {
    write(root, "Cargo.toml", "[package]\nname = \"engine\"\n");
    write(
      root,
      "src/lib.rs",
      "pub mod engine;\nuse engine::run as r;\npub fn run() {}\n\
       pub fn go() {\n    engine::run();\n    r();\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "src/engine.rs", "pub fn run() {}\n"),
      &|r| write(r, "Cargo.toml", CARGO_X),
      &|r| write(r, "Cargo.toml", "[package]\nname = \"engine\"\n"),
      &|r| remove(r, "src/engine.rs"),
    ],
  );
}

#[test]
fn a_python_module_binding_whose_module_comes_and_goes() {
  // `utils.run()` after `import utils` names `utils.py`, which arrives,
  // gets a homonym in another imported module, stops declaring `run`, and
  // leaves (#203). `a.run()` after `from pkg import a` follows `pkg/a.py`
  // until `pkg/__init__.py` declares an `a` of its own.
  let setup = |root: &Path| {
    write(root, "other.py", "def run():\n    pass\n");
    write(root, "pkg/__init__.py", "");
    write(root, "pkg/a.py", "def run():\n    pass\n");
    write(
      root,
      "main.py",
      "import utils\nimport other\nfrom pkg import a\n\ndef go():\n    utils.run()\n    a.run()\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "utils.py", "def run():\n    pass\n"),
      &|r| write(r, "third.py", "def run():\n    pass\n"),
      &|r| write(r, "pkg/__init__.py", "def a():\n    pass\n"),
      &|r| write(r, "utils.py", "def walk():\n    pass\n"),
      &|r| remove(r, "utils.py"),
    ],
  );
}

#[test]
fn a_python_package_that_gains_and_loses_an_import_of_the_name() {
  // `a.run()` after `from pkg import a` names `pkg/a.py` until
  // `pkg/__init__.py` imports an `a` (or holds a star import), which Python
  // takes before the submodule, and again once the import goes.
  let setup = |root: &Path| {
    write(root, "pkg/__init__.py", "");
    write(root, "pkg/a.py", "def run():\n    pass\n");
    write(
      root,
      "pkg/impl.py",
      "class a:\n    @staticmethod\n    def run():\n        pass\n",
    );
    write(
      root,
      "main.py",
      "from pkg import a\n\ndef go():\n    a.run()\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "pkg/__init__.py", "from .impl import a\n"),
      &|r| write(r, "pkg/__init__.py", ""),
      &|r| write(r, "pkg/__init__.py", "from .impl import *\n"),
      &|r| remove(r, "pkg/__init__.py"),
    ],
  );
}

#[test]
fn a_python_package_variable_named_like_a_submodule_comes_and_goes() {
  // `a.run()` after `from pkg import a` names `pkg/a.py` until
  // `pkg/__init__.py` assigns `a`, which Python takes before the
  // submodule, and again once the assignment goes.
  let setup = |root: &Path| {
    write(root, "pkg/__init__.py", "");
    write(root, "pkg/a.py", "def run():\n    pass\n");
    write(
      root,
      "main.py",
      "from pkg import a\n\ndef go():\n    a.run()\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "pkg/__init__.py", "a = object()\n"),
      &|r| write(r, "pkg/__init__.py", "b = object()\n"),
      &|r| write(r, "pkg/__init__.py", "a: object = object()\n"),
      &|r| {
        write(
          r,
          "pkg/__init__.py",
          "try:\n    from .impl import a\nexcept ImportError:\n    a = None\n",
        )
      },
      &|r| write(r, "pkg/__init__.py", "x, y = 1, 2\n"),
      &|r| remove(r, "pkg/__init__.py"),
    ],
  );
}

#[test]
fn a_typescript_namespace_import_whose_module_comes_and_goes() {
  let setup = |root: &Path| {
    write(root, "b.ts", "export function helper() {}\n");
    write(
      root,
      "main.ts",
      "import * as a from \"./a\";\nimport * as b from \"./b\";\n\nexport function go() {\n  a.helper();\n  b.helper();\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "a.ts", "export function helper() {}\n"),
      &|r| write(r, "a.ts", "export * from \"./b\";\n"),
      &|r| remove(r, "a.ts"),
    ],
  );
}

#[test]
fn a_rust_package_name_edit_for_a_path_through_it() {
  // `mycli::run()` names the library once the package is called `mycli`,
  // with no edit to the caller (#154).
  let setup = |root: &Path| {
    write(root, "Cargo.toml", CARGO_X);
    write(root, "src/lib.rs", "pub mod other;\npub fn run() {}\n");
    write(root, "src/other.rs", "pub fn run() {}\n");
    write(root, "src/main.rs", "fn main() {\n    mycli::run();\n}\n");
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "Cargo.toml", "[package]\nname = \"mycli\"\n"),
      &|r| write(r, "Cargo.toml", CARGO_X),
    ],
  );
}

#[test]
fn a_rust_receiver_type_that_arrives_and_leaves() {
  // `b.size()` with `b: &Boxx` reaches `Boxx::size` while the project
  // declares `Boxx`, and no project method while it does not (#277). A
  // trait it stops implementing, a second `Boxx`, a method its `impl` in
  // another file adds, and an alias of the name each change the answer
  // with no edit to the caller.
  let setup = |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    );
    write(
      root,
      "src/lib.rs",
      "pub mod boxx;\npub mod extra;\npub mod other;\npub mod u;\n",
    );
    write(
      root,
      "src/other.rs",
      "pub trait Shape {\n    fn area(&self) -> usize { 0 }\n}\n\
       pub struct Other;\nimpl Other {\n    pub fn size(&self) -> usize { 1 }\n    pub fn more(&self) -> usize { 1 }\n    pub fn area(&self) -> usize { 1 }\n}\n",
    );
    write(
      root,
      "src/u.rs",
      "use crate::boxx::Boxx;\nuse crate::other::Other;\n\
       pub fn f(b: &Boxx, o: &Other) -> usize {\n    b.size() + b.more() + b.area() + o.size() + b.len()\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "src/boxx.rs",
          "pub struct Boxx;\nimpl Boxx {\n    pub fn size(&self) -> usize { 0 }\n}\n\
           impl crate::other::Shape for Boxx {}\n",
        )
      },
      &|r| {
        write(
          r,
          "src/boxx.rs",
          "pub struct Boxx;\nimpl Boxx {\n    pub fn size(&self) -> usize { 0 }\n}\n",
        )
      },
      &|r| {
        write(
          r,
          "src/extra.rs",
          "use crate::boxx::Boxx;\nimpl Boxx {\n    pub fn more(&self) -> usize { 0 }\n}\n",
        )
      },
      &|r| remove(r, "src/extra.rs"),
      &|r| {
        write(
          r,
          "src/extra.rs",
          "pub struct Boxx;\nimpl Boxx {\n    pub fn size(&self) -> usize { 2 }\n}\n",
        )
      },
      &|r| write(r, "src/boxx.rs", "pub type Boxx = crate::other::Other;\n"),
      &|r| {
        remove(r, "src/boxx.rs");
        remove(r, "src/extra.rs");
      },
    ],
  );
}

#[test]
fn a_rust_receiver_type_imported_under_another_name_that_arrives_and_leaves() {
  // `c.load()` with `c: &Cfg` after `use crate::a::Config as Cfg;` reaches
  // `Config::load` while the project declares it, and `t.load()` with
  // `t: TempDir` from outside the project is ruled out by its type while a
  // project `load` exists, which `callers` reads off the edge (#277).
  let setup = |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    );
    write(root, "src/lib.rs", "pub mod a;\npub mod u;\n");
    write(
      root,
      "src/u.rs",
      "use crate::a::Config as Cfg;\nuse tempfile::TempDir;\n\
       pub fn f(c: &Cfg, t: TempDir) {\n    c.load();\n    t.load();\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "src/a.rs",
          "pub struct Config;\nimpl Config {\n    pub fn load(&self) {}\n}\n",
        )
      },
      &|r| write(r, "src/a.rs", "pub struct Config;\n"),
      &|r| {
        write(
          r,
          "src/a.rs",
          "pub struct Config;\nimpl Config {\n    pub fn load(&self) {}\n}\n",
        )
      },
      &|r| remove(r, "src/a.rs"),
    ],
  );
}

#[test]
fn a_rust_receiver_type_s_trait_impl_and_another_type_s_method() {
  // `f.b_default()` with `f: &Foo` reaches the default method of a trait
  // that an `impl` in another file gives `Foo`, and `f.go()` reaches no
  // method of another struct but one of a trait (#277). Each changes with
  // no edit to the caller.
  let setup = |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    );
    write(
      root,
      "src/lib.rs",
      "pub mod c;\npub mod ext;\npub mod foo;\npub mod u;\n",
    );
    write(root, "src/foo.rs", "pub struct Foo;\n");
    write(
      root,
      "src/ext.rs",
      "pub trait B {\n    fn b_default(&self) {}\n}\n",
    );
    write(
      root,
      "src/c.rs",
      "pub struct C;\nimpl C {\n    pub fn go(&self) {}\n}\n",
    );
    write(
      root,
      "src/u.rs",
      "use crate::ext::B;\nuse crate::foo::Foo;\n\
       pub fn f(f: &Foo) {\n    f.b_default();\n    f.go();\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "src/ext.rs",
          "use crate::foo::Foo;\npub trait B {\n    fn b_default(&self) {}\n}\nimpl B for Foo {}\n",
        )
      },
      &|r| write(r, "src/c.rs", "pub trait C {\n    fn go(&self) {}\n}\n"),
      &|r| {
        write(
          r,
          "src/ext.rs",
          "pub trait B {\n    fn b_default(&self) {}\n}\n",
        )
      },
      &|r| {
        write(
          r,
          "src/c.rs",
          "pub struct C;\nimpl C {\n    pub fn go(&self) {}\n}\n",
        )
      },
    ],
  );
}

#[test]
fn a_rust_project_type_that_implements_a_std_trait_arrives_and_leaves() {
  // `w.flush()` with `w: &mut dyn Write` reaches the `flush` of a project
  // type that implements `Write`, and no project method once `Sink` holds
  // the same method but implements no `Write` (#277).
  let setup = |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    );
    write(root, "src/lib.rs", "pub mod s;\npub mod u;\n");
    write(root, "src/s.rs", "pub struct Sink;\n");
    write(
      root,
      "src/u.rs",
      "use crate::s::Sink;\nuse std::io::Write;\n\
       pub fn emit(w: &mut dyn Write, _s: Sink) {\n    let _ = w.flush();\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "src/s.rs",
          "pub struct Sink;\nimpl std::io::Write for Sink {\n    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> { Ok(b.len()) }\n    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }\n}\n",
        )
      },
      &|r| {
        write(
          r,
          "src/s.rs",
          "pub struct Sink;\nimpl Sink {\n    pub fn flush(&mut self) {}\n}\n",
        )
      },
      &|r| write(r, "src/s.rs", "pub struct Sink;\n"),
    ],
  );
}

#[test]
fn a_receiver_type_s_base_that_arrives_and_leaves() {
  // `s.size()` with `s: Sub` reaches the `size` of `Sub`'s base, and
  // nothing once `Sub` loses the base or the base loses `size` (#277).
  let setup = |root: &Path| {
    write(
      root,
      "base.py",
      "class Base:\n    def size(self):\n        return 0\n",
    );
    write(
      root,
      "other.py",
      "class Other:\n    def size(self):\n        return 1\n",
    );
    write(
      root,
      "sub.py",
      "from base import Base\n\n\nclass Sub(Base):\n    def run(self):\n        return 1\n",
    );
    write(
      root,
      "caller.py",
      "from sub import Sub\nfrom other import Other\n\n\ndef f(s: Sub):\n    return s.size()\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "sub.py",
          "from base import Base\n\n\nclass Sub:\n    def run(self):\n        return 1\n",
        )
      },
      &|r| {
        write(
          r,
          "sub.py",
          "from base import Base\n\n\nclass Sub(Base):\n    def run(self):\n        return 1\n",
        )
      },
      &|r| {
        write(
          r,
          "sub.py",
          "from base import Base\n\n\nclass Sub(Base):\n    def size(self):\n        return 3\n",
        )
      },
      &|r| {
        write(
          r,
          "base.py",
          "class Base:\n    def other(self):\n        return 0\n",
        )
      },
    ],
  );
}

#[test]
fn a_rust_receiver_type_whose_crate_becomes_a_project_module_and_goes() {
  // `e.kind()` with `e: Error` after `use ext::Error;` reaches no project
  // method while `ext` is another crate, and `ext::Error::kind` once
  // `src/ext.rs` declares it (#277).
  let setup = |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    );
    write(root, "src/lib.rs", "pub mod err;\npub mod u;\n");
    write(
      root,
      "src/err.rs",
      "pub struct Error;\nimpl Error {\n    pub fn kind(&self) -> u8 { 0 }\n}\n",
    );
    write(
      root,
      "src/u.rs",
      "use ext::Error;\npub fn f(e: Error) -> u8 {\n    e.kind()\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(r, "src/lib.rs", "pub mod err;\npub mod ext;\npub mod u;\n");
        write(
          r,
          "src/ext.rs",
          "pub struct Error;\nimpl Error {\n    pub fn kind(&self) -> u8 { 1 }\n}\n",
        );
      },
      &|r| {
        write(r, "src/lib.rs", "pub mod err;\npub mod u;\n");
        remove(r, "src/ext.rs");
      },
    ],
  );
}

#[test]
fn a_python_receiver_type_whose_import_becomes_a_project_class_and_goes() {
  // `d.get_time()` with `d: Date` after `from vendor import Date` keeps its
  // candidates while the import is external, and reaches `vendor.Date`
  // once the project declares it (#277).
  let setup = |root: &Path| {
    write(
      root,
      "model.py",
      "class Date:\n    def get_time(self):\n        return 0\n",
    );
    write(
      root,
      "use.py",
      "from vendor import Date\n\n\ndef t(d: Date):\n    return d.get_time()\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "vendor.py",
          "class Date:\n    def get_time(self):\n        return 1\n",
        )
      },
      &|r| remove(r, "vendor.py"),
    ],
  );
}
