//! C++ member and top-level shapes the outline used to drop or misname
//! (part of #184): reference and pointer returns, conversion operators,
//! member templates, nested types, several declarators in one declaration,
//! function-pointer members, `union`, `typedef struct` and `extern "C"`; and
//! a definition's parameters, which were read from the wrong node.

mod common;

use common::{stderr, stdout, Repo};
use std::process::Output;

fn ok(out: Output) -> String {
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  stdout(&out)
}

/// `(kind, name)` of each member of the top-level declaration `name`.
fn members(r: &Repo, file: &str, name: &str) -> Vec<(String, String)> {
  let json: serde_json::Value = serde_json::from_str(&ok(r.run(&["map", file, "--json"]))).unwrap();
  json["files"][0]["declarations"]
    .as_array()
    .unwrap()
    .iter()
    .find(|d| d["name"] == name)
    .unwrap_or_else(|| panic!("no {name} in {json}"))["children"]
    .as_array()
    .unwrap()
    .iter()
    .map(|c| {
      (
        c["kind"].as_str().unwrap().to_string(),
        c["name"].as_str().unwrap().to_string(),
      )
    })
    .collect()
}

#[test]
fn class_members_keep_their_shape_and_name() {
  let r = Repo::new();
  r.write(
    "holder.hpp",
    "class Holder {\n public:\n  const int& getRef() const;\n  int* getPtr();\n\
     operator bool() const { return true; }\n  explicit operator int() const;\n\
     template <typename T> T convert(T t);\n  class Inner { void innerMethod(); };\n\
     enum Mode { A, B };\n  int a, b;\n  int (*handler)(int);\n  int arr[4];\n\
     Holder();\n  ~Holder();\n};\n",
  );
  let got = members(&r, "holder.hpp", "Holder");
  let has = |kind: &str, name: &str| got.iter().any(|(k, n)| k == kind && n == name);
  for (kind, name) in [
    ("method", "getRef"),
    ("method", "getPtr"),
    ("operator", "operator bool"),
    ("operator", "operator int"),
    ("method", "convert"),
    ("class", "Inner"),
    ("enum", "Mode"),
    ("field", "a"),
    ("field", "b"),
    // A pointer to a function is data, named by its identifier.
    ("field", "handler"),
    ("field", "arr"),
    ("ctor", "Holder"),
    ("dtor", "~Holder"),
  ] {
    assert!(has(kind, name), "{kind} {name}: {got:?}");
  }
  let show = ok(r.run(&["show", "holder.hpp", "getRef"]));
  assert!(show.contains("const int& getRef() const;"), "{show}");
  let map = ok(r.run(&["map", "holder.hpp"]));
  assert!(map.contains("int* getPtr()"), "{map}");
  assert!(map.contains("void innerMethod()"), "{map}");
}

#[test]
fn top_level_unions_typedefs_and_extern_c_are_read() {
  let r = Repo::new();
  r.write(
    "api.hpp",
    "union Value { int i; float f; };\ntemplate <typename T> union Slot { T t; int i; };\n\
     typedef struct {\n  int x;\n} Point;\ntypedef struct {\n  int h;\n} *Handle;\n\
     extern \"C\" { int c_linkage(int v) { return v; } }\nextern \"C\" int solo(int v) { return v; }\n",
  );
  let map = ok(r.run(&["map", "api.hpp"]));
  for entry in [
    "union Value",
    "union Slot",
    "struct Point",
    // A pointer alias names the type by its identifier, not `*Handle`.
    "struct Handle",
    "int c_linkage(int v)",
    "int solo(int v)",
  ] {
    assert!(map.contains(entry), "{entry}: {map}");
  }
  // A typedef spans the whole declaration, over every line of it.
  let show = ok(r.run(&["show", "api.hpp", "Point"]));
  assert!(show.contains("api.hpp:3-5 "), "{show}");
  assert!(show.contains("} Point;"), "{show}");
}

/// What a member's signature tells apart: a `const` overload, a conversion
/// operator's target, a ref qualifier; and the lines a member template takes.
#[test]
fn signatures_keep_qualifiers_and_member_templates_their_header() {
  let r = Repo::new();
  r.write(
    "q.hpp",
    "class Q {\n  const int& get() const;\n  int& get();\n  operator int*() const;\n\
     operator const int&() &&;\n  int size() const { return 0; }\n  int (max)(int a, int b);\n\
     template <typename T>\n  T convert(T t);\n  class Impl;\n  struct Inner { int x; } value;\n\
     typedef struct { int y; } Pt;\n  struct { int anon_x; } anon_value;\n};\n",
  );
  let map = ok(r.run(&["map", "q.hpp"]));
  for entry in [
    "const int& get() const",
    "int& get()",
    "operator int*() const",
    "operator const int&() &&",
    "int size() const",
    // Parentheses around a bare name still declare a function.
    "int max(int a, int b)",
    "class Impl",
    "struct Inner",
    "struct Inner value",
    "struct Pt",
    // An unnamed type's members are listed under the field declared with it.
    "struct {…} anon_value",
    "int anon_x",
  ] {
    assert!(map.contains(entry), "{entry}: {map}");
  }
  let show = ok(r.run(&["show", "q.hpp", "convert"]));
  assert!(show.contains("template <typename T>"), "{show}");
}

/// A definition's parameters and the `*` of its return type sit on its
/// declarator, and are read from there.
#[test]
fn a_definition_shows_its_parameters() {
  let r = Repo::new();
  r.write(
    "defs.cpp",
    "char* dup(const char* s, int n) { return 0; }\nclass K {\n  void m(int x) {}\n};\n",
  );
  let map = ok(r.run(&["map", "defs.cpp"]));
  assert!(map.contains("char* dup(const char* s, int n)"), "{map}");
  assert!(map.contains("void m(int x)"), "{map}");
}

/// Unnamed types nested with two objects at every level are listed once per
/// level, under the first object, not copied under each: a copy per object
/// doubles the tree with each level. Ten levels tell the two apart (one
/// `leaf` against 1,024) without costing a regressed build much memory.
#[test]
fn nested_unnamed_types_are_not_copied_per_object() {
  let r = Repo::new();
  let depth = 10;
  let mut src = String::from("struct Outer { ");
  for _ in 0..depth {
    src.push_str("struct { ");
  }
  src.push_str("int leaf; ");
  for i in 0..depth {
    src.push_str(&format!("}} a{i}, b{i}; "));
  }
  src.push_str("};\n");
  r.write("deep.hpp", &src);
  let map = ok(r.run(&["map", "deep.hpp"]));
  assert_eq!(map.matches("int leaf").count(), 1, "{:.400}", map);
}

/// An export or visibility macro between `class` and the name made the class
/// parse as a function (#184). The macro is blanked for the parse only, so
/// the class has its members, bases and calls, and `show` prints it as
/// written; text that reads the same in a string or a comment is left as it
/// is, and so is an upper-case name that only looks like a macro.
#[test]
fn an_export_macro_leaves_the_class_whole() {
  let r = Repo::new();
  r.write(
    "api.hpp",
    "#pragma once\n#include \"export.h\"\nvoid helper() {}\n\
     class MYLIB_API Env {\n public:\n  virtual void Schedule();\n  void run() { helper(); }\n};\n\
     class MYLIB_API UMyComponent : public UActorComponent {\n public:\n  void Tick(float dt);\n};\n\
     struct LEVELDB_EXPORT Options final {\n  int size;\n};\n\
     template <typename T>\nclass Q_CORE_EXPORT Q_DECL_DEPRECATED Box {\n  T value;\n};\n\
     class MYLIB_API api::Qualified {\n  void q();\n};\n\
     class FOO final {\n  void run();\n};\n\
     struct STAT { int value; };\nstruct Holder {\n  struct STAT st{};\n  int n;\n};\n\
     void with_default(const char* text = \"class FOO Bar {\") {}\n\
     // class MYLIB_API Commented { void c(); };\n\
     void derive(const char* how = \"class EXPORT_X Thing : public Base\") {}\n\
     const char* raw = R\"x(class MYLIB_API Raw { void r(); };)x\";\n",
  );
  let env = members(&r, "api.hpp", "Env");
  for member in ["Schedule", "run"] {
    assert!(env.iter().any(|(_, n)| n == member), "{member}: {env:?}");
  }
  assert!(members(&r, "api.hpp", "Options")
    .iter()
    .any(|(_, n)| n == "size"));
  assert!(members(&r, "api.hpp", "Box")
    .iter()
    .any(|(_, n)| n == "value"));

  let show = ok(r.run(&["show", "api.hpp", "UMyComponent"]));
  assert!(
    show.contains("class MYLIB_API UMyComponent : public UActorComponent {"),
    "{show}"
  );
  let implementors = ok(r.run(&["implements", "UActorComponent", "."]));
  assert!(implementors.contains("UMyComponent"), "{implementors}");
  let callers = ok(r.run(&["callers", "helper", "."]));
  assert!(callers.contains("api.hpp::Env::run"), "{callers}");
  assert!(members(&r, "api.hpp", "api::Qualified")
    .iter()
    .any(|(_, n)| n == "q"));

  // No macro: `FOO` is the class's own name, and `st` a braced field.
  assert!(members(&r, "api.hpp", "FOO")
    .iter()
    .any(|(_, n)| n == "run"));
  let holder = members(&r, "api.hpp", "Holder");
  assert!(
    holder.iter().any(|(k, n)| n == "st" && k == "field"),
    "{holder:?}"
  );
  // The parse reads strings and comments as written.
  let map = ok(r.run(&["map", "api.hpp"]));
  assert!(
    map.contains("void with_default(const char* text = \"class FOO Bar {\")"),
    "{map}"
  );
  assert!(!map.contains("Commented") && !map.contains("Raw"), "{map}");
  assert!(
    map.contains("void derive(const char* how = \"class EXPORT_X Thing : public Base\")"),
    "{map}"
  );
}

/// A parameter with a default and a variadic one are parameters too; only
/// plain ones reached the signature.
#[test]
fn defaulted_and_variadic_parameters_reach_the_signature() {
  let r = Repo::new();
  r.write(
    "p.cpp",
    "void plain(const char* text = \"hello\") {}\nvoid log(const char* fmt, ...) {}\n\
     template <typename... Args> void fwd(Args... args) {}\n\
     class K { public: void m(int n = 3); };\n",
  );
  let map = ok(r.run(&["map", "p.cpp"]));
  for sig in [
    "void plain(const char* text = \"hello\")",
    "void log(const char* fmt, ...)",
    "void fwd(Args... args)",
    "void m(int n = 3)",
  ] {
    assert!(map.contains(sig), "{sig}: {map}");
  }
}

/// A class body with only inline methods, an access label, a constructor's
/// initializer list or a digit separator is still a class body; a braced
/// initializer with calls in it is still a field.
#[test]
fn an_export_macro_before_inline_only_bodies_is_blanked() {
  let r = Repo::new();
  r.write(
    "inl.hpp",
    "void helper() {}\nclass API Worker { public: void run() {} };\n\
     class API Inline { void go() { helper(); } };\n\
     class API Pair { void set(int a, int b) { } };\n\
     class API Config {\n  int n = 1'000;\n};\n\
     class API Ctor { Ctor() : x(1) {} int x; };\n\
     struct STAT { int v; };\nstruct Holder { struct STAT u{ make(1, 2), 3 }; };\n\
     char c = 'a';\nclass API After { void z(); };\n",
  );
  for (class, member) in [
    ("Worker", "run"),
    ("Inline", "go"),
    ("Pair", "set"),
    ("Config", "n"),
    ("Ctor", "x"),
    ("After", "z"),
  ] {
    let members = members(&r, "inl.hpp", class);
    assert!(
      members.iter().any(|(_, n)| n == member),
      "{class}.{member}: {members:?}"
    );
  }
  let holder = members(&r, "inl.hpp", "Holder");
  assert!(
    holder.iter().any(|(k, n)| n == "u" && k == "field"),
    "{holder:?}"
  );
}
