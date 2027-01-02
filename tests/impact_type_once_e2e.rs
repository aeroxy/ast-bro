//! `impact` on a constructed class reports the class once (#100). A TS
//! `new Foo()` targets the class's qn, which also matches as the class's
//! function side, so `impact Foo` printed `matched 2 symbols` and a
//! `function Foo` report with no line beside the class's own, which already
//! covers the construction and the callers above it.

mod common;

use common::{stderr, stdout, Repo};

fn json(r: &Repo, args: &[&str]) -> serde_json::Value {
  let out = r.run(args);
  assert!(out.status.success(), "{args:?}: stderr: {}", stderr(&out));
  serde_json::from_str(&stdout(&out)).expect("JSON")
}

#[test]
fn a_constructed_class_is_one_report() {
  let r = Repo::new();
  r.write(
    "model.ts",
    "export class Foo {\n  run(): number { return 1; }\n}\n",
  );
  r.write(
    "app.ts",
    "import { Foo } from './model';\nexport function make(): Foo { return new Foo(); }\n\
     export function boot() { return make(); }\n",
  );
  let out = r.run(&["impact", "Foo", "--depth", "2", "."]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  let (text, notes) = (stdout(&out), stderr(&out));
  assert!(!notes.contains("matched"), "{notes}");
  assert!(text.starts_with("⊕ class Foo"), "{text}");
  assert!(!text.contains("⊕ function Foo"), "{text}");
  // The class's report still reaches the callers of the constructing
  // function.
  assert!(text.contains("function boot"), "{text}");

  let doc = json(&r, &["impact", "Foo", "--json", "."]);
  assert_eq!(doc["candidates"], 1, "{doc}");
  assert_eq!(doc["impacts"].as_array().map(Vec::len), Some(1), "{doc}");
}

#[test]
fn a_function_sharing_the_class_s_name_keeps_its_report() {
  let r = Repo::new();
  r.write(
    "foo.php",
    "<?php\nfunction Foo() { return 1; }\nclass Foo {}\n",
  );
  r.write(
    "app.php",
    "<?php\nfunction run() { return Foo(); }\nfunction build() { return new Foo(); }\n",
  );
  let doc = json(&r, &["impact", "Foo", "--json", "."]);
  assert_eq!(doc["impacts"].as_array().map(Vec::len), Some(2), "{doc}");
}

/// A Rust tuple struct `TFoo` that `make` calls (`TFoo(3)`) and `literal`
/// builds (`TFoo { 0: 3 }`), with `make` also calling `literal`.
fn tuple_struct(b: &str) -> Repo {
  let r = Repo::new();
  r.write(
    "Cargo.toml",
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  r.write("src/lib.rs", "pub mod a;\npub mod b;\n");
  r.write("src/a.rs", "pub struct TFoo(pub i32);\n");
  r.write("src/b.rs", b);
  r
}

#[test]
fn a_tuple_struct_s_own_report_lists_its_calls() {
  // `make` both calls `TFoo(3)` and reaches the struct at depth 2, through
  // `literal`. Its own report has it as a direct dependent, so no second one
  // for the function side is needed.
  let r = tuple_struct(
    "use crate::a::TFoo;\npub fn literal() -> TFoo { TFoo { 0: 3 } }\n\
     pub fn make() -> TFoo { literal(); TFoo(3) }\n",
  );
  let doc = json(&r, &["impact", "TFoo", "--depth", "2", "--json", "."]);
  assert_eq!(doc["impacts"].as_array().map(Vec::len), Some(1), "{doc}");
  let sections = doc["impacts"][0]["sections"].as_array().unwrap();
  let direct = sections
    .iter()
    .find(|s| s["title"].as_str().unwrap().contains("called by"))
    .unwrap();
  let direct: Vec<&str> = direct["entries"]
    .as_array()
    .unwrap()
    .iter()
    .map(|e| e["qn"].as_str().unwrap())
    .collect();
  assert_eq!(direct, ["src/b.rs::literal", "src/b.rs::make"], "{doc}");
}

#[test]
fn a_depth_cut_shows_in_the_one_report() {
  // The walk from the struct's constructions stops before the test, and the
  // report says so.
  let r = tuple_struct(
    "use crate::a::TFoo;\npub fn make() -> TFoo { TFoo(3) }\npub fn mid() -> TFoo { make() }\n\
     #[cfg(test)]\nmod tests {\n    #[test]\n    fn t() { super::mid(); }\n}\n",
  );
  let doc = json(
    &r,
    &[
      "impact", "TFoo", "--mode", "tests", "--depth", "2", "--json", ".",
    ],
  );
  let impacts = doc["impacts"].as_array().unwrap();
  assert_eq!(impacts.len(), 1, "{doc}");
  assert_eq!(impacts[0]["frontier_truncated"], true, "{doc}");
}
