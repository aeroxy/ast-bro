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
