//! End-to-end coverage for the C++ adapter. Each test asserts a distinct
//! shape the adapter must produce against
//! `tests/fixtures/cpp_adapter/sample.cpp`:
//!   1. `class_specifier` / `struct_specifier` / `enum_specifier` are the
//!      right tree-sitter-cpp kinds (the adapter previously used
//!      `class_definition` and emitted nothing).
//!   2. Constructor and destructor declarations (`declaration` with
//!      `function_declarator`, no return type) are surfaced as methods.
//!   3. Free functions and namespaces still parse alongside class bodies.

use std::path::PathBuf;
use std::process::Command;

fn bin() -> PathBuf {
  PathBuf::from(env!("CARGO_BIN_EXE_ast-bro"))
}

const FIXTURE: &str = "tests/fixtures/cpp_adapter/sample.cpp";

fn run(args: &[&str]) -> String {
  let out = Command::new(bin())
    .args(args)
    .env("NO_COLOR", "1")
    .output()
    .expect("run");
  assert!(out.status.success(), "exit non-zero: {:?}", out);
  String::from_utf8(out.stdout).expect("utf8")
}

#[test]
fn class_struct_enum_namespace_all_render() {
  let s = run(&["map", FIXTURE]);
  assert!(s.contains("namespace geom"), "namespace missing:\n{s}");
  assert!(s.contains("struct Point"), "struct missing:\n{s}");
  assert!(s.contains("enum Color"), "enum missing:\n{s}");
  assert!(s.contains("class Shape"), "class missing:\n{s}");
}

#[test]
fn ctor_and_dtor_appear_under_class() {
  // Constructor and destructor are the headline regression case for the
  // C++ adapter: tree-sitter-cpp emits them as `declaration` nodes (not
  // `function_definition`) so the adapter needs an explicit branch.
  let s = run(&["map", FIXTURE]);
  assert!(s.contains("Shape(int sides)"), "ctor missing:\n{s}");
  assert!(s.contains("~Shape()"), "dtor missing:\n{s}");
}

#[test]
fn struct_fields_and_class_field_surfaced() {
  let s = run(&["map", FIXTURE]);
  assert!(s.contains("int x"), "struct field x missing:\n{s}");
  assert!(s.contains("int y"), "struct field y missing:\n{s}");
  assert!(
    s.contains("int sides_"),
    "private class field missing:\n{s}"
  );
}

#[test]
fn top_level_free_function_surfaced() {
  let s = run(&["map", FIXTURE]);
  assert!(s.contains("free_function"), "free function missing:\n{s}");
}

#[test]
fn c_file_maps_structs_enums_static_and_c_identifiers() {
  let dir = tempfile::tempdir().expect("tempdir");
  let c_path = dir.path().join("sample.c");
  std::fs::write(
    &c_path,
    r#"#include <stdio.h>
#include "local.h"

struct Point {
  int x;
  int y;
};

enum Color {
  RED,
  BLUE
};

static int helper(int class) {
  return class + 1;
}

int compute(struct Point *new) {
  return helper(new->x + new->y);
}
"#,
  )
  .expect("write sample.c");

  let path_str = c_path.to_str().expect("utf8 path");
  let s = run(&["map", path_str]);
  assert!(s.contains("struct Point"), "struct missing:\n{s}");
  assert!(s.contains("enum Color"), "enum missing:\n{s}");
  assert!(s.contains("helper"), "static function missing:\n{s}");
  assert!(s.contains("compute"), "function missing:\n{s}");

  let json = run(&["map", "--json", path_str]);
  assert!(
    json.contains("\"language\": \"c\""),
    "expected language \"c\" in json:\n{json}"
  );
}

#[test]
fn cpp_header_dot_h_parses_with_cpp_grammar() {
  let dir = tempfile::tempdir().expect("tempdir");
  let h_path = dir.path().join("db.h");
  std::fs::write(
    &h_path,
    r#"#ifndef DB_H
#define DB_H

namespace leveldb {

class DB {
 public:
  DB() = default;
  virtual ~DB();
  virtual int Open(const char* name) = 0;
};

}  // namespace leveldb

#endif
"#,
  )
  .expect("write db.h");

  let path_str = h_path.to_str().expect("utf8 path");
  let s = run(&["map", path_str]);
  assert!(s.contains("namespace leveldb"), "namespace missing:\n{s}");
  assert!(s.contains("class DB"), "class DB missing:\n{s}");
  assert!(s.contains("~DB()"), "dtor missing:\n{s}");

  let json = run(&["map", "--json", path_str]);
  assert!(
    json.contains("\"language\": \"cpp\""),
    "expected language \"cpp\" for .h in json:\n{json}"
  );
  assert!(
    json.contains("\"error_count\": 0"),
    "expected zero parse errors for C++ .h header:\n{json}"
  );
}

#[test]
fn c_to_h_deps_and_call_graph_resolve() {
  let dir = tempfile::tempdir().expect("tempdir");
  let root = dir.path();
  std::fs::write(
    root.join("util.h"),
    r#"#ifndef UTIL_H
#define UTIL_H

static inline int clamp(int x) {
  return x < 0 ? 0 : x;
}

#endif
"#,
  )
  .expect("write util.h");
  std::fs::write(
    root.join("main.c"),
    r#"#include <stdio.h>
#include "util.h"

int run_clamp(int v) {
  return clamp(v);
}
"#,
  )
  .expect("write main.c");

  let root_str = root.to_str().expect("utf8 root");
  let main_str = root.join("main.c").to_str().expect("utf8 main").to_string();

  let deps = run(&["deps", &main_str]);
  assert!(
    deps.contains("util.h"),
    "main.c should depend on util.h:\n{deps}"
  );

  let callers = run(&["callers", "clamp", root_str]);
  assert!(
    callers.contains("run_clamp"),
    "run_clamp in main.c should resolve as caller of clamp in util.h:\n{callers}"
  );

  let callees = run(&["callees", "run_clamp", root_str]);
  assert!(
    callees.contains("clamp") && !callees.contains("[unresolved]"),
    "clamp should resolve from main.c without [unresolved]:\n{callees}"
  );
}

#[test]
fn c_static_function_is_file_local_in_call_graph() {
  let dir = tempfile::tempdir().expect("tempdir");
  let root = dir.path();
  std::fs::write(
    root.join("a.c"),
    r#"static int secret(int x) {
  return x + 1;
}

int caller_in_a(int x) {
  return secret(x);
}
"#,
  )
  .expect("write a.c");
  std::fs::write(
    root.join("b.c"),
    r#"int secret(int x);

int caller_in_b(int x) {
  return secret(x);
}
"#,
  )
  .expect("write b.c");

  let root_str = root.to_str().expect("utf8 root");
  let callers = run(&["callers", "secret", root_str]);
  assert!(
    callers.contains("caller_in_a"),
    "same-file caller should reach static secret:\n{callers}"
  );
  assert!(
    !callers.contains("caller_in_b"),
    "other-file caller must not reach file-local static secret:\n{callers}"
  );
}

#[test]
fn go_import_prefers_go_file_over_cgo_c_file_in_same_dir() {
  let dir = tempfile::tempdir().expect("tempdir");
  let root = dir.path();
  std::fs::write(
    root.join("go.mod"),
    "module example.com/cgoapp\n\ngo 1.22\n",
  )
  .expect("write go.mod");
  std::fs::create_dir_all(root.join("pkg")).expect("mkdir pkg");
  std::fs::write(
    root.join("pkg").join("a.c"),
    "int c_helper(void) { return 42; }\n",
  )
  .expect("write a.c");
  std::fs::write(
    root.join("pkg").join("pkg.go"),
    "package pkg\n\nfunc Hello() int { return 1 }\n",
  )
  .expect("write pkg.go");
  std::fs::write(
    root.join("main.go"),
    "package main\n\nimport \"example.com/cgoapp/pkg\"\n\nfunc main() { _ = pkg.Hello() }\n",
  )
  .expect("write main.go");

  let main_go = root.join("main.go").to_str().expect("utf8").to_string();
  let deps = run(&["deps", &main_go]);
  assert!(
    deps.contains("pkg/pkg.go") || deps.contains("pkg\\pkg.go"),
    "Go import should resolve to pkg/pkg.go:\n{deps}"
  );
  assert!(
    !deps.contains("a.c"),
    "Go import must not resolve to cgo file pkg/a.c:\n{deps}"
  );
}

#[test]
fn c_static_untyped_prototype_marks_later_definition_file_local() {
  let dir = tempfile::tempdir().expect("tempdir");
  let root = dir.path();
  std::fs::write(
    root.join("a.c"),
    r#"static int f();

int f(int x) {
  return x + 1;
}

int local_caller(int x) {
  return f(x);
}
"#,
  )
  .expect("write a.c");
  std::fs::write(
    root.join("b.c"),
    r#"int f(int x);

int remote_caller(int x) {
  return f(x);
}
"#,
  )
  .expect("write b.c");

  let root_str = root.to_str().expect("utf8 root");
  let callers = run(&["callers", "f", root_str]);
  assert!(
    callers.contains("local_caller"),
    "same-file caller should reach f:\n{callers}"
  );
  assert!(
    !callers.contains("remote_caller"),
    "C11 untyped static prototype should make f file-local:\n{callers}"
  );
}

#[test]
fn c_type_definitions_with_object_declarators_surfaced() {
  let dir = tempfile::tempdir().expect("tempdir");
  let c_path = dir.path().join("types.c");
  std::fs::write(
    &c_path,
    r#"struct Point {
  int x;
} origin;

enum Color {
  RED
} primary;

union Data {
  int i;
} sample;

struct Point copy;
"#,
  )
  .expect("write types.c");

  let path_str = c_path.to_str().expect("utf8 path");
  let s = run(&["map", path_str]);
  assert!(s.contains("struct Point"), "struct Point missing:\n{s}");
  assert!(s.contains("enum Color"), "enum Color missing:\n{s}");
  assert!(s.contains("union Data"), "union Data missing:\n{s}");
  assert_eq!(
    s.matches("struct Point").count(),
    1,
    "bodyless `struct Point copy;` should not emit a duplicate type:\n{s}"
  );
}

#[test]
fn c_function_pointer_member_call_does_not_resolve_to_free_function() {
  let dir = tempfile::tempdir().expect("tempdir");
  let root = dir.path();
  std::fs::write(
    root.join("ops.c"),
    r#"struct Ops {
  int (*run)(void);
};

int run(void) {
  return 1;
}

int dispatch(struct Ops *ops) {
  return ops->run();
}
"#,
  )
  .expect("write ops.c");

  let root_str = root.to_str().expect("utf8 root");
  let callers = run(&["callers", "run", root_str]);
  assert!(
    callers.contains("# 0 caller(s) for 'run':"),
    "ops->run() should not resolve to unrelated free function run():\n{callers}"
  );
}

#[test]
fn c_bare_call_does_not_resolve_to_cpp_method() {
  let dir = tempfile::tempdir().expect("tempdir");
  let root = dir.path();
  std::fs::write(
    root.join("clock.hpp"),
    r#"class Clock {
 public:
  void tick() {}
};
"#,
  )
  .expect("write clock.hpp");
  std::fs::write(
    root.join("main.c"),
    r#"void tick(void);

void run_c(void) {
  tick();
}
"#,
  )
  .expect("write main.c");

  let root_str = root.to_str().expect("utf8 root");
  let callers = run(&["callers", "Clock.tick", root_str]);
  assert!(
    !callers.contains("run_c"),
    "bare C call tick() must not resolve to C++ method Clock::tick:\n{callers}"
  );
}

#[test]
fn c_bare_call_does_not_resolve_to_out_of_line_cpp_method() {
  let dir = tempfile::tempdir().expect("tempdir");
  let root = dir.path();
  std::fs::write(
    root.join("clock.cpp"),
    r#"class Clock {
 public:
  void tick();
};

void Clock::tick() {}
"#,
  )
  .expect("write clock.cpp");
  std::fs::write(
    root.join("main.c"),
    r#"void tick(void);

void run_c(void) {
  tick();
}
"#,
  )
  .expect("write main.c");

  let root_str = root.to_str().expect("utf8 root");
  let callers = run(&["callers", "tick", root_str]);
  assert!(
    !callers.contains("run_c"),
    "bare C call tick() must not resolve to out-of-line C++ method Clock::tick:\n{callers}"
  );
}

#[test]
fn c_self_receiver_call_does_not_resolve_to_free_function() {
  let dir = tempfile::tempdir().expect("tempdir");
  let root = dir.path();
  std::fs::write(
    root.join("ops.c"),
    r#"struct Ops {
  int (*run)(void);
};

int run(void) {
  return 1;
}

int dispatch(struct Ops *self) {
  return self->run();
}
"#,
  )
  .expect("write ops.c");

  let root_str = root.to_str().expect("utf8 root");
  let callers = run(&["callers", "run", root_str]);
  assert!(
    callers.contains("# 0 caller(s) for 'run':"),
    "self->run() in C should not resolve to unrelated free function run():\n{callers}"
  );
}

#[test]
fn rust_import_prefers_rs_file_over_c_file_with_same_stem() {
  let dir = tempfile::tempdir().expect("tempdir");
  let root = dir.path();
  std::fs::create_dir_all(root.join("src")).expect("mkdir src");
  std::fs::write(
    root.join("Cargo.toml"),
    "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
  )
  .expect("write Cargo.toml");
  std::fs::write(
    root.join("src").join("util.c"),
    "int helper(void) { return 1; }\n",
  )
  .expect("write util.c");
  std::fs::write(
    root.join("src").join("util.rs"),
    "pub fn helper() -> i32 { 1 }\n",
  )
  .expect("write util.rs");
  std::fs::write(
    root.join("src").join("main.rs"),
    "mod util;\nuse crate::util::helper;\nfn main() { let _ = helper(); }\n",
  )
  .expect("write main.rs");

  let main_rs = root
    .join("src")
    .join("main.rs")
    .to_str()
    .expect("utf8")
    .to_string();
  let deps = run(&["deps", &main_rs]);
  assert!(
    deps.contains("util.rs"),
    "Rust import should resolve to src/util.rs:\n{deps}"
  );
  assert!(
    !deps.contains("util.c"),
    "Rust import must not resolve to src/util.c:\n{deps}"
  );
}

#[test]
fn c_knr_old_style_function_retains_parameter_names() {
  let dir = tempfile::tempdir().expect("tempdir");
  let c_path = dir.path().join("knr.c");
  std::fs::write(
    &c_path,
    r#"int add(a, b)
int a;
int b;
{
  return a + b;
}

int tag(s, n)
const char *s;
long n;
{
  return (int)n;
}
"#,
  )
  .expect("write knr.c");

  let path_str = c_path.to_str().expect("utf8 path");
  let s = run(&["map", path_str]);
  assert!(
    s.contains("add(int a, int b)"),
    "K&R definition should carry each parameter's declared type:\n{s}"
  );
  assert!(
    s.contains("tag(const char *s, long n)"),
    "K&R pointer and scalar parameters should keep distinct types and qualifiers:\n{s}"
  );
}

#[test]
fn c_caller_reaches_extern_c_function_with_qualified_return_type() {
  let dir = tempfile::tempdir().expect("tempdir");
  let root = dir.path();
  std::fs::write(
    root.join("answer.cpp"),
    "extern \"C\" std::size_t answer(void) { return 42; }\n",
  )
  .expect("write answer.cpp");
  std::fs::write(
    root.join("main.c"),
    "unsigned long answer(void);\n\nint run_c(void) {\n  return (int)answer();\n}\n",
  )
  .expect("write main.c");

  let root_str = root.to_str().expect("utf8 root");
  let callers = run(&["callers", "answer", root_str]);
  assert!(
    callers.contains("run_c"),
    "C caller should reach extern \"C\" answer() despite std:: in its return type:\n{callers}"
  );
}

/// A temporary project holding `files`, as `(path, source)`.
fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
  let dir = tempfile::tempdir().expect("tempdir");
  for (path, source) in files {
    let file = dir.path().join(path);
    std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
    std::fs::write(file, source).expect("write");
  }
  dir
}

/// `ast-bro deps` of `file` in a project of `files`.
fn deps_of(file: &str, files: &[(&str, &str)]) -> String {
  let dir = project(files);
  run(&["deps", dir.path().join(file).to_str().expect("utf8")])
}

/// `ast-bro callers` of `symbol` in a project of `files`.
fn callers_of(symbol: &str, files: &[(&str, &str)]) -> String {
  let dir = project(files);
  run(&["callers", symbol, dir.path().to_str().expect("utf8")])
}

const C_HELPER: &str = "int helper(void) { return 1; }\n";

#[test]
fn php_use_prefers_php_file_over_c_file_with_same_stem() {
  let main = "<?php\nuse App\\Foo;\n$x = new Foo();\n";
  let class = "<?php\nnamespace App;\nclass Foo {}\n";
  let plain = deps_of(
    "main.php",
    &[
      ("App/Foo.c", C_HELPER),
      ("App/Foo.php", class),
      ("main.php", main),
    ],
  );
  assert!(
    plain.contains("Foo.php") && !plain.contains("Foo.c "),
    "PHP `use` should resolve to App/Foo.php:\n{plain}"
  );
  let composer = deps_of(
    "main.php",
    &[
      (
        "composer.json",
        r#"{"autoload":{"psr-4":{"App\\":"src/"}}}"#,
      ),
      ("src/Foo.c", C_HELPER),
      ("src/Foo.php", class),
      ("main.php", main),
    ],
  );
  assert!(
    composer.contains("Foo.php") && !composer.contains("Foo.c "),
    "PHP `use` through PSR-4 should resolve to src/Foo.php:\n{composer}"
  );
}

#[test]
fn java_import_prefers_java_file_over_c_file_with_same_stem() {
  let deps = deps_of(
    "Main.java",
    &[
      ("com/foo/Bar.c", C_HELPER),
      (
        "com/foo/Bar.java",
        "package com.foo;\npublic class Bar {}\n",
      ),
      ("Main.java", "import com.foo.Bar;\nclass Main { Bar b; }\n"),
    ],
  );
  assert!(
    deps.contains("Bar.java") && !deps.contains("Bar.c "),
    "Java import should resolve to com/foo/Bar.java:\n{deps}"
  );
}

#[test]
fn js_relative_import_does_not_resolve_to_c_file() {
  let deps = deps_of(
    "main.js",
    &[
      ("util.c", C_HELPER),
      ("main.js", "import { helper } from './util';\nhelper();\n"),
    ],
  );
  assert!(
    !deps.contains("util.c"),
    "`./util` in JavaScript must not name util.c:\n{deps}"
  );
}

#[test]
fn static_prototype_in_an_excluded_branch_leaves_the_definition_external() {
  // Differing parameters, which only C's name-only key matches.
  let c = callers_of(
    "f",
    &[
      (
        "a.c",
        "#ifdef X\nstatic int f(int);\n#else\nint f(double d) { return 1; }\n#endif\n",
      ),
      (
        "b.c",
        "int f(double);\nint remote(void) { return f(1.0); }\n",
      ),
    ],
  );
  assert!(c.contains("::remote"), "C, #else definition:\n{c}");

  let cpp = callers_of(
    "f",
    &[
      (
        "a.cpp",
        "#ifdef X\nstatic int f();\n#else\nint f() { return 1; }\n#endif\n",
      ),
      ("b.cpp", "int f();\nint remote() { return f(); }\n"),
    ],
  );
  assert!(cpp.contains("::remote"), "C++, #else definition:\n{cpp}");

  let elif = callers_of(
    "f",
    &[
      (
        "a.c",
        "#if A\nint g;\n#elif B\nstatic int f(void);\n#else\nint f(void) { return 1; }\n#endif\n",
      ),
      ("b.c", "int f(void);\nint remote(void) { return f(); }\n"),
    ],
  );
  assert!(elif.contains("::remote"), "C, #elif chain:\n{elif}");
}

#[test]
fn static_prototype_that_can_be_built_with_the_definition_keeps_it_internal() {
  let b = ("b.c", "int f(void);\nint remote(void) { return f(); }\n");
  for a in [
    // The same branch.
    "#ifdef X\nint g;\n#else\nstatic int f(void);\nint f(void) { return 1; }\n#endif\n",
    // Outside the conditional the definition stands in.
    "static int f(void);\n#ifdef X\nint g;\n#else\nint f(void) { return 1; }\n#endif\n",
  ] {
    let callers = callers_of("f", &[("a.c", a), b]);
    assert!(
      !callers.contains("::remote"),
      "f is internal to a.c in:\n{a}\n{callers}"
    );
  }
}

#[test]
fn c_caller_reaches_free_function_beside_a_same_named_cpp_member() {
  let free = "extern \"C\" void tick(void) {}\n";
  let member = "void Clock::tick() {}\n";
  let class = "class Clock { public: void tick(); };\n";
  for source in [
    format!("{class}{free}{member}"),
    format!("{class}{member}{free}"),
  ] {
    let callers = callers_of(
      "tick",
      &[
        ("clock.cpp", &source),
        ("main.c", "void tick(void);\nvoid run_c(void) { tick(); }\n"),
      ],
    );
    assert!(
      callers.contains("::run_c"),
      "C should reach the free tick() in:\n{source}\n{callers}"
    );
  }
}

#[test]
fn c_bare_call_does_not_reach_a_cpp_constructor() {
  let declared = "class Widget {\n public:\n  Widget();\n  ~Widget();\n};\n";
  let main = "void Widget(void);\nvoid run_c(void) { Widget(); }\n";
  let defined = format!("{declared}Widget::Widget() {{}}\n");
  let in_source = callers_of("Widget", &[("widget.cpp", &defined), ("main.c", main)]);
  assert!(
    !in_source.contains("::run_c"),
    "C Widget() must not bind to a constructor:\n{in_source}"
  );
  let header = format!("#ifdef __cplusplus\n{declared}#endif\n");
  let including = format!("#include \"widget.h\"\n{main}");
  let in_header = callers_of("Widget", &[("widget.h", &header), ("main.c", &including)]);
  assert!(
    !in_header.contains("::run_c"),
    "C Widget() must not bind to an included constructor:\n{in_header}"
  );
}

#[test]
fn c_callback_does_not_reach_a_cpp_method_of_an_included_header() {
  let callers = callers_of(
    "tick",
    &[
      (
        "clock.h",
        "#ifdef __cplusplus\nclass Clock { public: void tick() {} };\n#endif\nstruct Ops { void (*tick)(void); };\n",
      ),
      (
        "main.c",
        "#include \"clock.h\"\nvoid run_c(struct Ops *ops) { ops->tick(); }\n",
      ),
    ],
  );
  assert!(
    callers.contains("# 0 caller(s) for 'tick':"),
    "ops->tick() must not bind to Clock::tick:\n{callers}"
  );
}

#[test]
fn c_self_receiver_resolves_alike_after_an_update_and_a_cold_build() {
  let dir = project(&[(
    "main.c",
    "struct Ops { int (*run)(void); };\nint dispatch(struct Ops *self) { return self->run(); }\n",
  )]);
  let root = dir.path();
  let root_str = root.to_str().expect("utf8");
  let query = || run(&["callees", "dispatch", root_str, "--json"]);
  query();
  std::fs::write(
    root.join("clock.hpp"),
    "class Clock {\n public:\n  int run() { return 1; }\n};\n",
  )
  .expect("write clock.hpp");
  assert!(root.join(".ast-bro").is_dir(), "no cache to update");
  let updated = query();
  std::fs::remove_dir_all(root.join(".ast-bro")).expect("drop cache");
  let cold = query();
  assert_eq!(updated, cold, "an update and a cold build disagree");
  assert!(
    cold.contains("[unresolved] run"),
    "self->run() must stay unresolved in C:\n{cold}"
  );
}

#[test]
fn c_knr_array_parameters_keep_their_types() {
  let dir = project(&[(
    "knr.c",
    "int first(a, m, cb)\nint a[10];\nconst char *m[2][3];\nint (*cb)(int);\n{\n  return a[0];\n}\n",
  )]);
  let map = run(&["map", dir.path().join("knr.c").to_str().expect("utf8")]);
  assert!(
    map.contains("first(int a[10], const char *m[2][3], int (*cb)(int))"),
    "K&R array and function-pointer parameters should keep their types:\n{map}"
  );
}

#[test]
fn c_receiver_holding_a_path_separator_in_a_string_is_an_object() {
  for arg in ["plain", "::", "a\\\\b"] {
    let source = format!(
      "struct Ops {{ int (*run)(void); }};\nstruct Ops *lookup(const char *name);\nint run(void) {{ return 1; }}\nint dispatch(void) {{ return lookup(\"{arg}\")->run(); }}\n"
    );
    let callers = callers_of("run", &[("ops.c", &source)]);
    assert!(
      callers.contains("# 0 caller(s) for 'run':"),
      "lookup(\"{arg}\")->run() must not bind to the free run():\n{callers}"
    );
  }
}

#[test]
fn static_prototype_under_the_opposite_condition_leaves_the_definition_external() {
  let b = ("b.c", "int f(void);\nint remote(void) { return f(); }\n");
  for a in [
    "#ifdef X\nstatic int f(void);\n#endif\n#ifndef X\nint f(void) { return 1; }\n#endif\n",
    "#ifndef X\nstatic int f(void);\n#endif\n#ifdef X\nint f(void) { return 1; }\n#endif\n",
    "#if defined(X)\nstatic int f(void);\n#endif\n#if !defined(X)\nint f(void) { return 1; }\n#endif\n",
    "#ifdef X\nstatic int f(void);\n#endif\n#ifdef X\nint g;\n#else\nint f(void) { return 1; }\n#endif\n",
    // A `//` comment that ends in a backslash continues onto the next line,
    // so the `#define X` there is comment text and X stays undefined.
    "#ifdef X\nstatic int f(void);\n#endif\n// note \\\n#define X\n#ifndef X\nint f(void) { return 1; }\n#endif\n",
    // Comments in the condition, and a directive that is only a comment.
    "#if defined(X)\nstatic int f(void);\n#endif\n#if !defined /* why */ (X)\nint f(void) { return 1; }\n#endif\n",
    "#ifdef X\nstatic int f(void);\n#endif\n/*\n#define X\n*/\n#ifndef X\nint f(void) { return 1; }\n#endif\n",
    // What comes before both conditions changes neither against the other.
    "#include \"on.h\"\n#define X\n#ifdef X\nstatic int f(void);\n#endif\n#ifndef X\nint f(void) { return 1; }\n#endif\n",
  ] {
    let callers = callers_of("f", &[("a.c", a), b]);
    assert!(
      callers.contains("::remote"),
      "f is external in:\n{a}\n{callers}"
    );
  }
}

#[test]
fn static_prototype_under_a_condition_that_can_also_hold_keeps_the_definition_internal() {
  let b = ("b.c", "int f(void);\nint remote(void) { return f(); }\n");
  for a in [
    // The same condition twice.
    "#ifdef X\nstatic int f(void);\n#endif\n#ifdef X\nint f(void) { return 1; }\n#endif\n",
    // Different macros.
    "#ifdef X\nstatic int f(void);\n#endif\n#ifndef Y\nint f(void) { return 1; }\n#endif\n",
    // The first block defines the macro the second one asks for.
    "#ifndef X\n#define X\nstatic int f(void);\n#endif\n#ifdef X\nint f(void) { return 1; }\n#endif\n",
    // The macro is dropped in between.
    "#ifdef X\nstatic int f(void);\n#endif\n#undef X\n#ifndef X\nint f(void) { return 1; }\n#endif\n",
    "#ifdef X\nstatic int f(void);\n#endif\n#undef /* why */ X\n#ifndef X\nint f(void) { return 1; }\n#endif\n",
    "#ifdef X\nstatic int f(void);\n#endif\n#undef \\\n  X\n#ifndef X\nint f(void) { return 1; }\n#endif\n",
    "#ifdef FLAG\nstatic int f(void);\n#endif\n#undef FL\\\nAG\n#ifndef FLAG\nint f(void) { return 1; }\n#endif\n",
    // An included header may drop it, between the blocks or in the first.
    "#ifdef X\nstatic int f(void);\n#endif\n#include \"off.h\"\n#ifndef X\nint f(void) { return 1; }\n#endif\n",
    "#ifdef X\n#include \"off.h\"\nstatic int f(void);\n#endif\n#ifndef X\nint f(void) { return 1; }\n#endif\n",
  ] {
    let callers = callers_of("f", &[("a.c", a), b]);
    assert!(
      !callers.contains("::remote"),
      "f is internal to a.c in:\n{a}\n{callers}"
    );
  }
}

#[test]
fn elifdef_branch_includes_are_dependencies() {
  let deps = deps_of(
    "m.c",
    &[
      ("a.h", "int a;\n"),
      ("b.h", "int b;\n"),
      (
        "m.c",
        "#ifdef A\n#include \"a.h\"\n#elifdef B\n#include \"b.h\"\n#endif\n",
      ),
    ],
  );
  assert!(
    deps.contains("b.h"),
    "an #include in an #elifdef branch is a dependency:\n{deps}"
  );
}

#[test]
fn c_bare_call_reaches_a_free_function_taking_a_nested_type() {
  // `Clock::tick t` is a parameter type here, not a member named tick.
  let callers = callers_of(
    "tick",
    &[
      (
        "h.hpp",
        "struct Clock { struct tick {}; };\nint tick(Clock::tick t) { return 0; }\n",
      ),
      (
        "main.c",
        "int tick(void *t);\nint run_c(void) { return tick(0); }\n",
      ),
    ],
  );
  assert!(
    callers.contains("::run_c"),
    "C should reach the free tick() in:\n{callers}"
  );
}

#[test]
fn c_caller_does_not_reach_a_static_function_merged_with_an_out_of_line_member() {
  // Both definitions are `clock.cpp::tick`. The free one is file-local and the
  // member is C++ only, so a C caller in another file reaches neither.
  let main = ("main.c", "void tick(void);\nvoid run_c(void) { tick(); }\n");
  for source in [
    "class Clock { public: void tick(); };\nstatic void tick(void) {}\nvoid Clock::tick() {}\n",
    "class Clock { public: void tick(); };\nvoid Clock::tick() {}\nstatic void tick(void) {}\n",
  ] {
    let callers = callers_of("tick", &[("clock.cpp", source), main]);
    assert!(
      !callers.contains("::run_c"),
      "C must not reach tick() in:\n{source}\n{callers}"
    );
  }
}

#[test]
fn c_caller_reaches_external_definition_merged_with_static_definition() {
  let b = ("b.c", "int f(void);\nint remote(void) { return f(); }\n");
  for (file, source) in [
    (
      "a.c",
      "#ifdef LOCAL\nstatic int f(void) { return 1; }\n#else\nint f(void) { return 2; }\n#endif\n",
    ),
    (
      "a.cpp",
      "static int f(int x) { return x; }\nextern \"C\" int f(void) { return 0; }\n",
    ),
  ] {
    let callers = callers_of("f", &[(file, source), b]);
    assert!(
      callers.contains("::remote"),
      "C should reach external f() in {file}:\n{source}\n{callers}"
    );
  }
}

#[test]
fn c_bare_call_reaches_free_function_with_template_return_type_of_same_name() {
  let main = ("main.c", "void tick(void);\nvoid run_c(void) { tick(); }\n");
  for source in [
    "namespace ns { template<typename T> struct tick {}; }\nextern \"C\" ns::tick<int> tick(void) { return {}; }\n",
    "namespace ns { template<typename T> struct tick {}; }\nns::tick<int> tick() { return {}; }\n",
  ] {
    let callers = callers_of("tick", &[("h.cpp", source), main]);
    assert!(
      callers.contains("::run_c"),
      "C should reach free tick() with template return type:\n{source}\n{callers}"
    );
  }
}

#[test]
fn c_bare_call_does_not_reach_cpp_member_with_parenthesized_template_arg() {
  let callers = callers_of(
    "tick",
    &[
      (
        "clock.cpp",
        "class Clock {\n public:\n  template<bool B> void tick();\n};\nvoid Clock::tick<(1>0)>() {}\n",
      ),
      ("main.c", "void tick(void);\nvoid run_c(void) { tick(); }\n"),
    ],
  );
  assert!(
    !callers.contains("::run_c"),
    "C must not reach Clock::tick<(1>0)>():\n{callers}"
  );
}

#[test]
fn c_caller_reaches_a_static_function_in_an_extern_c_block_of_a_header() {
  let header = "#ifdef __cplusplus\nnamespace api { extern \"C\" {\n#endif\nstatic inline int clamp(int x) { return x; }\n#ifdef __cplusplus\n} }\n#endif\n";
  let plain = "namespace api { extern \"C\" {\nstatic inline int clamp(int x) { return x; }\n} }\n";
  let main = (
    "main.c",
    "#include \"util.h\"\nint c_caller(void) { return clamp(1); }\n",
  );
  for source in [header, plain] {
    let callers = callers_of("clamp", &[("util.h", source), main]);
    assert!(callers.contains("::c_caller"), "{source}\n{callers}");
  }
  // In a translation unit it stays internal.
  let callers = callers_of("clamp", &[("util.cpp", plain), main]);
  assert!(!callers.contains("::c_caller"), "{callers}");
}

#[test]
fn c_bare_call_tells_members_apart_whatever_parentheses_the_signature_holds() {
  let main = (
    "main.c",
    "void tick(void);\nvoid c_caller(void) { tick(); }\n",
  );
  for (source, reached) in [
    ("decltype(0) Clock::tick() { return 1; }\n", false),
    (
      "std::function<void()> Clock::tick() { return {}; }\n",
      false,
    ),
    ("int tick(Clock::tick (*fp)()) { return 1; }\n", true),
    ("auto tick() -> Clock::tick { return {}; }\n", true),
    (
      "decltype(\"(\") Clock::tick() { return {}; }\n",
      false,
    ),
    ("decltype(1'000) Clock::tick() { return 1; }\n", false),
    ("decltype(0xA'B) Clock::tick() { return 0; }\n", false),
    ("decltype(0xFF'FF) Clock::tick() { return 0; }\n", false),
    (
      "struct Clock { using tick = int; };\nextern \"C\" auto tick(decltype(0 < 1) v) -> Clock::tick { return v; }\n",
      true,
    ),
    (
      "template<int> struct Box {};\nstruct S { int value; };\nconstexpr S s{1};\nconstexpr const S *p = &s;\nstruct Clock { Box<p->value> tick(); };\nBox<p->value> Clock::tick() { return {}; }\n",
      false,
    ),
  ] {
    let callers = callers_of("tick", &[("clock.cpp", source), main]);
    assert_eq!(
      callers.contains("::c_caller"),
      reached,
      "{source}\n{callers}"
    );
  }
}

#[test]
fn extern_c_is_a_modifier_and_not_a_visibility() {
  for source in [
    "extern \"C\" int one(void) { return 1; }\n",
    "extern \"C\" { int one(void) { return 1; } }\n",
    "extern \"C\" int one(void);\nint one(void) { return 1; }\n",
  ] {
    let dir = project(&[("one.cpp", source)]);
    let map = run(&[
      "map",
      "--json",
      dir.path().join("one.cpp").to_str().expect("utf8"),
    ]);
    let json: serde_json::Value = serde_json::from_str(&map).expect("json");
    let one = find_named(&json, "one").expect("one() in the map");
    assert_eq!(one["visibility"], "", "{source}\n{map}");
    assert_eq!(
      one["modifiers"],
      serde_json::json!(["extern \"C\""]),
      "{source}\n{map}"
    );
  }
}

/// The first object in `json` whose `name` is `name`.
fn find_named<'a>(json: &'a serde_json::Value, name: &str) -> Option<&'a serde_json::Value> {
  if json["name"] == name {
    return Some(json);
  }
  match json {
    serde_json::Value::Array(items) => items.iter().find_map(|v| find_named(v, name)),
    serde_json::Value::Object(fields) => fields.values().find_map(|v| find_named(v, name)),
    _ => None,
  }
}

#[test]
fn c_caller_skips_namespaced_cpp_function_unless_extern_c() {
  let main_c = (
    "main.c",
    "#include <unistd.h>\nint c_caller(int fd, void *b) { return read(fd, b, 4); }\n",
  );
  let other_cpp = (
    "other.cpp",
    "namespace app { int read(int fd, void *b, int n); }\nint cpp_caller(int fd, void *b) { return app::read(fd, b, 4); }\n",
  );

  // Plain namespaced C++ function: unreachable from C, reachable from C++.
  let callers = callers_of(
    "read",
    &[
      (
        "app.cpp",
        "namespace app { int read(int fd, void *b, int n) { return 0; } }\n",
      ),
      main_c,
      other_cpp,
    ],
  );
  assert!(
    !callers.contains("::c_caller"),
    "C must not reach app::read:\n{callers}"
  );
  assert!(
    callers.contains("::cpp_caller"),
    "C++ must still reach app::read:\n{callers}"
  );

  // Nested extern "C++" inside extern "C": still unreachable from C.
  let callers = callers_of(
    "read",
    &[
      (
        "app.cpp",
        "namespace app { extern \"C\" { extern \"C++\" { int read(int fd, void *b, int n) { return 0; } } } }\n",
      ),
      main_c,
    ],
  );
  assert!(
    !callers.contains("::c_caller"),
    "C must not reach extern \"C++\" app::read:\n{callers}"
  );

  // Namespaced function with extern "C" (direct, braced, or via earlier prototype): reachable from C.
  for source in [
    "namespace app { extern \"C\" int read(int fd, void *b, int n) { return 0; } }\n",
    "namespace app { extern \"C\" { int read(int fd, void *b, int n) { return 0; } } }\n",
    "extern \"C\" { namespace app { int read(int fd, void *b, int n) { return 0; } } }\n",
    "namespace app {\nextern \"C\" int read(int fd, void *b, int n);\nint read(int fd, void *b, int n) { return 0; }\n}\n",
    "namespace app {\nextern \"C\" { int read(int fd, void *b, int n); }\nint read(int fd, void *b, int n) { return 0; }\n}\n",
    "namespace app {\ntypedef int fd_t;\nextern \"C\" int read(fd_t fd, int (*cb)(int));\nint read(int fd, int (*cb)(int x)) { return 0; }\n}\n",
  ] {
    let callers = callers_of("read", &[("app.cpp", source), main_c]);
    assert!(
      callers.contains("::c_caller"),
      "C should reach extern \"C\" read in:\n{source}\n{callers}"
    );
  }
}

#[test]
fn extern_c_cplusplus_header_guard_produces_no_parse_error_warning() {
  for guard in [
    "#ifdef __cplusplus",
    "#if defined(__cplusplus)",
    "#if __cplusplus",
    "#if (defined(__cplusplus))",
    "#if ((__cplusplus))",
  ] {
    let source = format!(
      "#ifndef API_H\n#define API_H\n\n\
       {guard}\nextern \"C\" {{\n#endif\n\n\
       struct node {{ int v; }};\n\
       static inline int first(const struct node *n) {{ return n->v; }}\n\n\
       {guard}\n}}\n#endif\n\n\
       #endif\n"
    );
    let dir = project(&[("api.h", &source)]);
    let path = dir.path().join("api.h");
    let path_str = path.to_str().expect("utf8");

    let text = run(&["map", path_str]);
    assert!(
      !text.contains("WARNING:"),
      "unexpected parse error warning for {guard}:\n{text}"
    );
    assert!(text.contains("struct node"), "{text}");
    assert!(text.contains("first"), "{text}");

    let raw_json = run(&["map", "--json", path_str]);
    let json: serde_json::Value = serde_json::from_str(&raw_json).expect("json");
    let file = &json["files"][0];
    assert_eq!(file["error_count"], 0, "{guard}\n{raw_json}");
    assert!(file["warning"].is_null(), "{guard}\n{raw_json}");
  }

  // Comments and other conditionals in the block leave the guard a guard.
  let busy = "#ifdef __cplusplus\nextern \"C\" { // open\n#endif /* __cplusplus */\n\
              #ifdef FEATURE\nint f(void);\n#endif\n\
              #ifdef __cplusplus\n/* close */\n} // extern \"C\"\n#endif\n";
  assert_eq!(parse_errors_of(busy), 0, "{busy}");
}

/// The `error_count` that `map --json` gives a header holding `source`.
fn parse_errors_of(source: &str) -> u64 {
  let dir = project(&[("api.h", source)]);
  let map = run(&[
    "map",
    "--json",
    dir.path().join("api.h").to_str().expect("utf8"),
  ]);
  let json: serde_json::Value = serde_json::from_str(&map).expect("json");
  let file = &json["files"][0];
  let errors = file["error_count"].as_u64().expect("error_count");
  assert_eq!(file["warning"].is_null(), errors == 0, "{map}");
  errors
}

#[test]
fn an_unmatched_endif_outside_the_cplusplus_guard_still_counts() {
  for (expected, source) in [
    // No guard at all: the stray `#endif` does not close the `#if`.
    (1, "extern \"C\" {\n#endif\n#if FEATURE\nint f(void);\n}\n"),
    // Both halves test another macro, or only one of them does.
    (1, "#ifdef __cplusplus\nextern \"C\" {\n#endif\nint f(void);\n#ifdef FEATURE\n}\n#endif\n"),
    (1, "#if !defined(__cplusplus)\nextern \"C\" {\n#endif\nint f(void);\n#if !defined(__cplusplus)\n}\n#endif\n"),
    (1, "#ifdef FEATURE\nextern \"C\" {\n#endif\nint f(void);\n#ifdef __cplusplus\n}\n#endif\n"),
    // The stray `#endif` and the missing one are in different blocks.
    (1, "extern \"C\" {\n#endif\nint f(void);\n}\nextern \"C\" {\n#ifdef __cplusplus\nint g(void);\n}\n"),
    // The guard, and an error of the header's own.
    (2, "#ifdef __cplusplus\nextern \"C\" {\n#endif\nvoid broken( { { ;\n#ifdef __cplusplus\n}\n#endif\n"),
    (2, "#ifdef __cplusplus\nextern \"C\" {\n#endif\n#ifdef X\nint f(void);\n#ifdef __cplusplus\n}\n#endif\n"),
  ] {
    assert_eq!(parse_errors_of(source), expected, "{source}");
  }
  // One error is left out for the guard, and only that one.
  let no_comma = "#ifdef __cplusplus\nextern \"C\" {\n#endif\nint a[] = {1 2};\n\
                  #ifdef __cplusplus\n}\n#endif\n";
  assert_eq!(parse_errors_of(no_comma), 1);
}
