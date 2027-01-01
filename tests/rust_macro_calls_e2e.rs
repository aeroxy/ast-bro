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
  assert!(label.contains("lib.rs:3 "), "{label}");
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
  assert!(make.contains("lib.rs:7 "), "{make}");
  let label = ok(r.run(&["callers", "label", "."]));
  assert!(label.contains("lib.rs:8 "), "{label}");
  assert!(label.contains("src/lib.rs::braced"), "{label}");
}

/// A macro whose input need not be Rust expressions stays a call to the
/// macro alone: `stringify!`, a project's own macro, and a project macro that
/// takes a standard name, whether the file defines it or a path names it.
/// `std::format!` is still the standard one, though the file defines a
/// `format!` of its own.
#[test]
fn other_macros_are_not_read_as_expressions() {
  let r = crate_with(
    "macro_rules! keep { ($e:expr) => { stringify!($e) } }\n\
     macro_rules! println { ($e:expr) => { stringify!($e) } }\n\
     pub fn make() -> u8 { 1 }\n\
     pub fn label() -> String { String::new() }\n\
     pub fn names() -> [&'static str; 4] {\n\
     \x20   [stringify!(make()), keep!(make()), println!(make()), other::format!(make())]\n\
     }\n\
     pub fn real() -> String { std::format!(\"{}\", label()) }\n\
     macro_rules! format { ($e:expr) => { stringify!($e) } }\n",
  );
  let make = ok(r.run(&["callers", "make", "."]));
  assert!(make.contains("# 0 caller(s)"), "{make}");
  let label = ok(r.run(&["callers", "label", "."]));
  assert!(label.contains("src/lib.rs::real"), "{label}");
}

/// `matches!` reads its first argument, an expression, and not the pattern
/// after it, where a struct pattern is no construction.
#[test]
fn matches_reads_its_scrutinee_alone() {
  let r = crate_with(
    "pub struct Shape { pub sides: u8 }\n\
     pub fn current() -> Option<Shape> { None }\n\
     pub fn is_shape() -> bool { matches!(current(), Some(Shape { .. })) }\n\
     pub fn pick<A, B>(s: Option<Shape>) -> Option<Shape> { s }\n\
     pub fn picked() -> bool { matches!(pick::<u8, u16>(current()), Some(s) if s.sides > 2) }\n\
     pub fn bracketed() -> bool { matches![current(), Some(Shape { sides: 3 })] }\n\
     pub fn commented() -> bool { matches!(/* why */ current(), Some(_)) }\n",
  );
  let current = ok(r.run(&["callers", "current", "."]));
  assert!(current.contains("src/lib.rs::is_shape"), "{current}");
  // A turbofish's comma does not end the scrutinee, nor does a guard, and
  // brackets or a comment before it change nothing.
  for caller in ["picked", "bracketed", "commented"] {
    assert!(
      current.contains(&format!("src/lib.rs::{caller}")),
      "{caller}: {current}"
    );
  }
  let shape = ok(r.run(&["callers", "Shape", "."]));
  assert!(
    !shape.contains("is_shape") && !shape.contains("bracketed"),
    "{shape}"
  );
}

/// Half-typed arguments can end in any character (#353).
#[test]
fn arguments_without_an_end_are_read_as_far_as_they_go() {
  let r = Repo::new();
  r.write(
    "a.rs",
    "pub fn good() -> bool { true }\nfn g() { assert!(good()); }\n",
  );
  for (file, text) in [
    ("b.rs", "fn f() { matches![é }\n"),
    ("c.rs", "fn f() { println!{\"{}\", 漢 }\n"),
  ] {
    r.write(file, text);
  }
  let out = r.run(&["map", "."]);
  assert!(out.status.success(), "{}", stderr(&out));
  assert!(stdout(&out).contains("b.rs"), "{}", stdout(&out));
  let out = r.run(&["callers", "good", "."]);
  assert!(stdout(&out).contains("a.rs::g"), "{}", stderr(&out));
}
