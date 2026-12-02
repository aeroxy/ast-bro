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
