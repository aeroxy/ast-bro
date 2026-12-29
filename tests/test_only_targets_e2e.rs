//! A call from production code does not bind by name to a function only a
//! test file declares (#177): test code is not part of the program the
//! production code runs in. Tests keep their edges either way.

mod common;

use common::{stderr, stdout, Repo};
use std::process::Output;

fn ok(out: Output) -> String {
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  stdout(&out)
}

#[test]
fn a_production_call_does_not_reach_a_test_helper() {
  let r = Repo::new();
  r.write(
    "tests/helpers.php",
    "<?php\nfunction make_user() { return ['name' => 'test']; }\n",
  );
  r.write(
    "src/signup.php",
    "<?php\nfunction signup() { return make_user(); }\nfunction greet() { return 'hi'; }\n",
  );
  r.write(
    "tests/signup_test.php",
    "<?php\nfunction test_signup() { make_user(); return greet(); }\n",
  );
  r.write("test/support.rb", "def build_user\n  1\nend\n");
  r.write("lib/register.rb", "def register\n  build_user()\nend\n");

  let signup = ok(r.run(&["callees", "signup", "."]));
  assert!(signup.contains("[unresolved] make_user"), "{signup}");
  let register = ok(r.run(&["callees", "register", "."]));
  assert!(register.contains("[unresolved] build_user"), "{register}");

  // The test still calls its helper, and production code.
  let helper = ok(r.run(&["callers", "make_user", "."]));
  assert!(helper.contains("# 1 caller(s)"), "{helper}");
  assert!(
    helper.contains("tests/signup_test.php::test_signup"),
    "{helper}"
  );
  let greet = ok(r.run(&["callers", "greet", "."]));
  assert!(
    greet.contains("tests/signup_test.php::test_signup"),
    "{greet}"
  );
}

/// The incremental update applies the same rule: once the production
/// definition is gone, the call does not move to the test helper.
#[test]
fn an_update_does_not_move_a_call_to_a_test_helper() {
  let r = Repo::new();
  r.write(
    "tests/helpers.php",
    "<?php\nfunction make_user() { return ['name' => 'test']; }\n",
  );
  r.write(
    "src/user.php",
    "<?php\nfunction make_user() { return ['name' => 'real']; }\n",
  );
  r.write(
    "src/signup.php",
    "<?php\nfunction signup() { return make_user(); }\n",
  );
  let before = ok(r.run(&["callees", "signup", "."]));
  assert!(before.contains("src/user.php::make_user"), "{before}");

  std::fs::remove_file(r.path().join("src/user.php")).unwrap();
  let after = ok(r.run(&["callees", "signup", "."]));
  assert!(after.contains("[unresolved] make_user"), "{after}");
  assert!(!after.contains("tests/helpers.php"), "{after}");
}

/// A Rust test is test code by its marks, not its path: one inside
/// `src/lib.rs` still reaches a helper under `fixtures/`, and production
/// code in another file does not reach a helper only a `#[cfg(test)] mod`
/// file defines.
#[test]
fn rust_tests_are_judged_by_their_marks() {
  let r = Repo::new();
  r.write(
    "src/lib.rs",
    "pub mod app;\n#[cfg(test)]\nmod fixtures;\n#[cfg(test)]\nmod support;\n\
     #[cfg(test)]\nmod tests {\n    #[test]\n    fn t() { helper(); }\n}\n",
  );
  r.write("src/fixtures/mod.rs", "pub fn helper() {}\n");
  r.write("src/support.rs", "pub fn shared() -> i32 { 1 }\n");
  r.write("src/app.rs", "pub fn run() -> i32 { shared() }\n");
  let helper = ok(r.run(&["callers", "helper", "."]));
  assert!(helper.contains("src/lib.rs::tests::t"), "{helper}");
  let run = ok(r.run(&["callees", "run", "."]));
  assert!(run.contains("[unresolved] shared"), "{run}");
}

/// A module that turns test-only through an edit to its parent alone loses
/// its production callers on the incremental update, as on a cold build.
#[test]
fn a_module_turned_test_only_loses_its_production_callers_on_update() {
  let r = Repo::new();
  r.write("src/lib.rs", "pub mod app;\nmod support;\n");
  r.write("src/support.rs", "pub fn shared() -> i32 { 1 }\n");
  r.write("src/app.rs", "pub fn run() -> i32 { shared() }\n");
  let before = ok(r.run(&["callees", "run", "."]));
  assert!(before.contains("src/support.rs::shared"), "{before}");

  r.write("src/lib.rs", "pub mod app;\n#[cfg(test)]\nmod support;\n");
  let after = ok(r.run(&["callees", "run", "."]));
  assert!(after.contains("[unresolved] shared"), "{after}");
}

/// A test file and a source file of one name are judged apart, each by its
/// whole path.
#[test]
fn a_test_file_does_not_mark_its_namesake() {
  let r = Repo::new();
  r.write("src/util.py", "def make_thing():\n    pass\n");
  r.write("tests/util.py", "def make_thing():\n    pass\n");
  r.write("main.py", "def go():\n    make_thing()\n");
  let out = ok(r.run(&["callees", "go", "."])).replace('\\', "/");
  assert!(out.contains("src/util.py::make_thing  (Exact)"), "{out}");
}
