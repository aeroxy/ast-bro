//! A call written inside the arguments of a standard Rust macro (`format!`,
//! `assert_eq!`, `vec!`) reaches the call graph (#180). The grammar leaves a
//! macro's arguments as a flat token tree, so they are parsed again as an
//! expression and walked like any other code.

mod common;

use common::{stderr, stdout, Repo};
use std::process::Output;

fn ok(out: Output) -> String {
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  stdout(&out)
}

fn crate_with(lib: &str) -> Repo {
  let r = Repo::new();
  r.write(
    "Cargo.toml",
    "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
  );
  r.write("src/lib.rs", lib);
  r
}

#[test]
fn calls_in_format_and_assert_arguments_are_recorded() {
  let r = crate_with(
    "pub fn label() -> String { \"x\".into() }\n\
     pub fn count() -> usize { 3 }\n\
     pub fn report() -> String { format!(\"{}\", label()) }\n\
     pub fn direct() -> usize { count() }\n\
     #[cfg(test)]\nmod tests {\n    #[test]\n    fn counts() { assert_eq!(super::count(), 3); }\n}\n",
  );
  let label = ok(r.run(&["callers", "label", "."]));
  assert!(label.contains("src/lib.rs:3 "), "{label}");
  assert!(label.contains("src/lib.rs::report"), "{label}");
  let count = ok(r.run(&["callers", "count", "."]));
  assert!(count.contains("# 2 caller(s)"), "{count}");
  assert!(count.contains("src/lib.rs::tests::counts"), "{count}");
  let callees = ok(r.run(&["callees", "report", "."]));
  assert!(
    callees.contains("format") && callees.contains("src/lib.rs::label"),
    "{callees}"
  );
}

/// Macros inside macros, on the lines the calls are written on, and the
/// forms whose tokens are not a tuple as written: `vec![x; n]` and braces.
#[test]
fn nested_and_multiline_arguments_keep_their_lines() {
  let r = crate_with(
    "pub fn make() -> u8 { 1 }\n\
     pub fn count() -> usize { 3 }\n\
     pub fn label() -> String { String::new() }\n\
     pub fn nested() -> String {\n\
     \x20   std::format!(\n\
     \x20       \"{:?} {n}\",\n\
     \x20       vec![make(); count()],\n\
     \x20       n = label()\n\
     \x20   )\n\
     }\n\
     pub fn braced() { println! { \"{}\", label() } }\n",
  );
  let make = ok(r.run(&["callers", "make", "."]));
  assert!(make.contains("src/lib.rs:7 "), "{make}");
  let label = ok(r.run(&["callers", "label", "."]));
  assert!(label.contains("src/lib.rs:8 "), "{label}");
  assert!(label.contains("src/lib.rs::braced"), "{label}");
}

/// A macro whose input need not be Rust expressions stays a call to the
/// macro alone.
#[test]
fn other_macros_are_not_read_as_expressions() {
  let r = crate_with(
    "macro_rules! keep { ($e:expr) => { stringify!($e) } }\n\
     pub fn make() -> u8 { 1 }\n\
     pub fn names() -> (&'static str, &'static str) { (stringify!(make()), keep!(make())) }\n",
  );
  let make = ok(r.run(&["callers", "make", "."]));
  assert!(make.contains("# 0 caller(s)"), "{make}");
}
