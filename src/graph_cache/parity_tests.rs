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
  sort_list(&mut obj["values"]);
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
  let calls = graph.calls.as_ref().unwrap();
  let mut v = serde_json::to_value(calls).unwrap();
  let obj = v.as_object_mut().unwrap();
  // Derived, not stored: what `callers` reads after a patch must be the
  // patched graph's.
  let callers = |q| serde_json::to_value(calls.callers_of(q).collect::<Vec<_>>()).unwrap();
  let reverse = calls
    .called()
    .map(|q| (q.to_string(), callers(q)))
    .collect();
  obj.insert("reverse".into(), Value::Object(reverse));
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

const CLOCK_H: &str = "#ifdef __cplusplus\nclass Clock {\n public:\n  void tick();\n};\n#endif\n";
const FREE_TICK: &str = "#include \"clock.h\"\nextern \"C\" void tick(void) {}\n";
const MEMBER_TICK: &str = "#include \"clock.h\"\nvoid Clock::tick() {}\n";

#[test]
fn a_cpp_function_a_c_file_calls_becomes_a_member_and_back() {
  // Both definitions are `clock.cpp::tick`, and C can call only the free one.
  let setup = |root: &Path| {
    write(root, "clock.h", CLOCK_H);
    write(root, "clock.cpp", FREE_TICK);
    write(
      root,
      "main.c",
      "void tick(void);\nvoid run_c(void) { tick(); }\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[&|r| write(r, "clock.cpp", MEMBER_TICK), &|r| {
      write(r, "clock.cpp", FREE_TICK)
    }],
  );
}

#[test]
fn a_cpp_member_that_becomes_a_homonym_of_a_c_function() {
  // `main.c` calls `tick`: `tick.c`'s is the one candidate while
  // `clock.cpp`'s is a member, and the two are ambiguous once it is not.
  let setup = |root: &Path| {
    write(root, "clock.h", CLOCK_H);
    write(root, "clock.cpp", MEMBER_TICK);
    write(root, "tick.c", "void tick(void) {}\n");
    write(
      root,
      "main.c",
      "void tick(void);\nvoid run_c(void) { tick(); }\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[&|r| write(r, "clock.cpp", FREE_TICK), &|r| {
      write(r, "clock.cpp", MEMBER_TICK)
    }],
  );
}

#[test]
fn a_static_function_that_gains_an_out_of_line_member_of_its_name() {
  // Both are `clock.cpp::tick`. The merged entry must stay out of a C
  // caller's reach at every step, as a cold build leaves it.
  let class = "class Clock { public: void tick(); };\n";
  let setup = move |root: &Path| {
    write(
      root,
      "clock.cpp",
      &format!("{class}static void tick(void) {{}}\n"),
    );
    write(
      root,
      "main.c",
      "void tick(void);\nvoid run_c(void) { tick(); }\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &move |r| {
        write(
          r,
          "clock.cpp",
          &format!("{class}static void tick(void) {{}}\nvoid Clock::tick() {{}}\n"),
        )
      },
      &move |r| {
        write(
          r,
          "clock.cpp",
          &format!("{class}static void tick(void) {{}}\n"),
        )
      },
    ],
  );
}

#[test]
fn a_field_initializer_s_calls_change_and_leave() {
  // A field is the source of its initializer's calls (#181): an update that
  // edits the initializer, then drops the field, equals a cold build.
  let setup = |root: &Path| {
    write(
      root,
      "Lib.java",
      "class Lib {\n    static int a() { return 1; }\n    static int b() { return 2; }\n}\n",
    );
    write(
      root,
      "App.java",
      "class App {\n    static final int SEED = Lib.a();\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "App.java",
          "class App {\n    static final int SEED = Lib.b();\n}\n",
        )
      },
      &|r| {
        write(
          r,
          "App.java",
          "class App {\n    int run() { return Lib.b(); }\n}\n",
        )
      },
    ],
  );
}

#[test]
fn a_go_method_moves_between_the_files_of_its_package() {
  // `s.listen()` reaches `listen` in whichever file of the package declares
  // it (#183): beside its type, in another file, then gone.
  let setup = |root: &Path| {
    write(root, "go.mod", "module example.com/srv\n\ngo 1.21\n");
    write(
      root,
      "server.go",
      "package srv\n\ntype Server struct{}\n\nfunc (s *Server) Start() { s.listen() }\n",
    );
    write(
      root,
      "server_ops.go",
      "package srv\n\nfunc (s *Server) listen() {}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "server.go",
          "package srv\n\ntype Server struct{}\n\nfunc (s *Server) Start() { s.listen() }\n\nfunc (s *Server) listen() {}\n",
        );
        write(r, "server_ops.go", "package srv\n");
      },
      &|r| {
        write(
          r,
          "server.go",
          "package srv\n\ntype Server struct{}\n\nfunc (s *Server) Start() { s.listen() }\n",
        );
        write(
          r,
          "server_ops.go",
          "package srv\n\nfunc (s *Server) listen() {}\n",
        );
      },
      &|r| remove(r, "server_ops.go"),
    ],
  );
}

#[test]
fn a_field_turns_into_a_method_of_its_name() {
  // A field whose initializer calls something is in `callable_meta` as a
  // member (#181). When a method takes its qn, the name gains a definition,
  // and `Use.go()`'s call bound to `Lib.helper` is ambiguous again, as in a
  // cold build.
  let setup = |root: &Path| {
    write(
      root,
      "Lib.java",
      "class Lib {\n    static int helper() { return 1; }\n    static int seed() { return 2; }\n}\n",
    );
    write(
      root,
      "App.java",
      "class App {\n    int helper = Lib.seed();\n}\n",
    );
    write(
      root,
      "Use.java",
      "class Use {\n    int go() { return helper(); }\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "App.java",
          "class App {\n    int helper() { return 2; }\n}\n",
        )
      },
      &|r| {
        write(
          r,
          "App.java",
          "class App {\n    int helper = Lib.seed();\n}\n",
        )
      },
    ],
  );
}

#[test]
fn a_method_turns_into_a_field_of_its_name() {
  // `Use.go()` calls the one `helper`, a method of `App`. When a field takes
  // its qn, that qn is an initializer member (#181), which no call binds to,
  // so the call is unresolved, as in a cold build.
  let setup = |root: &Path| {
    write(
      root,
      "Lib.java",
      "class Lib {\n    static int seed() { return 2; }\n}\n",
    );
    write(
      root,
      "App.java",
      "class App {\n    int helper() { return 2; }\n}\n",
    );
    write(
      root,
      "Use.java",
      "class Use {\n    int go() { return helper(); }\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "App.java",
          "class App {\n    int helper = Lib.seed();\n}\n",
        )
      },
      &|r| {
        write(
          r,
          "App.java",
          "class App {\n    int helper() { return 2; }\n}\n",
        )
      },
    ],
  );
}

#[test]
fn a_go_call_answered_by_its_package_meets_an_import_through_another_file() {
  // `s.Read()` finds no `Read` through the caller's imports and takes its
  // package's (#183). When a package the caller imports starts importing one
  // that declares `Read`, a cold build answers through the imports, with no
  // edit to the caller.
  let setup = |root: &Path| {
    write(root, "go.mod", "module example.com/m\n\ngo 1.21\n");
    write(
      root,
      "app/a.go",
      "package app\n\nimport \"example.com/m/b\"\n\nfunc Use(s *S) { b.Touch(); s.Read() }\n",
    );
    write(
      root,
      "app/local.go",
      "package app\n\ntype S struct{}\n\ntype Local struct{}\n\nfunc (l *Local) Read() {}\n",
    );
    write(root, "b/b.go", "package b\n\nfunc Touch() {}\n");
    write(
      root,
      "lib/lib.go",
      "package lib\n\ntype Reader struct{}\n\nfunc (r *Reader) Read() {}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "b/b.go",
          "package b\n\nimport _ \"example.com/m/lib\"\n\nfunc Touch() {}\n",
        )
      },
      &|r| write(r, "b/b.go", "package b\n\nfunc Touch() {}\n"),
    ],
  );
}

#[test]
fn a_call_answered_through_the_imports_meets_a_change_to_another_file_s_imports() {
  // `s.read()` takes the one `read` the caller's imports reach. A file it
  // imports bringing in a second, or dropping the one, changes the cold
  // answer with no edit to the caller or to either `read`.
  let setup = |root: &Path| {
    write(
      root,
      "a.py",
      "import b\n\ndef use(s):\n    b.touch()\n    s.read()\n",
    );
    write(root, "b.py", "import lib\n\ndef touch():\n    pass\n");
    write(
      root,
      "lib.py",
      "class Reader:\n    def read(self):\n        pass\n",
    );
    write(
      root,
      "other.py",
      "class Other:\n    def read(self):\n        pass\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "b.py",
          "import lib\nimport other\n\ndef touch():\n    pass\n",
        )
      },
      &|r| write(r, "b.py", "import other\n\ndef touch():\n    pass\n"),
      &|r| write(r, "b.py", "def touch():\n    pass\n"),
    ],
  );
}

#[test]
fn a_receiver_call_to_its_own_file_meets_a_second_candidate() {
  // `X.new.helper` finds its own file's `helper` as the one candidate its
  // requires reach: pass C's answer, not pass A's, though it is in the
  // caller's file. A second candidate makes a cold build say ambiguous,
  // whether a required file starts requiring it or starts defining it.
  let setup = |root: &Path| {
    write(
      root,
      "a.rb",
      "require_relative 'c'\n\nclass X\n  def helper\n  end\nend\n\ndef use\n  X.new.helper\nend\n",
    );
    write(root, "c.rb", "# empty\n");
    write(root, "b.rb", "class Y\n  def helper\n  end\nend\n");
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "c.rb", "require_relative 'b'\n"),
      &|r| write(r, "c.rb", "# empty again\n"),
      &|r| write(r, "c.rb", "class Z\n  def helper\n  end\nend\n"),
      &|r| write(r, "c.rb", "# and again\n"),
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
fn a_second_definition_that_goes_away() {
  // The star import reaches one of two `pct`, which makes the call Inferred.
  // With one `pct` left it is Exact.
  let setup = |root: &Path| {
    write(root, "near.py", "def pct(n):\n    return n\n");
    write(root, "far.py", "def pct(n):\n    return n * 2\n");
    write(
      root,
      "caller.py",
      "from near import *\n\n\ndef run():\n    return pct(1)\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[&|r| remove(r, "far.py"), &|r| {
      write(r, "far.py", "def pct(n):\n    return n * 2\n")
    }],
  );
}

#[test]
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
fn a_rust_extern_crate_self_alias_that_arrives_and_leaves() {
  // `facade::Config::new()` in `b.rs` starts in the project while the
  // crate root has `extern crate self as facade;`, with no edit to `b.rs`.
  let lib = "pub mod a;\npub mod b;\n";
  let setup = move |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    );
    write(root, "src/lib.rs", lib);
    write(
      root,
      "src/a.rs",
      "pub struct Config;\nimpl Config {\n    pub fn new() -> Config { Config }\n}\n",
    );
    write(
      root,
      "src/b.rs",
      "pub fn make() {\n    facade::a::Config::new();\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "src/lib.rs",
          &format!("extern crate self as facade;\n{lib}"),
        )
      },
      &|r| write(r, "src/lib.rs", lib),
    ],
  );
}

#[test]
fn a_rust_renaming_use_a_glob_brings_in_arrives_and_leaves() {
  // `Settings::new()` in `b.rs` may start in the project while `re.rs`
  // renames `Config` to `Settings`, which `use crate::re::*;` brings in,
  // with no edit to `b.rs`; an inline module's `use` counts too.
  let lib = "pub mod a;\npub mod b;\npub mod re;\n";
  let setup = move |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    );
    write(root, "src/lib.rs", lib);
    write(
      root,
      "src/a.rs",
      "pub struct Config;\nimpl Config {\n    pub fn new() -> Config { Config }\n}\n",
    );
    write(
      root,
      "src/b.rs",
      "use crate::re::*;\npub fn make() {\n    Settings::new();\n}\n",
    );
    write(root, "src/re.rs", "pub use crate::a::Config;\n");
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "src/re.rs", "pub use crate::a::Config as Settings;\n"),
      &|r| write(r, "src/re.rs", "pub use crate::a::Config;\n"),
      &|r| {
        write(
          r,
          "src/lib.rs",
          &format!("{lib}pub mod inner {{\n    pub use crate::a::Config as Settings;\n}}\n"),
        )
      },
      &|r| write(r, "src/lib.rs", lib),
    ],
  );
}

#[test]
fn a_rust_std_trait_impl_that_arrives_beside_a_std_type_of_its_name() {
  // `std::io::Error::new(..)` is std's while the project has no
  // `impl std::error::Error`, and stays std's when one arrives for `MyErr`,
  // which has its own `new`: the two std paths name two items.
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
      "#[derive(Debug)]\npub struct MyErr;\nimpl MyErr {\n    pub fn new() -> Self { MyErr }\n}\n\
       impl std::fmt::Display for MyErr {\n    fn fmt(&self, _f: &mut std::fmt::Formatter) -> std::fmt::Result { Ok(()) }\n}\n",
    );
    write(
      root,
      "src/b.rs",
      "pub fn go() {\n    let _e = std::io::Error::new(std::io::ErrorKind::Other, \"x\");\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(r, "src/lib.rs", "pub mod a;\npub mod b;\npub mod c;\n");
        write(
          r,
          "src/c.rs",
          "use crate::a::MyErr;\nimpl std::error::Error for MyErr {}\n",
        );
      },
      &|r| {
        remove(r, "src/c.rs");
        write(r, "src/lib.rs", "pub mod a;\npub mod b;\n");
      },
    ],
  );
}

#[test]
fn a_rust_use_that_renames_an_impl_s_trait_arrives_and_leaves() {
  // `impl StdError for MyErr` implements `Error` only while the file has
  // `use std::error::Error as StdError;`: then `std::error::Error::source`
  // in another file is a possible call to `MyErr::source`, else std's.
  let with_use = "use std::error::Error as StdError;\n";
  let impl_ = "#[derive(Debug)]\npub struct MyErr;\n\
               impl std::fmt::Display for MyErr {\n    fn fmt(&self, _f: &mut std::fmt::Formatter) -> std::fmt::Result { Ok(()) }\n}\n\
               impl StdError for MyErr {\n    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> { None }\n}\n";
  let setup = move |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    );
    write(root, "src/lib.rs", "pub mod a;\npub mod b;\n");
    write(root, "src/a.rs", &format!("{with_use}{impl_}"));
    write(
      root,
      "src/b.rs",
      "use crate::a::MyErr;\npub fn go(e: &MyErr) {\n    let _ = std::error::Error::source(e);\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[&|r| write(r, "src/a.rs", impl_), &|r| {
      write(r, "src/a.rs", &format!("{with_use}{impl_}"))
    }],
  );
}

#[test]
fn a_rust_use_in_an_inline_module_that_renames_an_impl_s_trait_arrives_and_leaves() {
  // The same with the `use` and the impl in an inline module of `a.rs`.
  let impl_ = "#[derive(Debug)]\n    pub struct MyErr;\n    \
               impl std::fmt::Display for MyErr {\n        fn fmt(&self, _f: &mut std::fmt::Formatter) -> std::fmt::Result { Ok(()) }\n    }\n    \
               impl StdError for MyErr {\n        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> { None }\n    }\n";
  let with_use = format!("pub mod m {{\n    use std::error::Error as StdError;\n    {impl_}}}\n");
  let without = format!("pub mod m {{\n    {impl_}}}\n");
  let setup = {
    let with_use = with_use.clone();
    move |root: &Path| {
      write(
        root,
        "Cargo.toml",
        "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
      );
      write(root, "src/lib.rs", "pub mod a;\npub mod b;\n");
      write(root, "src/a.rs", &with_use);
      write(
        root,
        "src/b.rs",
        "use crate::a::m::MyErr;\npub fn go(e: &MyErr) {\n    let _ = std::error::Error::source(e);\n}\n",
      );
    }
  };
  incremental_matches_cold(
    &setup,
    &[&|r| write(r, "src/a.rs", &without), &|r| {
      write(r, "src/a.rs", &with_use)
    }],
  );
}

#[test]
fn a_rust_std_type_with_a_project_impl_that_becomes_a_project_alias() {
  // `String::make()` starts outside the project, and the project's
  // `impl Factory for String` is its one possible callee, until a file
  // declares `type String`: then passes B and C decide it, which also see
  // `Other::make`. The impl sits in another file (`a.rs`) and in the
  // caller's own file (`b.rs`).
  for (impl_file, user) in [
    ("src/a.rs", "use crate::a::Factory;\npub fn go() {\n    let _s = String::make();\n}\n"),
    (
      "src/b.rs",
      "use crate::a::Factory;\nimpl Factory for String {\n    fn make() -> String { String::new() }\n}\n\
       pub fn go() {\n    let _s = String::make();\n}\n",
    ),
  ] {
    let setup = move |root: &Path| {
      write(
        root,
        "Cargo.toml",
        "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
      );
      write(root, "src/lib.rs", "pub mod a;\npub mod b;\n");
      let factory = "pub trait Factory {\n    fn make() -> Self;\n}\n\
                     pub struct Other;\nimpl Other {\n    pub fn make() {}\n}\n";
      let a = if impl_file == "src/a.rs" {
        format!("{factory}impl Factory for String {{\n    fn make() -> String {{ String::new() }}\n}}\n")
      } else {
        factory.to_string()
      };
      write(root, "src/a.rs", &a);
      write(root, "src/b.rs", user);
    };
    incremental_matches_cold(
      &setup,
      &[
        &|r| {
          write(r, "src/lib.rs", "pub mod a;\npub mod b;\npub mod c;\n");
          write(r, "src/c.rs", "pub type String = std::string::String;\n");
        },
        &|r| {
          remove(r, "src/c.rs");
          write(r, "src/lib.rs", "pub mod a;\npub mod b;\n");
        },
      ],
    );
  }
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
fn a_rust_workspace_dependency_below_the_root_that_arrives_and_leaves() {
  // `kernel::read()` in `app` starts in the project while the workspace
  // in `ws/`, below the root, makes `kernel` a path dependency, and
  // outside it before and after: an edit to that manifest alone has to
  // reach the cache.
  let workspace = |deps: &'static str| {
    move |r: &Path| {
      write(
        r,
        "ws/Cargo.toml",
        &format!("[workspace]\nmembers = [\"app\", \"core\"]\n{deps}"),
      )
    }
  };
  let setup = |root: &Path| {
    workspace("")(root);
    write(
      root,
      "ws/core/Cargo.toml",
      "[package]\nname = \"zreal\"\nversion = \"0.1.0\"\n",
    );
    write(root, "ws/core/src/lib.rs", "pub fn read() {}\n");
    write(
      root,
      "ws/app/Cargo.toml",
      "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nkernel.workspace = true\n",
    );
    write(
      root,
      "ws/app/src/lib.rs",
      "pub fn run() {\n    kernel::read();\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &workspace("\n[workspace.dependencies]\nkernel = { path = \"core\", package = \"zreal\" }\n"),
      &workspace(""),
    ],
  );
}

#[test]
fn a_rust_manifest_that_cannot_be_read_and_is_mended() {
  // While `app/Cargo.toml` cannot be read (it is not UTF-8), it names no
  // crate, as the other manifest readers do, so `kernel::read` is outside
  // the project as `std::fs::read` is; once it is mended, `kernel` names
  // a project crate again.
  let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n\
                  [dependencies]\nkernel = { path = \"../core\", package = \"zreal\" }\n";
  let setup = |root: &Path| {
    write(
      root,
      "core/Cargo.toml",
      "[package]\nname = \"zreal\"\nversion = \"0.1.0\"\n",
    );
    write(
      root,
      "core/src/lib.rs",
      "pub fn read(p: &str) -> usize { p.len() }\n",
    );
    write(root, "app/Cargo.toml", manifest);
    write(
      root,
      "app/src/lib.rs",
      "pub fn run() -> usize {\n    kernel::read(\"p\");\n    std::fs::read(\"p\").map(|b| b.len()).unwrap_or(0)\n}\n",
    );
  };
  let broken = |r: &Path| {
    let mut bytes = manifest.as_bytes().to_vec();
    bytes.extend_from_slice(b"# \xff\n");
    std::fs::write(r.join("app/Cargo.toml"), bytes).unwrap();
  };
  incremental_matches_cold(
    &setup,
    &[&broken, &|r| write(r, "app/Cargo.toml", manifest)],
  );
}

#[test]
fn a_rust_inline_dependencies_table_that_arrives_and_leaves() {
  // `kernel::read()` starts in the project while the manifest names the
  // path dependency `kernel`, in table form or as an inline table, and
  // outside it in between.
  let package = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n";
  let dep = "kernel = { path = \"../core\", package = \"zreal\" }";
  let setup = move |root: &Path| {
    write(
      root,
      "core/Cargo.toml",
      "[package]\nname = \"zreal\"\nversion = \"0.1.0\"\n",
    );
    write(
      root,
      "core/src/lib.rs",
      "pub fn read(p: &str) -> usize { p.len() }\n",
    );
    write(
      root,
      "app/Cargo.toml",
      &format!("{package}\n[dependencies]\n{dep}\n"),
    );
    write(
      root,
      "app/src/lib.rs",
      "pub fn run() -> usize {\n    kernel::read(\"p\")\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "app/Cargo.toml", package),
      &|r| {
        write(
          r,
          "app/Cargo.toml",
          &format!("dependencies = {{ {dep} }}\n\n{package}"),
        )
      },
      &|r| write(r, "app/Cargo.toml", package),
    ],
  );
}

#[test]
fn a_rust_tool_dependencies_table_that_arrives_and_leaves() {
  // `vendor::Config::new()` starts outside the project while `vendor` is
  // a registry dependency, also while a tool's table in
  // `[package.metadata]` gives it a `path`, and in the project once
  // `[dependencies]` does.
  let package = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n";
  let registry = format!("{package}\n[dependencies]\nvendor = \"1\"\n");
  let setup = {
    let registry = registry.clone();
    move |root: &Path| {
      write(root, "Cargo.toml", &registry);
      write(
        root,
        "src/lib.rs",
        "pub struct Config;\nimpl Config {\n    pub fn new() -> Self { Config }\n}\n\
         pub fn caller() {\n    let _ = vendor::Config::new();\n}\n",
      );
    }
  };
  let metadata = format!(
    "{registry}\n[package.metadata.example]\ndependencies = {{ vendor = {{ path = \"unused\" }} }}\n"
  );
  let tool =
    format!("{registry}\n[package.metadata.tool.dependencies]\nvendor = {{ path = \"unused\" }}\n");
  let path = format!("{package}\n[dependencies]\nvendor = {{ path = \"unused\" }}\n");
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "Cargo.toml", &metadata),
      &|r| write(r, "Cargo.toml", &tool),
      &|r| write(r, "Cargo.toml", &path),
      &|r| write(r, "Cargo.toml", &registry),
    ],
  );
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
fn a_rust_lib_name_in_an_ignored_manifest_that_changes() {
  // `.ast-bro-ignore` leaves `crates/core/Cargo.toml` out of the walk,
  // and the call graph still reads it, as the nearest manifest above
  // `crates/core/src/lib.rs`: an edit to its `[lib] name` has to reach
  // the cache too.
  let core = |name: &'static str| {
    move |r: &Path| {
      write(
        r,
        "crates/core/Cargo.toml",
        &format!(
          "[package]\nname = \"foo-core\"\nversion = \"0.1.0\"\n\n[lib]\nname = \"{name}\"\n"
        ),
      )
    }
  };
  let setup = move |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[workspace]\nmembers = [\"crates/app\", \"crates/core\"]\n",
    );
    write(root, ".ast-bro-ignore", "crates/core/Cargo.toml\n");
    core("kern")(root);
    write(root, "crates/core/src/lib.rs", "pub fn read() {}\n");
    write(
      root,
      "crates/app/Cargo.toml",
      "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    );
    write(
      root,
      "crates/app/src/main.rs",
      "fn main() {\n    newname::read();\n}\n",
    );
  };
  incremental_matches_cold(&setup, &[&core("newname"), &core("kern")]);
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
fn a_renamed_rust_trait_call_whose_impl_arrives_and_leaves() {
  // `D::default()` after `use std::default::Default as D;` and
  // `From::<u8>::from(1)` are decided as `Default::default()` and
  // `From::from(1u8)` are: possible calls to the project's impls while a
  // file has them, `External` without them.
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
      "use crate::a::Opts;\nuse std::default::Default as D;\n\
       pub fn make() -> u8 {\n    let o: Opts = D::default();\n    o.a\n}\n\
       pub fn conv() -> u8 {\n    let o: Opts = From::<u8>::from(1);\n    o.a\n}\n",
    );
  };
  let with_impls = |r: &Path| {
    write(
      r,
      "src/c.rs",
      "use crate::a::Opts;\n\
       impl Default for Opts {\n    fn default() -> Self {\n        Opts { a: 1 }\n    }\n}\n",
    );
    write(
      r,
      "src/d.rs",
      "use crate::a::Opts;\n\
       impl From<u8> for Opts {\n    fn from(a: u8) -> Self {\n        Opts { a }\n    }\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[&with_impls, &|r| {
      remove(r, "src/c.rs");
      remove(r, "src/d.rs");
    }],
  );
}

#[test]
fn two_rust_trait_impls_in_one_file_and_an_edit_elsewhere() {
  // `impl Default for Opts` and `impl From<u8> for Opts` in one file share
  // the synthetic `impl_Opts`. An update must read both bases, as the
  // cold build reads them: one that does not touch that file, and one that
  // reads it again.
  let setup = |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    );
    write(root, "src/lib.rs", "pub mod a;\npub mod b;\npub mod c;\n");
    write(root, "src/a.rs", "pub struct Opts {\n    pub a: u8,\n}\n");
    write(
      root,
      "src/b.rs",
      "use crate::a::Opts;\npub fn make() -> u8 {\n    let o: Opts = Default::default();\n    o.a\n}\n",
    );
    write(
      root,
      "src/c.rs",
      "use crate::a::Opts;\n\
       impl Default for Opts {\n    fn default() -> Self {\n        Opts { a: 1 }\n    }\n}\n\
       impl From<u8> for Opts {\n    fn from(a: u8) -> Self {\n        Opts { a }\n    }\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "src/a.rs",
          "pub struct Opts {\n    pub a: u8,\n}\n// edited\n",
        )
      },
      &|r| write(r, "src/d.rs", "pub fn other() {}\n"),
      &|r| {
        write(
          r,
          "src/c.rs",
          "use crate::a::Opts;\n\
           impl Default for Opts {\n    fn default() -> Self {\n        Opts { a: 1 }\n    }\n}\n\
           impl From<u8> for Opts {\n    fn from(a: u8) -> Self {\n        Opts { a }\n    }\n}\n// edited\n",
        )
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
fn a_rust_bare_path_whose_first_segment_the_file_declares_and_undeclares() {
  // `foo::x::helper()` beside `src/foo/x/mod.rs` names no module while no
  // `mod foo;` declares `foo` (it can be a dependency). The declaration
  // arrives, with `src/foo/mod.rs`, then leaves, then the module file
  // leaves and comes back while the declaration stays.
  let lib = |decl: &str| format!("{decl}mod zz;\npub fn go() {{\n    foo::x::helper();\n}}\n");
  let setup = move |root: &Path| {
    write(root, "Cargo.toml", CARGO_X);
    write(root, "src/lib.rs", &lib(""));
    write(root, "src/foo/x/mod.rs", "pub fn helper() {}\n");
    write(root, "src/zz.rs", "pub fn helper() {}\n");
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "src/foo/mod.rs", "pub mod x;\n"),
      &move |r| write(r, "src/lib.rs", &lib("mod foo;\n")),
      &move |r| write(r, "src/lib.rs", &lib("")),
      &move |r| write(r, "src/lib.rs", &lib("mod foo;\n")),
      &|r| remove(r, "src/foo/x/mod.rs"),
      &|r| write(r, "src/foo/x/mod.rs", "pub fn helper() {}\n"),
    ],
  );
}

#[test]
fn a_rust_name_that_two_uses_bind_to_different_modules_comes_and_goes() {
  // `#[cfg(unix)]` and `#[cfg(windows)]` bind `imp` to two modules, so
  // `imp::open()` names neither. The second `use` leaves, which makes the
  // call `src/sys/unix.rs::open`, then comes back.
  let one = |second: &str| {
    format!(
      "#[cfg(unix)]\nuse crate::sys::unix as imp;\n{second}pub fn go() {{\n    imp::open();\n}}\n"
    )
  };
  let setup = move |root: &Path| {
    write(root, "Cargo.toml", CARGO_X);
    write(root, "src/lib.rs", "pub mod sys;\npub mod one;\n");
    write(root, "src/sys.rs", "pub mod unix;\npub mod windows;\n");
    write(root, "src/sys/unix.rs", "pub fn open() {}\n");
    write(root, "src/sys/windows.rs", "pub fn open() {}\n");
    write(
      root,
      "src/one.rs",
      &one("#[cfg(windows)]\nuse crate::sys::windows as imp;\n"),
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &move |r| write(r, "src/one.rs", &one("")),
      &move |r| {
        write(
          r,
          "src/one.rs",
          &one("#[cfg(windows)]\nuse crate::sys::windows as imp;\n"),
        )
      },
      &|r| write(r, "src/sys/windows.rs", "pub fn close() {}\n"),
    ],
  );
}

#[test]
fn a_rust_nested_use_that_binds_a_head_to_another_module_comes_and_goes() {
  // `use crate::other::b;` in `f` binds `b` to another module than the
  // top-level `use crate::a::b;`, so `b::run()` names neither. The nested
  // `use` leaves, which makes the call `src/a/b.rs::run`, then comes back,
  // and the other module's function changes with no edit to the caller.
  let lib = |inner: &str| {
    format!(
      "pub mod a;\npub mod other;\nuse crate::a::b;\npub fn f() {{\n{inner}    b::run();\n}}\n"
    )
  };
  let setup = move |root: &Path| {
    write(root, "Cargo.toml", CARGO_X);
    write(root, "src/lib.rs", &lib("    use crate::other::b;\n"));
    write(root, "src/a/mod.rs", "pub mod b;\n");
    write(root, "src/a/b.rs", "pub fn run() {}\n");
    write(root, "src/other/mod.rs", "pub mod b;\n");
    write(root, "src/other/b.rs", "pub fn run() {}\n");
  };
  incremental_matches_cold(
    &setup,
    &[
      &move |r| write(r, "src/lib.rs", &lib("")),
      &move |r| write(r, "src/lib.rs", &lib("    use crate::other::b;\n")),
      &|r| write(r, "src/other/b.rs", "pub fn close() {}\n"),
      &|r| write(r, "src/other/b.rs", "pub fn run() {}\n"),
    ],
  );
}

#[test]
fn a_rust_super_into_an_inline_module_whose_function_comes_and_goes() {
  // `super::f()` in `src/a/child.rs` under `mod a { mod child; }` is
  // `a::f` in `src/lib.rs`, never the crate root's `f`. `a::f` leaves and
  // comes back, then the child file leaves.
  let lib = |a_f: &str| format!("mod a {{\n{a_f}    mod child;\n}}\npub fn f() {{}}\n");
  let setup = move |root: &Path| {
    write(root, "Cargo.toml", CARGO_X);
    write(root, "src/lib.rs", &lib("    pub fn f() {}\n"));
    write(
      root,
      "src/a/child.rs",
      "pub fn go() {\n    super::f();\n    crate::a::f();\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &move |r| write(r, "src/lib.rs", &lib("")),
      &move |r| write(r, "src/lib.rs", &lib("    pub fn f() {}\n")),
      &|r| remove(r, "src/a/child.rs"),
    ],
  );
}

#[test]
fn a_rust_use_of_super_under_an_inline_module_whose_function_comes_and_goes() {
  // `use super::f;` in `src/a/child.rs` under `mod a { mod child; }`
  // imports `a::f` in `src/lib.rs`, never the crate root's `f`. `a::f`
  // leaves and comes back, then the child file leaves.
  let lib = |a_f: &str| format!("mod a {{\n{a_f}    mod child;\n}}\npub fn f() {{}}\n");
  let setup = move |root: &Path| {
    write(root, "Cargo.toml", CARGO_X);
    write(root, "src/lib.rs", &lib("    pub fn f() {}\n"));
    write(
      root,
      "src/a/child.rs",
      "use super::f;\nuse super::f as imported_f;\npub fn go() {\n    f();\n    imported_f();\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &move |r| write(r, "src/lib.rs", &lib("")),
      &move |r| write(r, "src/lib.rs", &lib("    pub fn f() {}\n")),
      &|r| remove(r, "src/a/child.rs"),
    ],
  );
}

#[test]
fn a_rust_path_module_beside_an_inline_module_of_its_folder_s_name_comes_and_goes() {
  // `src/net/tcp.rs` is loaded by `#[path = "net/tcp.rs"] pub mod tcp;`
  // at the crate root, so its `use super::helper;` is the root's `helper`.
  // Then the inline `mod net` declares `mod tcp;` itself, and the import is
  // `net::helper`. Only `src/lib.rs` changes.
  let by_path = "#[path = \"net/tcp.rs\"]\npub mod tcp;\npub fn helper() {}\nmod net {\n    pub fn helper(_x: u8) {}\n}\n";
  let inline = "pub fn helper() {}\nmod net {\n    pub fn helper(_x: u8) {}\n    mod tcp;\n}\n";
  let setup = move |root: &Path| {
    write(root, "Cargo.toml", CARGO_X);
    write(root, "src/lib.rs", by_path);
    write(
      root,
      "src/net/tcp.rs",
      "use super::helper;\npub fn tcp_go() {\n    helper();\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[&move |r| write(r, "src/lib.rs", inline), &move |r| {
      write(r, "src/lib.rs", by_path)
    }],
  );
}

#[test]
fn a_rust_super_path_from_a_path_module_beside_an_inline_module_comes_and_goes() {
  // As above, with the path call `super::helper()` in `src/net/tcp.rs`:
  // the root's `#[path]` module names no declaration, and once the inline
  // `mod net` declares `mod tcp;` the call is `net::helper`. Only
  // `src/lib.rs` changes.
  let by_path = "#[path = \"net/tcp.rs\"]\npub mod tcp;\npub mod net {\n    pub fn helper() {}\n}\npub fn helper() {}\n";
  let inline = "pub mod net {\n    pub fn helper() {}\n    mod tcp;\n}\npub fn helper() {}\n";
  let setup = move |root: &Path| {
    write(root, "Cargo.toml", CARGO_X);
    write(root, "src/lib.rs", by_path);
    write(
      root,
      "src/net/tcp.rs",
      "pub fn caller() {\n    super::helper();\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[&move |r| write(r, "src/lib.rs", inline), &move |r| {
      write(r, "src/lib.rs", by_path)
    }],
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

#[test]
fn a_receiver_type_s_second_base_and_a_shared_base_name_that_arrive_and_leave() {
  // `c.run()` with `c: C` is `Exact` through a single chain of bases, and
  // not once `C` gains a second project base or another project type
  // takes its base's name (#277).
  let setup = |root: &Path| {
    write(
      root,
      "m.py",
      "class X:\n    def run(self): pass\nclass B:\n    def run(self): pass\n\
       class A(X):\n    pass\nclass C(A):\n    pass\n",
    );
    write(
      root,
      "use.py",
      "from m import C\n\n\ndef go(c: C):\n    return c.run()\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "m.py",
          "class X:\n    def run(self): pass\nclass B:\n    def run(self): pass\n\
           class A(X):\n    pass\nclass C(A, B):\n    pass\n",
        )
      },
      &|r| {
        write(
          r,
          "m.py",
          "class X:\n    def run(self): pass\nclass B:\n    def run(self): pass\n\
           class A(X):\n    pass\nclass C(A):\n    pass\n",
        )
      },
      &|r| write(r, "other.py", "class A:\n    def run(self): pass\n"),
      &|r| remove(r, "other.py"),
    ],
  );
}

#[test]
fn a_subtype_through_a_renamed_import_that_arrives_and_leaves() {
  // `x.m()` with `x: Base` is `Exact` while no subtype overrides `m`, and
  // not once `Child` extends `Base` under the name its import gives it, or
  // `Grand` below `Child` overrides `m` (#277).
  let setup = |root: &Path| {
    write(root, "base.py", "class Base:\n    def m(self): pass\n");
    write(
      root,
      "child.py",
      "from base import Base as Parent\nclass Child:\n    def m(self): pass\n",
    );
    write(
      root,
      "use.py",
      "from base import Base\n\n\ndef go(x: Base):\n    return x.m()\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "child.py",
          "from base import Base as Parent\nclass Child(Parent):\n    def m(self): pass\n",
        )
      },
      &|r| {
        write(
          r,
          "child.py",
          "from base import Base as Parent\nclass Child(Parent):\n    pass\n",
        )
      },
      &|r| {
        write(
          r,
          "grand.py",
          "from child import Child\nclass Grand(Child):\n    def m(self): pass\n",
        )
      },
      &|r| remove(r, "grand.py"),
      &|r| {
        write(
          r,
          "child.py",
          "from base import Base\nclass Child(Base):\n    def m(self): pass\n",
        )
      },
    ],
  );
}

#[test]
fn a_subtype_through_two_renamed_imports_that_arrives_and_leaves() {
  // `x.run()` with `x: Base` is not `Exact` while `Leaf(Q)`, below
  // `Mid(P)` through a second renamed import, overrides `run` (#277).
  let setup = |root: &Path| {
    write(root, "base.py", "class Base:\n    def run(self): pass\n");
    write(
      root,
      "mid.py",
      "from base import Base as P\nclass Mid(P):\n    pass\n",
    );
    write(
      root,
      "leaf.py",
      "from mid import Mid as Q\nclass Leaf(Q):\n    pass\n",
    );
    write(
      root,
      "use.py",
      "from base import Base\n\n\ndef go(x: Base):\n    return x.run()\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "leaf.py",
          "from mid import Mid as Q\nclass Leaf(Q):\n    def run(self): pass\n",
        )
      },
      &|r| {
        write(
          r,
          "mid.py",
          "from base import Base\nclass Mid(Base):\n    pass\n",
        )
      },
      &|r| {
        write(
          r,
          "mid.py",
          "from base import Base as P\nclass Mid(P):\n    pass\n",
        )
      },
      &|r| remove(r, "leaf.py"),
    ],
  );
}

#[test]
fn a_base_under_an_import_alias_that_arrives_and_leaves() {
  // `x.run()` with `x: Child` is not `Exact` to the project's `Parent`
  // while `Child(Parent)` names `Base` under that alias (#277).
  let setup = |root: &Path| {
    write(root, "base.py", "class Base:\n    def run(self): pass\n");
    write(
      root,
      "parent.py",
      "class Parent:\n    def run(self): pass\n",
    );
    write(
      root,
      "child.py",
      "from parent import Parent\nclass Child(Parent):\n    pass\n",
    );
    write(
      root,
      "use.py",
      "from child import Child\n\n\ndef go(x: Child):\n    return x.run()\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "child.py",
          "from base import Base as Parent\nclass Child(Parent):\n    pass\n",
        )
      },
      &|r| remove(r, "base.py"),
      &|r| write(r, "base.py", "class Base:\n    def run(self): pass\n"),
      &|r| {
        write(
          r,
          "child.py",
          "from parent import Parent\nclass Child(Parent):\n    pass\n",
        )
      },
    ],
  );
}

#[test]
fn a_receiver_bound_again_in_an_inner_scope_arrives_and_leaves() {
  // A block-local `const x` beside a module `x`, a subscript write on
  // `this`, and a Python class name bound again give no type, and the
  // type comes back when the second binding goes (#277).
  let ts = |inner: &str, reset: &str| {
    format!(
      "export class A {{ work(): void {{}} }}\nexport class B {{ work(): void {{}} }}\n\
       const x = new B();\nexport function go(flag: boolean) {{\n  if (flag) {{\n    {inner}\n  }}\n  x.work();\n}}\n\
       export class Host {{\n  f = new B();\n  reset(): void {{ {reset} }}\n  run(): void {{ this.f.work(); }}\n}}\n"
    )
  };
  let py = |rebind: &str| {
    format!(
      "class Make:\n    def work(self): pass\n\n\ndef go(factory):\n    {rebind}\n    x = Make()\n    x.work()\n"
    )
  };
  let setup = move |root: &Path| {
    write(
      root,
      "a.ts",
      &ts("const x = new A();", "this['f'] = new A();"),
    );
    write(root, "m.py", &py("Make = factory"));
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(r, "a.ts", &ts("const y = new A();", "this.f = new B();"));
        write(r, "m.py", &py("pass"));
      },
      &|r| {
        write(r, "a.ts", &ts("const x = new A();", "this[name] = 1;"));
        write(r, "m.py", &py("Make = factory"));
      },
    ],
  );
}

#[test]
fn a_receiver_s_self_or_field_owner_that_comes_and_goes() {
  // `self.field.work()` reads the field of the struct beside the `impl`
  // only, a `@staticmethod` has no `self` of the class, and a plain
  // function in a method has no `this` of the class (#277).
  let rs = |inner: &str| {
    format!(
      "pub struct Right;\nimpl Right {{ pub fn work(&self) {{}} }}\npub struct Wrong;\nimpl Wrong {{ pub fn work(&self) {{}} }}\n\
       {inner}\nimpl Holder {{\n    pub fn go(&self) {{\n        self.field.work();\n    }}\n}}\n"
    )
  };
  let py = |deco: &str| {
    format!(
      "class Wrong:\n    def work(self): pass\n\n\nclass Holder:\n    field: Wrong\n\n    {deco}\n    def go(self):\n        self.field.work()\n"
    )
  };
  let ts = |head: &str| {
    format!(
      "export class Foo {{ run(): void {{}} }}\nexport class Host {{\n  field = new Foo();\n  go(): void {{\n    [1].forEach({head} {{\n      this.field.run();\n    }});\n  }}\n}}\n"
    )
  };
  let setup = move |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    );
    write(
      root,
      "src/lib.rs",
      &rs("mod other {\n    pub struct Holder { pub field: super::Wrong }\n}\npub struct Holder;"),
    );
    write(root, "m.py", &py("@staticmethod"));
    write(root, "a.ts", &ts("function ()"));
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "src/lib.rs",
          &rs("pub struct Holder { pub field: Wrong }"),
        );
        write(r, "m.py", &py("@property"));
        write(r, "a.ts", &ts("() =>"));
      },
      &|r| {
        write(
          r,
          "src/lib.rs",
          &rs(
            "mod other {\n    pub struct Holder { pub field: super::Wrong }\n}\npub struct Holder;",
          ),
        );
        write(r, "m.py", &py("@staticmethod"));
        write(r, "a.ts", &ts("function ()"));
      },
    ],
  );
}

#[test]
fn a_receiver_type_s_interface_that_arrives_and_leaves() {
  // `a.run()` with `a: A` is `Exact` to `X::run` through `B`, and not once
  // `A` also implements an interface with a signature of `run` (#277).
  let setup = |root: &Path| {
    write(root, "x.ts", "export class X {\n  run(): void {}\n}\n");
    write(
      root,
      "b.ts",
      "import { X } from './x';\nexport class B extends X {}\n",
    );
    write(
      root,
      "i.ts",
      "export interface Runner {\n  run(): void;\n}\n",
    );
    write(
      root,
      "a.ts",
      "import { B } from './b';\nexport class A extends B {}\n\
       export function useA(a: A): void {\n  a.run();\n}\n",
    );
  };
  let implements = |r: &Path| {
    write(
      r,
      "a.ts",
      "import { B } from './b';\nimport { Runner } from './i';\n\
       export class A extends B implements Runner {}\n\
       export function useA(a: A): void {\n  a.run();\n}\n",
    )
  };
  incremental_matches_cold(
    &setup,
    &[
      &implements,
      &|r| remove(r, "i.ts"),
      &|r| write(r, "i.ts", "export interface Runner {\n  run(): void;\n}\n"),
      &|r| setup(r),
    ],
  );
}

#[test]
fn a_python_subtype_s_second_base_that_arrives_and_leaves() {
  // `x.run()` with `x: A` is `Exact` to `A::run`, and not once a subtype
  // of `A` in another file also extends `Mixin`, whose `run` its MRO may
  // reach first (#277).
  let setup = |root: &Path| {
    write(root, "a.py", "class A:\n    def run(self): pass\n");
    write(root, "mixin.py", "class Mixin:\n    def run(self): pass\n");
    write(
      root,
      "c.py",
      "from a import A\nfrom mixin import Mixin\nclass C(A):\n    pass\n",
    );
    write(
      root,
      "use.py",
      "from a import A\n\n\ndef go(x: A):\n    return x.run()\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "c.py",
          "from a import A\nfrom mixin import Mixin\nclass C(Mixin, A):\n    pass\n",
        )
      },
      &|r| remove(r, "mixin.py"),
      &|r| write(r, "mixin.py", "class Mixin:\n    def run(self): pass\n"),
      &|r| remove(r, "c.py"),
    ],
  );
}

#[test]
fn a_parameter_named_like_a_class_through_unrelated_edits() {
  // `Service.work()` in `go(Service: Other)` calls `Other.work`, not the
  // static `Service.work` of the same file, in a cold build and after an
  // edit to another file (#277).
  let setup = |root: &Path| {
    write(
      root,
      "a.ts",
      "export class Service { static work() {} }\nexport class Other { work() {} }\n\
       export function go(Service: Other) { Service.work(); }\n",
    );
    write(root, "b.ts", "export function other() {}\n");
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "b.ts",
          "export function other() {}\nexport function more() { return 1; }\n",
        )
      },
      &|r| write(r, "b.ts", "export class Other { work() {} }\n"),
      &|r| remove(r, "b.ts"),
    ],
  );
}

#[test]
fn a_block_local_named_like_a_class_through_edits() {
  // The `const Service` of the `if` block gives no type after the block,
  // where the class binds the name, in a cold build and after edits (#277).
  let setup = |root: &Path| {
    write(
      root,
      "a.ts",
      "export class Service { static work() {} }\nexport class Other { work() {} }\n\
       declare const c: boolean;\nexport function go() {\n\
       \x20 if (c) { const Service = new Other(); Service.work(); }\n  Service.work();\n}\n",
    );
    write(root, "b.ts", "export function other() {}\n");
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "b.ts", "export class Other { work() {} }\n"),
      &|r| {
        write(
          r,
          "a.ts",
          "export class Service { static work() {} }\nexport class Other { work() {} }\n\
           declare const c: boolean;\nexport function go() {\n  Service.work();\n}\n",
        )
      },
      &|r| remove(r, "b.ts"),
    ],
  );
}

#[test]
fn a_destructuring_or_logical_assignment_through_edits() {
  // `[x] = xs` and `x &&= y` bind `x` again, so `x.work()` has no type,
  // in a cold build and after edits (#277).
  let setup = |root: &Path| {
    write(
      root,
      "a.js",
      "export class A { work() {} }\n\
       export function d1(xs) { let x = new A(); [x] = xs; x.work(); }\n\
       export function d2(y) { let x = new A(); x &&= y; x.work(); }\n",
    );
    write(root, "b.js", "export function other() {}\n");
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "b.js", "export class B { work() {} }\n"),
      &|r| {
        write(
          r,
          "a.js",
          "export class A { work() {} }\n\
           export function d1(xs) { let x = new A(); x.work(); }\n\
           export function d2(y) { let x = new A(); x ??= y; x.work(); }\n",
        )
      },
      &|r| remove(r, "b.js"),
    ],
  );
}

#[test]
fn a_rust_receiver_type_through_a_chain_of_uses_that_arrives_and_leaves() {
  // `c.load()` with `c: Config` after `use crate::config as cfg; use
  // cfg::Config;` reaches `Config::load` while the project declares it
  // (#277).
  let setup = |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    );
    write(
      root,
      "src/lib.rs",
      "pub mod config;\npub mod app;\npub mod other;\n",
    );
    write(
      root,
      "src/other.rs",
      "pub struct Other;\nimpl Other { pub fn load(&self) {} }\n",
    );
    write(
      root,
      "src/app.rs",
      "use crate::config as cfg;\nuse cfg::Config;\npub fn go(c: Config) { c.load(); }\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "src/config.rs",
          "pub struct Config;\nimpl Config { pub fn load(&self) {} }\n",
        )
      },
      &|r| write(r, "src/config.rs", "pub struct Config;\n"),
      &|r| {
        write(
          r,
          "src/config.rs",
          "pub struct Config;\nimpl Config { pub fn load(&self) {} }\n",
        )
      },
      &|r| remove(r, "src/config.rs"),
    ],
  );
}

#[test]
fn an_outside_type_s_subtype_with_another_base_that_arrives_and_leaves() {
  // `x.foo()` with `x: External` from outside the project may run
  // `Mixin.foo` while a project `Child(Mixin, External)` exists (#277).
  let setup = |root: &Path| {
    write(root, "mixin.py", "class Mixin:\n    def foo(self): pass\n");
    write(
      root,
      "use.py",
      "from ext import External\n\n\ndef go(x: External):\n    return x.foo()\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "child.py",
          "from ext import External\nfrom mixin import Mixin\nclass Child(Mixin, External):\n    pass\n",
        )
      },
      &|r| remove(r, "mixin.py"),
      &|r| write(r, "mixin.py", "class Mixin:\n    def foo(self): pass\n"),
      &|r| remove(r, "child.py"),
    ],
  );
}

#[test]
fn a_rust_impl_for_an_outside_type_and_a_project_type_of_its_name_that_come_and_go() {
  // `p.ext()` on a `std::path::Path` keeps `PathExt::ext` while the
  // project has an `impl PathExt for Path` and a `struct Path` (#277).
  let setup = |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    );
    write(
      root,
      "src/lib.rs",
      "pub mod ext;\npub mod other;\npub mod user;\n",
    );
    write(
      root,
      "src/ext.rs",
      "use std::path::Path;\npub trait PathExt { fn ext(&self); }\nimpl PathExt for Path { fn ext(&self) {} }\n",
    );
    write(
      root,
      "src/user.rs",
      "use crate::ext::PathExt;\npub fn go(p: &std::path::Path) { p.ext(); }\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "src/other.rs",
          "pub struct Path;\nimpl Path { pub fn new() -> Path { Path } }\n",
        )
      },
      &|r| {
        write(
          r,
          "src/ext.rs",
          "pub trait PathExt { fn ext(&self); }\nimpl PathExt for std::path::Path { fn ext(&self) {} }\n",
        )
      },
      &|r| remove(r, "src/other.rs"),
      &|r| remove(r, "src/ext.rs"),
    ],
  );
}

#[test]
fn a_rust_type_renamed_from_outside_the_project_that_comes_and_goes() {
  // `x.work()` with `x: Shared<Thing>` after `use std::sync::Arc as
  // Shared;` has no receiver type, nor through a project module that
  // re-exports `Arc`, and the type of the project's own `Shared` once the
  // `use` names it (#277).
  let setup = |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    );
    write(root, "src/lib.rs", "pub mod t;\npub mod u;\n");
    write(
      root,
      "src/t.rs",
      "pub struct Thing;\nimpl Thing {\n    pub fn work(&self) {}\n}\n\
       pub struct Other;\nimpl Other {\n    pub fn work(&self) {}\n}\n",
    );
    write(
      root,
      "src/u.rs",
      "use std::sync::Arc as Shared;\nuse crate::t::Thing;\n\
       pub fn go(x: Shared<Thing>) {\n    x.work();\n}\n",
    );
  };
  let with_use = |u: &'static str| {
    move |r: &Path| {
      write(
        r,
        "src/u.rs",
        &format!("{u}\nuse crate::t::Thing;\npub fn go(x: Shared<Thing>) {{\n    x.work();\n}}\n"),
      )
    }
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(r, "src/lib.rs", "pub mod s;\npub mod t;\npub mod u;\n");
        write(r, "src/s.rs", "pub use std::sync::Arc;\n");
      },
      &with_use("use crate::s::Arc as Shared;"),
      &|r| {
        write(
          r,
          "src/s.rs",
          "pub struct Shared<T>(pub T);\nimpl<T> Shared<T> {\n    pub fn work(&self) {}\n}\n",
        )
      },
      &with_use("use crate::s::Shared;"),
      &with_use("use std::sync::Arc as Shared;"),
      &|r| remove(r, "src/t.rs"),
    ],
  );
}

#[test]
fn an_outside_type_s_subtype_through_an_import_alias_that_arrives_and_leaves() {
  // `x.work()` with `x: External` from outside the project may run
  // `Child.work` while `Child` extends `External` under an alias, and
  // after the alias is dropped (#277).
  let setup = |root: &Path| {
    write(
      root,
      "main.py",
      "from vendor import External\n\ndef go(x: External):\n    x.work()\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "kids.py",
          "from vendor import External as Parent\n\nclass Child(Parent):\n    def work(self):\n        pass\n",
        )
      },
      &|r| {
        write(
          r,
          "kids.py",
          "from vendor import Other as Parent\n\nclass Child(Parent):\n    def work(self):\n        pass\n",
        )
      },
      &|r| {
        write(
          r,
          "kids.py",
          "from vendor import External as Parent\n\nclass Child(Parent):\n    def work(self):\n        pass\n",
        )
      },
      &|r| remove(r, "kids.py"),
    ],
  );
}

#[test]
fn an_outside_type_s_subtype_below_the_walk_s_cap_that_arrives_and_leaves() {
  // `x.foo()` with `x: list` may run `C17.foo`, eighteen levels below
  // `list`, while the class tree reaches it (#277).
  let chain = |top: usize| {
    let mut src = String::from("class C0(list):\n    pass\n");
    for i in 1..top {
      src.push_str(&format!("class C{i}(C{}):\n    pass\n", i - 1));
    }
    src.push_str(&format!(
      "class C{top}(C{}):\n    def foo(self):\n        pass\n",
      top - 1
    ));
    src
  };
  let setup = |root: &Path| {
    write(root, "main.py", "def go(x: list):\n    x.foo()\n");
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "chain.py", &chain(17)),
      &|r| write(r, "chain.py", &chain(3)),
      &|r| write(r, "chain.py", &chain(17)),
      &|r| remove(r, "chain.py"),
    ],
  );
}

#[test]
fn a_typescript_base_under_an_import_alias_that_arrives_and_leaves() {
  // `Child extends Parent` after `import { Base as Parent } from './base'`
  // extends `Base`: `x.run()` with `x: Child` is no `Exact` call to the
  // project's own `Parent.run` (#277).
  let setup = |root: &Path| {
    write(root, "base.ts", "export class Base {\n  run() {}\n}\n");
    write(root, "parent.ts", "export class Parent {\n  run() {}\n}\n");
    write(
      root,
      "main.ts",
      "import { Child } from './child';\nexport function go(x: Child) {\n  x.run();\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "child.ts",
          "import { Base as Parent } from './base';\nexport class Child extends Parent {}\n",
        )
      },
      &|r| {
        write(
          r,
          "child.ts",
          "import { Parent } from './parent';\nexport class Child extends Parent {}\n",
        )
      },
      &|r| {
        write(
          r,
          "child.ts",
          "import Parent from './base';\nexport class Child extends Parent {}\n",
        )
      },
      &|r| {
        write(
          r,
          "child.ts",
          "import { Base as Parent } from './base';\nexport class Child extends Parent {}\n",
        )
      },
      &|r| remove(r, "child.ts"),
    ],
  );
}

#[test]
fn a_python_base_the_tables_cannot_follow_that_arrives_and_leaves() {
  // `C(Base)` overrides `run`, which a call on `Base` sees. Through a
  // module-qualified re-export, a star import, a value alias or a class
  // declared in a function the tables cannot follow the base, and the call
  // on `Base` is no `Exact` call (#277).
  let setup = |root: &Path| {
    write(root, "base.py", "class Base:\n    def run(self): pass\n");
    write(root, "reexp.py", "from base import Base as Parent\n");
    write(
      root,
      "main.py",
      "from base import Base\n\ndef go(x: Base):\n    x.run()\n",
    );
    write(
      root,
      "c.py",
      "from base import Base\n\nclass C(Base):\n    def run(self): pass\n",
    );
  };
  let plain = |r: &Path| {
    write(
      r,
      "c.py",
      "from base import Base\n\nclass C(Base):\n    def run(self): pass\n",
    )
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "c.py",
          "import reexp\n\nclass C(reexp.Parent):\n    def run(self): pass\n",
        )
      },
      &plain,
      &|r| {
        write(
          r,
          "c.py",
          "from reexp import *\n\nclass C(Parent):\n    def run(self): pass\n",
        )
      },
      &plain,
      &|r| {
        write(
          r,
          "c.py",
          "from base import Base\n\nAlias = Base\n\nclass C(Alias):\n    def run(self): pass\n",
        )
      },
      &plain,
      &|r| {
        write(
          r,
          "c.py",
          "from base import Base\n\ndef make():\n    class C(Base):\n        def run(self): pass\n    return C\n",
        )
      },
      &plain,
      // The star import's file leaves and comes back while `c.py` stays.
      &|r| {
        write(
          r,
          "c.py",
          "from reexp import *\n\nclass C(Parent):\n    def run(self): pass\n",
        )
      },
      &|r| std::fs::remove_file(r.join("reexp.py")).unwrap(),
      &|r| write(r, "reexp.py", "from base import Base as Parent\n"),
    ],
  );
}

#[test]
fn a_python_class_named_like_an_unfollowable_base_arrives_and_leaves() {
  // `C(Parent)` imports `Parent` from `reexp.py`, which binds it to
  // `Base`. A class `Parent` in `other.py`, which `c.py` does not import,
  // arrives and leaves; then `c.py` imports it and stops (#277).
  let setup = |root: &Path| {
    write(root, "base.py", "class Base:\n    def run(self): pass\n");
    write(root, "reexp.py", "from base import Base as Parent\n");
    write(
      root,
      "main.py",
      "from base import Base\n\ndef go(x: Base):\n    x.run()\n",
    );
    write(
      root,
      "c.py",
      "from reexp import Parent\n\nclass C(Parent):\n    def run(self): pass\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "other.py", "class Parent:\n    def run(self): pass\n"),
      &|r| {
        write(
          r,
          "c.py",
          "from other import Parent\n\nclass C(Parent):\n    def run(self): pass\n",
        )
      },
      &|r| {
        write(
          r,
          "c.py",
          "from reexp import *\n\nclass C(Parent):\n    def run(self): pass\n",
        )
      },
      &|r| std::fs::remove_file(r.join("other.py")).unwrap(),
    ],
  );
}

#[test]
fn a_python_local_class_base_a_function_star_import_binds_arrives_and_leaves() {
  // `C(P)` in `make` overrides `run` of `Base`: through `from base import
  // Base as P` the tables follow it, through `from reexp import *` they
  // cannot (#277).
  let plain = "def make():\n    from base import Base as P\n    class C(P):\n        def run(self): pass\n    return C\n";
  let setup = move |root: &Path| {
    write(root, "base.py", "class Base:\n    def run(self): pass\n");
    write(root, "reexp.py", "from base import Base as P\n");
    write(
      root,
      "main.py",
      "from base import Base\n\ndef go(x: Base):\n    x.run()\n",
    );
    write(root, "c.py", plain);
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "c.py",
          "def make():\n    from reexp import *\n    class C(P):\n        def run(self): pass\n    return C\n",
        )
      },
      &move |r| write(r, "c.py", plain),
    ],
  );
}

#[test]
fn a_rust_glob_from_outside_arrives_and_leaves() {
  // `p: &Path` with a project `mine::Path`: a glob from outside the
  // project (`use std::path::*;`) arrives in the caller's file and leaves,
  // turns into a project glob, and the caller's file declares a `Path`.
  let setup = |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    );
    write(root, "src/lib.rs", "pub mod mine;\npub mod user;\n");
    write(
      root,
      "src/mine.rs",
      "pub struct Path;\nimpl Path {\n    pub fn is_file(&self) -> bool {\n        true\n    }\n}\n",
    );
    write(
      root,
      "src/user.rs",
      "pub fn go(p: &Path) -> bool {\n    p.is_file()\n}\n",
    );
  };
  let body = "pub fn go(p: &Path) -> bool {\n    p.is_file()\n}\n";
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "src/user.rs", &format!("use std::path::*;\n{body}")),
      &|r| write(r, "src/user.rs", body),
      &|r| write(r, "src/user.rs", &format!("use crate::mine::*;\n{body}")),
      &|r| {
        write(
          r,
          "src/user.rs",
          &format!("use std::path::*;\npub struct Path;\nimpl Path {{\n    pub fn is_file(&self) -> bool {{\n        true\n    }}\n}}\n{body}"),
        )
      },
    ],
  );
}

#[test]
fn a_rust_receiver_type_follows_the_edits_of_the_module_that_re_exports_it() {
  // `x: &JoinSet` after `use crate::task::JoinSet;`, which `task/mod.rs`
  // re-exports (#281): the re-export turns to the other `JoinSet`, gains a
  // second binding in another `cfg`, turns into a glob from outside, into
  // a project glob, and goes.
  let setup = |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    );
    write(
      root,
      "src/lib.rs",
      "pub mod task;\npub mod other;\npub mod user;\n",
    );
    write(
      root,
      "src/task/mod.rs",
      "mod join_set;\npub use join_set::JoinSet;\n",
    );
    let ty = "pub struct JoinSet;\nimpl JoinSet {\n    pub fn work(&self) {}\n}\n";
    write(root, "src/task/join_set.rs", ty);
    write(root, "src/other.rs", ty);
    write(
      root,
      "src/user.rs",
      "use crate::task::JoinSet;\npub fn go(s: &JoinSet) {\n    s.work();\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "src/task/mod.rs",
          "mod join_set;\npub use crate::other::JoinSet;\n",
        )
      },
      &|r| {
        write(
          r,
          "src/task/mod.rs",
          "mod join_set;\n#[cfg(a)]\npub use join_set::JoinSet;\n#[cfg(not(a))]\npub use crate::other::JoinSet;\n",
        )
      },
      &|r| write(r, "src/task/mod.rs", "mod join_set;\npub use vendor::*;\n"),
      &|r| {
        write(
          r,
          "src/task/mod.rs",
          "mod join_set;\npub use self::join_set::*;\n",
        )
      },
      &|r| write(r, "src/task/mod.rs", "mod join_set;\n"),
      &|r| {
        write(
          r,
          "src/task/mod.rs",
          "mod join_set;\npub use join_set::JoinSet;\n",
        )
      },
    ],
  );
}

#[test]
fn a_rust_use_through_a_path_attribute_follows_the_attribute_s_edits() {
  // `use crate::general::g;` goes through `#[path = "…"] mod general;` in
  // the crate root (#281): the attribute names another file, leaves, and
  // comes back, and the module file it names moves.
  let setup = |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    );
    write(
      root,
      "src/lib.rs",
      "#[path = \"arch/general.rs\"]\npub mod general;\npub mod user;\n",
    );
    write(root, "src/arch/general.rs", "pub fn g() {}\n");
    write(root, "src/arch/other.rs", "pub fn g() {}\n");
    write(
      root,
      "src/user.rs",
      "use crate::general::g;\npub fn go() {\n    g();\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "src/lib.rs",
          "#[path = \"arch/other.rs\"]\npub mod general;\npub mod user;\n",
        )
      },
      &|r| write(r, "src/lib.rs", "pub mod general;\npub mod user;\n"),
      &|r| {
        write(
          r,
          "src/lib.rs",
          "#[path = \"arch/general.rs\"]\npub mod general;\npub mod user;\n",
        )
      },
      &|r| std::fs::remove_file(r.join("src/arch/general.rs")).unwrap(),
    ],
  );
}

#[test]
fn a_rust_call_by_the_package_s_name_follows_main_s_mod_line() {
  // Package `engine`: `engine::run()` in `src/main.rs` is the module after
  // `mod engine;` and the library without it (#282). The line arrives and
  // leaves, and the module file goes.
  let setup = |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"engine\"\nversion = \"0.1.0\"\n",
    );
    write(root, "src/lib.rs", "pub fn run() {}\n");
    write(root, "src/engine.rs", "pub fn run() {}\n");
    write(root, "src/main.rs", "fn main() {\n    engine::run();\n}\n");
  };
  let with_mod = |r: &Path| {
    write(
      r,
      "src/main.rs",
      "mod engine;\nfn main() {\n    engine::run();\n}\n",
    )
  };
  incremental_matches_cold(
    &setup,
    &[
      &with_mod,
      &|r| write(r, "src/main.rs", "fn main() {\n    engine::run();\n}\n"),
      &with_mod,
      &|r| std::fs::remove_file(r.join("src/engine.rs")).unwrap(),
    ],
  );
}

#[test]
fn a_typescript_receiver_type_through_a_barrel_follows_the_barrel_s_edits() {
  // `x: Svc` imported from the barrel `a/index.ts` reads the files the
  // barrel leads to (#277): the barrel turns from `export *` into a named
  // re-export, into one of `b/svc.ts`'s class, into nothing and back, gains
  // and loses a named line beside `export *`, and `b/svc.ts` leaves.
  let setup = |root: &Path| {
    write(root, "a/svc.ts", "export class Svc {\n  run() {}\n}\n");
    write(root, "b/svc.ts", "export class Svc {\n  run() {}\n}\n");
    write(root, "a/index.ts", "export * from './svc';\n");
    write(
      root,
      "main.ts",
      "import { Svc } from './a';\nexport function go(x: Svc) {\n  x.run();\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "a/index.ts", "export { Svc } from './svc';\n"),
      &|r| write(r, "a/index.ts", "export { Svc } from '../b/svc';\n"),
      &|r| write(r, "a/index.ts", "export const nothing = 1;\n"),
      &|r| write(r, "a/index.ts", "export * from './svc';\n"),
      &|r| {
        write(
          r,
          "a/index.ts",
          "import { Svc as S } from './svc';\nexport * from './svc';\nexport const s = S;\n",
        )
      },
      &|r| {
        write(
          r,
          "a/index.ts",
          "import * as other from '../b/svc';\nexport const o = other;\n",
        )
      },
      &|r| write(r, "a/index.ts", "export * as other from '../b/svc';\n"),
      &|r| write(r, "a/index.ts", "export * from './svc';\n"),
      &|r| {
        write(
          r,
          "a/index.ts",
          "export { Svc } from '../b/svc';\nexport * from './svc';\n",
        )
      },
      // An edit that leaves the barrel alone reads its lines from the cache.
      &|r| {
        write(
          r,
          "main.ts",
          "// c\nimport { Svc } from './a';\nexport function go(x: Svc) {\n  x.run();\n}\n",
        )
      },
      &|r| write(r, "a/index.ts", "export * from './svc';\n"),
      &|r| std::fs::remove_file(r.join("b/svc.ts")).unwrap(),
      &|r| write(r, "a/svc.ts", "export class Other {\n  run() {}\n}\n"),
    ],
  );
}

#[test]
fn a_typescript_base_a_re_export_renames_arrives_and_leaves() {
  // `C extends Parent` imports `Parent` from `reexp.ts`, which re-exports
  // `Base` under that name. `reexp.ts` alone turns into a file that
  // declares `Parent` and back, a class `Parent` in `other.ts` arrives and
  // leaves, the class moves into a function, and `c.ts` renames the
  // import (#277).
  let setup = |root: &Path| {
    write(root, "base.ts", "export class Base {\n  run() {}\n}\n");
    write(
      root,
      "reexp.ts",
      "export { Base as Parent } from './base';\n",
    );
    write(
      root,
      "main.ts",
      "import { Base } from './base';\nexport function go(x: Base) {\n  x.run();\n}\n",
    );
    write(
      root,
      "c.ts",
      "import { Parent } from './reexp';\nexport class C extends Parent {\n  run() {}\n}\n",
    );
  };
  let re_export = |r: &Path| write(r, "reexp.ts", "export { Base as Parent } from './base';\n");
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "reexp.ts", "export class Parent {\n  run() {}\n}\n"),
      &re_export,
      &|r| write(r, "other.ts", "export class Parent {\n  run() {}\n}\n"),
      &|r| {
        write(
          r,
          "c.ts",
          "import { Parent } from './reexp';\nexport function make() {\n  class C extends Parent {\n    run() {}\n  }\n  return C;\n}\n",
        )
      },
      &|r| {
        write(
          r,
          "c.ts",
          "import { Parent as P } from './reexp';\nexport class C extends P {\n  run() {}\n}\n",
        )
      },
      &|r| std::fs::remove_file(r.join("other.ts")).unwrap(),
      &|r| write(r, "reexp.ts", "export * from './base';\n"),
      &re_export,
    ],
  );
}

#[test]
fn a_python_base_an_import_renames_from_a_re_export_arrives_and_leaves() {
  // `C1(P)` after `from reexp import Parent3 as P`, where `reexp.py` binds
  // `Parent3` to `Base`, and `use.py` calls `r1` on a `Base`. A class
  // `Parent3` in `other.py` arrives and leaves, `reexp.py` turns into a
  // file that declares `Parent3` and back, and `c1.py` imports `other`'s
  // `Parent3` as `P` (#277).
  let setup = |root: &Path| {
    write(
      root,
      "base.py",
      "class Base:\n    def r1(self):\n        pass\n",
    );
    write(root, "reexp.py", "from base import Base as Parent3\n");
    write(
      root,
      "c1.py",
      "from reexp import Parent3 as P\n\nclass C1(P):\n    def r1(self):\n        pass\n",
    );
    write(
      root,
      "use.py",
      "from base import Base\n\ndef u1(b: Base):\n    b.r1()\n",
    );
  };
  let re_export = |r: &Path| write(r, "reexp.py", "from base import Base as Parent3\n");
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "other.py", "class Parent3:\n    pass\n"),
      &|r| {
        write(
          r,
          "reexp.py",
          "class Parent3:\n    def r1(self):\n        pass\n",
        )
      },
      &re_export,
      &|r| {
        write(
          r,
          "c1.py",
          "from other import Parent3 as P\n\nclass C1(P):\n    def r1(self):\n        pass\n",
        )
      },
      &|r| std::fs::remove_file(r.join("other.py")).unwrap(),
    ],
  );
}

#[test]
fn a_python_value_assignment_to_a_renamed_base_arrives_and_leaves() {
  // `Child(Parent)` after `from m import Other as Parent`, and `go` calls
  // `work` on a `Base`. `Parent = Base` arrives and leaves (#277).
  let plain = "from m import Base\nfrom m import Other as Parent\n\
               class Child(Parent):\n    def work(self): pass\n\n\
               def go(x: Base):\n    x.work()\n";
  let setup = move |root: &Path| {
    write(
      root,
      "m.py",
      "class Base:\n    def work(self): pass\nclass Other:\n    def work(self): pass\n",
    );
    write(root, "f.py", plain);
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "f.py",
          "from m import Base\nfrom m import Other as Parent\nParent = Base\n\
           class Child(Parent):\n    def work(self): pass\n\n\
           def go(x: Base):\n    x.work()\n",
        )
      },
      &|r| write(r, "f.py", plain),
    ],
  );
}

#[test]
fn a_python_class_chain_that_grows_past_the_walk_cap_and_back() {
  // `go` calls `foo` on an outside type whose subtype `Child(M0,
  // External)` reaches `Root.foo` through a chain of classes, and on a
  // project type `L0` below `Root`. Both chains grow from 3 to 20 levels
  // in their own files, past the ancestry walk's cap, and shrink back
  // (#277).
  let chain = |prefix: &str, n: usize| {
    let mut out = format!("from root import Root\n\nclass {prefix}{n}(Root): pass\n");
    for i in (0..n).rev() {
      out.push_str(&format!("class {prefix}{i}({prefix}{}): pass\n", i + 1));
    }
    out
  };
  let short = (chain("M", 3), chain("L", 3));
  let long = (chain("M", 20), chain("L", 20));
  let setup = {
    let short = short.clone();
    move |root: &Path| {
      write(root, "root.py", "class Root:\n    def foo(self): pass\n");
      write(root, "m.py", &short.0);
      write(root, "l.py", &short.1);
      write(
        root,
        "a.py",
        "from vendor import External\nfrom m import M0\nfrom l import L0\n\n\
         class Child(M0, External): pass\n\n\
         def go(x: External, y: L0):\n    x.foo()\n    y.foo()\n",
      );
    }
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "m.py", &long.0),
      &|r| write(r, "l.py", &long.1),
      &|r| write(r, "m.py", &short.0),
      &|r| write(r, "l.py", &short.1),
    ],
  );
}

#[test]
fn a_python_receiver_type_from_a_re_export_arrives_and_leaves() {
  // `x: Parent` after `from reexp import Parent`, and an unrelated
  // `other.py` declares `Parent`. `reexp.py` turns from a re-export of
  // `Base` under that name into a file that declares `Parent` and back,
  // and `other.py` leaves (#277).
  let re_export = |r: &Path| write(r, "reexp.py", "from base import Base as Parent\n");
  let setup = move |root: &Path| {
    write(root, "base.py", "class Base:\n    def run(self): pass\n");
    re_export(root);
    write(root, "other.py", "class Parent:\n    def run(self): pass\n");
    write(
      root,
      "use.py",
      "from reexp import Parent\n\ndef go(x: Parent):\n    x.run()\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "reexp.py", "class Parent:\n    def run(self): pass\n"),
      &re_export,
      &|r| std::fs::remove_file(r.join("other.py")).unwrap(),
    ],
  );
}

#[test]
fn a_namesake_above_a_base_the_tables_cannot_follow_arrives_and_leaves() {
  // `C1 extends Parent3` imports `Parent3` from `reexp.ts`, which
  // re-exports `Base` under that name, and `v.ts` calls `r0` on a `C1`. A
  // class `Parent3` with an `r0` in `other.ts` arrives and leaves, and
  // `reexp.ts` turns into a file that declares `Parent3` and back (#277).
  let setup = |root: &Path| {
    write(root, "base.ts", "export class Base {\n  r0() {}\n}\n");
    write(
      root,
      "reexp.ts",
      "export { Base as Parent3 } from './base';\n",
    );
    write(
      root,
      "c1.ts",
      "import { Parent3 } from './reexp';\nexport class C1 extends Parent3 {\n  r1() {}\n}\n",
    );
    write(
      root,
      "v.ts",
      "import { C1 } from './c1';\nexport function v0(c: C1) {\n  c.r0();\n}\n",
    );
  };
  let re_export = |r: &Path| write(r, "reexp.ts", "export { Base as Parent3 } from './base';\n");
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "other.ts", "export class Parent3 {\n  r0() {}\n}\n"),
      &|r| write(r, "reexp.ts", "export class Parent3 {\n  r0() {}\n}\n"),
      &re_export,
      &|r| std::fs::remove_file(r.join("other.ts")).unwrap(),
    ],
  );
}

#[test]
fn a_typescript_base_the_tables_cannot_follow_that_arrives_and_leaves() {
  let setup = |root: &Path| {
    write(root, "base.ts", "export class Base {\n  run() {}\n}\n");
    write(
      root,
      "main.ts",
      "import { Base } from './base';\nexport function go(x: Base) {\n  x.run();\n}\n",
    );
    write(
      root,
      "c.ts",
      "import { Base } from './base';\nexport class C extends Base {\n  run() {}\n}\n",
    );
  };
  let plain = |r: &Path| {
    write(
      r,
      "c.ts",
      "import { Base } from './base';\nexport class C extends Base {\n  run() {}\n}\n",
    )
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "c.ts",
          "import { Base } from './base';\nconst Parent = Base;\nexport class C extends Parent {\n  run() {}\n}\n",
        )
      },
      &plain,
      &|r| {
        write(
          r,
          "c.ts",
          "import { Base } from './base';\nexport function make() {\n  class C extends Base {\n    run() {}\n  }\n  return C;\n}\n",
        )
      },
      &plain,
    ],
  );
}

#[test]
fn a_rust_receiver_type_in_an_inline_module_follows_the_module_s_edits() {
  // `go` moves into `mod tests`, where the file's `use` is not its scope,
  // and back; an `impl` of the name for a namesake comes and goes (#281).
  let setup = |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    );
    write(
      root,
      "src/lib.rs",
      "pub mod a;\npub mod c;\npub mod user;\n",
    );
    let ty = "pub struct T;\nimpl T {\n    pub fn work(&self) {}\n}\n";
    write(root, "src/a.rs", ty);
    write(root, "src/c.rs", "pub struct T;\n");
    write(
      root,
      "src/user.rs",
      "use crate::a::T;\npub fn go(x: T) {\n    x.work();\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "src/user.rs",
          "use crate::a::T;\nmod tests {\n    pub fn go(x: super::T) {\n        x.work();\n    }\n}\n",
        )
      },
      &|r| {
        write(
          r,
          "src/user.rs",
          "use crate::a::T;\npub fn go(x: T) {\n    x.work();\n}\n",
        )
      },
      &|r| {
        write(
          r,
          "src/c.rs",
          "pub struct T;\nimpl T {\n    pub fn work(&self) {}\n}\n",
        )
      },
      &|r| write(r, "src/c.rs", "pub struct T;\n"),
    ],
  );
}

#[test]
fn a_rust_extern_crate_self_alias_outside_the_root_that_arrives_and_leaves() {
  // `facade::cfg::Config::new()` in `src/other/mod.rs` while that file
  // gains and loses `extern crate self as facade;`, beside a child
  // `src/other/cfg.rs` of the same name as the crate's `src/cfg.rs`.
  let config = "pub struct Config;\nimpl Config {\n    pub fn new() -> Config { Config }\n}\n";
  let other = "pub mod cfg;\npub fn go() {\n    facade::cfg::Config::new();\n}\n";
  let setup = move |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    );
    write(root, "src/lib.rs", "pub mod cfg;\npub mod other;\n");
    write(root, "src/cfg.rs", config);
    write(root, "src/other/cfg.rs", config);
    write(root, "src/other/mod.rs", other);
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "src/other/mod.rs",
          &format!("extern crate self as facade;\n{other}"),
        )
      },
      &|r| write(r, "src/other/mod.rs", other),
    ],
  );
}

#[test]
fn a_rust_use_in_an_inline_module_that_arrives_and_leaves() {
  // `b::run()` in `mod tests` while a `use crate::a::b;` arrives in that
  // module and leaves it, beside the file's own `use crate::a::b;`.
  let bare = "use crate::a::b;\nmod tests {\n    pub fn t() { b::run(); }\n}\n";
  let with_use =
    "use crate::a::b;\nmod tests {\n    use crate::a::b;\n    pub fn t() { b::run(); }\n}\n";
  let setup = move |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    );
    write(
      root,
      "src/lib.rs",
      "pub mod a;\npub mod other;\npub mod same;\n",
    );
    write(root, "src/a/mod.rs", "pub mod b;\n");
    write(root, "src/a/b.rs", "pub fn run() {}\n");
    write(root, "src/other/mod.rs", "pub mod b;\n");
    write(root, "src/other/b.rs", "pub fn run() {}\n");
    write(root, "src/same.rs", bare);
  };
  incremental_matches_cold(
    &setup,
    &[&|r| write(r, "src/same.rs", with_use), &|r| {
      write(r, "src/same.rs", bare)
    }],
  );
}

#[test]
fn a_typescript_base_no_import_binds_through_edits() {
  // `class Child extends Error` with no import: a project `class Error` in
  // another file arrives and leaves, the file declares its own `Error`,
  // and an import of `Error` arrives.
  let setup = |root: &Path| {
    write(
      root,
      "child.ts",
      "class Child extends Error {}\nexport function go(x: Child) {\n  return x.toString();\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "other.ts",
          "export class Error {\n  toString() {\n    return '';\n  }\n}\n",
        )
      },
      &|r| {
        write(
          r,
          "child.ts",
          "class Error {\n  toString() {\n    return '';\n  }\n}\nclass Child extends Error {}\nexport function go(x: Child) {\n  return x.toString();\n}\n",
        )
      },
      &|r| {
        write(
          r,
          "child.ts",
          "import { Error } from './other';\nclass Child extends Error {}\nexport function go(x: Child) {\n  return x.toString();\n}\n",
        )
      },
      &|r| std::fs::remove_file(r.join("other.ts")).unwrap(),
    ],
  );
}

#[test]
fn a_rust_receiver_type_through_a_path_module_follows_the_attribute_s_edits() {
  // `use crate::general::T` where `#[path]` places `general` at
  // `src/arch/general.rs` and `other` at `src/general.rs`: the attribute
  // swaps its file and back, a plain `mod general;` arm arrives beside it
  // and leaves, and the placed file loses `T`.
  let t = "pub struct T;\nimpl T {\n    pub fn work(&self) {}\n}\n";
  let lib = "#[path = \"arch/general.rs\"]\npub mod general;\n#[path = \"general.rs\"]\npub mod other;\npub mod user;\n";
  let setup = move |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    );
    write(root, "src/lib.rs", lib);
    write(root, "src/arch/general.rs", t);
    write(root, "src/general.rs", t);
    write(
      root,
      "src/user.rs",
      "use crate::general::T;\npub fn go(x: T) {\n    x.work();\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "src/lib.rs",
          "#[path = \"general.rs\"]\npub mod general;\n#[path = \"arch/general.rs\"]\npub mod other;\npub mod user;\n",
        )
      },
      &move |r| write(r, "src/lib.rs", lib),
      &|r| {
        write(
          r,
          "src/lib.rs",
          "#[cfg(unix)]\n#[path = \"arch/general.rs\"]\npub mod general;\n#[cfg(windows)]\npub mod general;\npub mod user;\n",
        )
      },
      &move |r| write(r, "src/lib.rs", lib),
      &|r| write(r, "src/arch/general.rs", "pub struct U;\n"),
    ],
  );
}

/// A class built by a plain call (#324), in files nobody edits, while the way
/// to it changes: a re-export drops and regains it, a second module overrides
/// it, the class leaves, and it turns into a function and back.
#[test]
fn a_python_class_call_whose_re_exports_change() {
  let class = "class Tax:\n    pass\n\n\nclass Low:\n    pass\n";
  let setup = |root: &Path| {
    write(
      root,
      "pkg/__init__.py",
      "from .api import *\nfrom .impl import Low as High\n",
    );
    write(root, "pkg/api.py", "from .impl import Tax\n");
    write(root, "pkg/impl.py", class);
    write(
      root,
      "named.py",
      "from pkg import Tax, High\nimport pkg\n\n\ndef named():\n    Tax()\n    High()\n    pkg.Tax()\n    pkg.High()\n",
    );
    write(
      root,
      "star.py",
      "from pkg import *\n\n\ndef star():\n    return Tax()\n\n\ndef given(Tax):\n    return Tax()\n",
    );
    write(
      root,
      "member.py",
      "from pkg import Tax\n\n\nclass Shop:\n    def go(self):\n        return self.Tax()\n\n\ndef held():\n    Tax = object\n    return Tax()\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "other.py", "x = 1\n"),
      &|r| write(r, "pkg/api.py", "x = 1\n"),
      &|r| write(r, "pkg/api.py", "from .impl import Tax\n"),
      &|r| {
        write(r, "pkg/two.py", "class Tax:\n    pass\n");
        write(
          r,
          "pkg/api.py",
          "from .impl import Tax\nfrom .two import Tax\n",
        );
      },
      &|r| remove(r, "pkg/two.py"),
      &|r| write(r, "pkg/impl.py", "def Tax():\n    return 1\n"),
      &|r| write(r, "pkg/impl.py", class),
      &|r| remove(r, "pkg/impl.py"),
      &|r| write(r, "pkg/impl.py", class),
    ],
  );
}

/// `cls()` builds the class around it, also in a file whose star import is
/// looked at again.
#[test]
fn a_python_cls_call_below_a_star_import() {
  let setup = |root: &Path| {
    write(root, "util.py", "def helper():\n    return 1\n");
    write(
      root,
      "m.py",
      "from util import *\n\n\nclass Host:\n    class Inner:\n        @classmethod\n        def make(cls):\n            return cls()\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "util.py", "def helper():\n    return 2\n"),
      &|r| write(r, "util.py", "class Inner:\n    pass\n"),
    ],
  );
}

#[test]
fn a_rust_struct_call_whose_re_exports_change() {
  let lib = "pub mod a;\npub mod b;\npub mod c;\npub use a::Tax;\n";
  let setup = |root: &Path| {
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\nversion = \"0.0.0\"\nedition = \"2021\"\n",
    );
    write(root, "src/lib.rs", lib);
    write(root, "src/a.rs", "pub struct Tax(pub i32);\n");
    write(
      root,
      "src/b.rs",
      "use crate::Tax;\npub fn named() { Tax(1); crate::Tax(2); self::Tax(3); }\nimpl Tax { pub fn two() -> Self { Self(2) } }\n",
    );
    write(
      root,
      "src/c.rs",
      "use crate::a::*;\npub fn globbed() { Tax(1); }\npub struct Own(u8);\npub fn own() -> Own { Own(1) }\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "src/lib.rs", "pub mod a;\npub mod b;\npub mod c;\n"),
      &|r| write(r, "src/lib.rs", lib),
      &|r| write(r, "src/a.rs", "pub fn Tax(x: i32) -> i32 { x }\n"),
      &|r| write(r, "src/a.rs", "pub struct Tax { pub x: i32 }\n"),
      &|r| write(r, "src/a.rs", "pub struct Tax(pub i32);\n"),
      &|r| remove(r, "src/a.rs"),
      &|r| write(r, "src/a.rs", "pub struct Tax(pub i32);\n"),
    ],
  );
}

/// The Kotlin and Scala lookup reads the types and functions of every file, so
/// each of these moves a call in a file that stays as it is.
#[test]
fn a_kotlin_class_call_whose_scopes_change() {
  let tax = "package p\n\nclass Tax(val rate: Int)\n\nfun beside() = Tax(1)\n";
  let setup = |root: &Path| {
    write(root, "p/Tax.kt", tax);
    write(
      root,
      "p/Near.kt",
      "package p\n\nclass Box {\n  class Deep\n  fun go() {\n    Tax(1)\n    Deep()\n  }\n}\n",
    );
    write(
      root,
      "q/Star.kt",
      "package q\n\nimport p.*\n\nfun star() = Tax(1)\n\nfun own() {\n  class Tax\n  Tax()\n}\n",
    );
    write(
      root,
      "r/Named.kt",
      "package r\n\nimport p.Tax\n\nfun named() = Tax(1)\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      // A function of its qualified name takes the calls, and gives them back.
      &|r| {
        write(
          r,
          "p/Fun.kt",
          "package p\n\nfun Tax(s: String) = s.length\n",
        )
      },
      &|r| remove(r, "p/Fun.kt"),
      // So does one of a nested class's.
      &|r| write(r, "p/Fun.kt", "package p\n\nfun Deep() = 1\n"),
      &|r| remove(r, "p/Fun.kt"),
      // A second class of the name, in the package and then in a nearer one.
      &|r| write(r, "p/Two.kt", tax),
      &|r| remove(r, "p/Two.kt"),
      &|r| write(r, "q/Own.kt", "package q\n\nclass Tax\n"),
      &|r| remove(r, "q/Own.kt"),
      // It stops being one that can be built, leaves, and returns.
      &|r| write(r, "p/Tax.kt", "package p\n\nobject Tax\n"),
      &|r| remove(r, "p/Tax.kt"),
      &|r| write(r, "p/Tax.kt", tax),
    ],
  );
}

#[test]
fn a_scala_class_call_whose_scopes_change() {
  let shop =
    "package shop\n\ncase class Tax(rate: Int)\nobject Store { case class Item(n: Int) }\n";
  let setup = |root: &Path| {
    write(root, "Shop.scala", shop);
    write(
      root,
      "Use.scala",
      "package shop\npackage inner\n\nimport Store.Item\n\nobject Use { def use() = { Item(2); Tax(3) } }\n",
    );
    write(
      root,
      "Far.scala",
      "package far\n\nimport shop.Store._\n\nobject Far { def far() = Item(2) }\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "Inner.scala",
          "package shop.inner\n\ncase class Tax(x: Int)\n",
        )
      },
      &|r| remove(r, "Inner.scala"),
      &|r| {
        write(
          r,
          "Shop.scala",
          "package shop\n\nobject Store { def Item(n: Int) = n }\n",
        )
      },
      &|r| write(r, "Shop.scala", shop),
    ],
  );
}

/// What a base passes on, what is private and what is test code decide which
/// class a name means, all of it in files the call is not in.
#[test]
fn a_kotlin_or_scala_class_call_whose_base_and_neighbours_change() {
  let setup = |root: &Path| {
    write(root, "Base.kt", "package p\n\nopen class Base\n");
    write(root, "Item.kt", "package p\n\nclass Item\n");
    write(
      root,
      "Child.kt",
      "package p\n\nclass Child : Base() {\n  fun below() = Item()\n}\n",
    );
    write(root, "q/Tax.kt", "package q\n\nclass Tax\n");
    write(
      root,
      "s/Star.kt",
      "package s\n\nimport q.*\n\nfun star() = Tax()\n",
    );
    write(root, "Proto.scala", "package a\n\ntrait Proto\n");
    write(root, "Req.scala", "package a\n\ncase class Req(x: Int)\n");
    write(
      root,
      "Server.scala",
      "package a\n\nobject Server extends Proto { def go = Req(1) }\n",
    );
  };
  let base = |body: &'static str| move |r: &Path| write(r, "Base.kt", body);
  let proto = |body: &'static str| move |r: &Path| write(r, "Proto.scala", body);
  incremental_matches_cold(
    &setup,
    &[
      &base("package p\n\nopen class Base {\n  class Item\n}\n"),
      &base("package p\n\nopen class Base {\n  private class Item\n}\n"),
      &base("package p\n\ninterface Base {\n  class Item\n}\n"),
      &base("package p\n\nopen class Base {\n  fun Item() = 1\n}\n"),
      &base("package p\n\nopen class Base\n"),
      &|r| write(r, "s/Tax.kt", "package s\n\nprivate class Tax\n"),
      &|r| write(r, "s/Tax.kt", "package s\n\nclass Tax\n"),
      &|r| {
        remove(r, "s/Tax.kt");
        write(r, "src/test/s/Tax.kt", "package s\n\nclass Tax\n");
      },
      &|r| write(r, "s/Tax.java", "package s;\n\npublic class Tax {}\n"),
      &|r| {
        write(
          r,
          "s/Tax.java",
          "package s;\n\npublic class Tax { public Tax() {} }\n",
        )
      },
      &|r| remove(r, "s/Tax.java"),
      &proto("package a\n\ntrait Proto { case class Req(x: Int) }\n"),
      &proto("package a\n\ntrait Proto { private case class Req(x: Int) }\n"),
      &proto("package a\n\ntrait Proto\n"),
    ],
  );
}

/// What a module passes on to a star import of it changes, in a file between
/// the class and its call.
#[test]
fn a_class_call_whose_star_import_passes_on_other_names() {
  let low = "class Tax:\n    pass\n";
  let setup = |root: &Path| {
    write(root, "low.py", low);
    write(root, "high.py", "from low import *\n");
    write(
      root,
      "app.py",
      "from high import *\n\n\ndef run():\n    return Tax()\n",
    );
    write(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\nversion = \"0.0.0\"\nedition = \"2021\"\n",
    );
    write(root, "src/lib.rs", "pub mod o;\npub mod a;\npub mod b;\n");
    write(
      root,
      "src/o.rs",
      "pub struct Tax(pub i32);\npub struct Rate(pub i32);\n",
    );
    write(root, "src/a.rs", "pub use crate::o::Tax;\n");
    write(
      root,
      "src/b.rs",
      "use crate::a::*;\npub fn run() { Tax(1); }\n",
    );
  };
  let all = |list: &'static str| move |r: &Path| write(r, "low.py", &format!("{list}\n\n{low}"));
  let a = |body: &'static str| move |r: &Path| write(r, "src/a.rs", body);
  incremental_matches_cold(
    &setup,
    &[
      &all("__all__ = []"),
      &all("__all__ = [\"Tax\"]"),
      &all("__all__ = [\"Rate\"]"),
      &all("__all__ = [] + [\"Tax\"]"),
      &|r| write(r, "low.py", low),
      &a("use crate::o::Tax;\n"),
      &a("pub(crate) use crate::o::Tax;\n"),
      &a("pub use crate::o::Rate as Tax;\n"),
      &a("mod inner { pub use crate::o::Tax; }\n"),
      &a("struct Tax(i32);\n"),
      &a("pub struct Tax(pub i32);\n"),
      &a("pub struct Tax();\n"),
      &a("pub struct Tax;\n"),
      &a("pub use crate::o::Tax;\n"),
    ],
  );
}

/// The same turn, in the file that holds the call too: the update resolves that
/// file afresh, and must keep the answer.
#[test]
fn a_class_that_becomes_a_function_and_back_beside_its_call() {
  let (py, rs, kt) = (
    "class Tax:\n    pass\n\n\ndef make():\n    return Tax()\n",
    "pub struct Tax(i32);\npub fn make() -> Tax { Tax(1) }\n",
    "package p\n\nclass Tax\n\nfun make() = Tax()\n",
  );
  let setup = |root: &Path| {
    write(root, "m.py", py);
    write(root, "src/lib.rs", rs);
    write(root, "Tax.kt", kt);
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "m.py",
          "def Tax():\n    return 1\n\n\ndef make():\n    return Tax()\n",
        );
        write(
          r,
          "src/lib.rs",
          "pub fn Tax(x: i32) -> i32 { x }\npub fn make() -> i32 { Tax(1) }\n",
        );
        write(
          r,
          "Tax.kt",
          "package p\n\nfun Tax() = 1\n\nfun make() = Tax()\n",
        );
      },
      &|r| {
        write(r, "m.py", py);
        write(r, "src/lib.rs", rs);
        write(r, "Tax.kt", kt);
      },
    ],
  );
}

/// A call finds a function and a type by other rules, so one that becomes the
/// other under the same qualified name is decided again (#91).
#[test]
fn a_method_that_becomes_a_nested_class_and_back() {
  let method = "class App { static int helper() { return 1; } }\n";
  let setup = |root: &Path| {
    write(root, "App.java", method);
    write(
      root,
      "Use.java",
      "class Use { int go() { return helper(); } }\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| write(r, "App.java", "class App { static class helper {} }\n"),
      &|r| write(r, "App.java", method),
    ],
  );
}

#[test]
fn ts_workspace_and_nested_tsconfig_edits_keep_call_graph_in_parity() {
  let setup = |root: &Path| {
    write(
      root,
      "package.json",
      r#"{ "workspaces": ["packages/*", "apps/*"] }"#,
    );
    write(
      root,
      "packages/shared/package.json",
      r#"{ "name": "shared", "main": "v1.ts" }"#,
    );
    write(
      root,
      "packages/shared/v1.ts",
      "export class Logger {\n  log() { return 1; }\n}\n",
    );
    write(
      root,
      "packages/shared/v2.ts",
      "export class Logger {\n  log() { return 2; }\n}\n",
    );
    write(
      root,
      "apps/web/tsconfig.json",
      r#"{ "compilerOptions": { "paths": { "@ui/*": ["ui_v1/*"] } } }"#,
    );
    write(
      root,
      "apps/web/ui_v1/btn.ts",
      "export function renderBtn() { return 1; }\n",
    );
    write(
      root,
      "apps/web/ui_v2/btn.ts",
      "export function renderBtn() { return 2; }\n",
    );
    write(
      root,
      "apps/web/src/page.ts",
      "import { Logger } from \"shared\";\nimport { renderBtn } from \"@ui/btn\";\nexport class Page {\n  constructor(private readonly logger: Logger) {}\n  show() {\n    this.logger.log();\n    return renderBtn();\n  }\n}\n",
    );
  };
  incremental_matches_cold(
    &setup,
    &[
      &|r| {
        write(
          r,
          "packages/shared/package.json",
          r#"{ "name": "shared", "main": "v2.ts" }"#,
        )
      },
      &|r| {
        write(
          r,
          "apps/web/tsconfig.json",
          r#"{ "compilerOptions": { "paths": { "@ui/*": ["ui_v2/*"] } } }"#,
        )
      },
      &|r| write(r, "package.json", r#"{ "workspaces": ["apps/*"] }"#),
      &|r| {
        write(
          r,
          "package.json",
          r#"{ "workspaces": ["packages/*", "apps/*"] }"#,
        )
      },
      &|r| remove(r, "apps/web/tsconfig.json"),
    ],
  );
}

/// Each class leaves its own method out of what `super().__init__()` can be, and no method
/// takes `self.sink.close()` for itself, but the edges hold one list each (#198).
#[test]
fn calls_that_leave_out_their_caller_share_their_candidates() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  for i in 0..20 {
    let text = format!(
      "import nn\n\n\nclass Net{i}(nn.Module):\n    def __init__(self): super().__init__()\n\n    \
       def settle(self): self.sink.settle()\n"
    );
    write(root, &format!("n{i}.py"), &text);
  }
  let graph = ensure_with_calls(root, true).unwrap();
  let calls = graph.calls.as_ref().unwrap();
  for name in ["__init__", "settle"] {
    let edges = calls.forward.values().flatten();
    let edges = edges.filter(|e| e.target.name_or_raw() == name);
    let lists: Vec<_> = edges.map(|e| e.candidates.as_ptr()).collect();
    assert_eq!(lists.len(), 20, "{name}");
    assert!(lists.iter().all(|list| *list == lists[0]), "{name}");
  }
}
