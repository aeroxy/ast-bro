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
    "union Value { int i; float f; };\ntypedef struct { int x; } Point;\n\
     extern \"C\" { int c_linkage(int v) { return v; } }\nextern \"C\" int solo(int v) { return v; }\n",
  );
  let map = ok(r.run(&["map", "api.hpp"]));
  for entry in [
    "union Value",
    "struct Point",
    "int c_linkage(int v)",
    "int solo(int v)",
  ] {
    assert!(map.contains(entry), "{entry}: {map}");
  }
  let show = ok(r.run(&["show", "api.hpp", "Point"]));
  assert!(show.contains("typedef struct { int x; } Point;"), "{show}");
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
