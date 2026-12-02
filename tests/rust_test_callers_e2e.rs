//! A Rust unit test is test code though its file's path does not say so
//! (#186): `--tests` and `--exclude-tests` count a caller inside a
//! `#[cfg(test)]` module, a `#[test]` function, and a file its parent loads
//! with `#[cfg(test)] mod name;`.

mod common;

use common::{stderr, stdout, Repo};
use std::process::Output;

fn ok(out: Output) -> String {
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  stdout(&out)
}

/// The issue's crate, with a helper beside each test and a production
/// module that is only named like a test.
fn crate_with_unit_tests() -> Repo {
  let r = Repo::new();
  r.write(
    "Cargo.toml",
    "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
  );
  r.write(
    "src/lib.rs",
    "pub mod engine;\npub mod testing;\n#[cfg(test)]\nmod tests;\n#[cfg(test)]\nmod testkit;\n\n\
     pub fn process(x: i32) -> i32 { engine::compute(x) }\n\
     pub fn test() -> i32 { engine::compute(7) }\n\n\
     #[cfg(test)]\nmod inline_tests {\n    use super::*;\n\n    #[test]\n    fn inline_calls_compute() { engine::compute(1); }\n\n\
     \x20   fn inline_helper() -> i32 { engine::compute(2) }\n}\n",
  );
  r.write("src/engine.rs", "pub fn compute(x: i32) -> i32 { x + 1 }\n");
  r.write(
    "src/tests.rs",
    "use super::engine;\n\n#[test]\nfn tests_rs_calls_compute() { engine::compute(5); }\n\n\
     fn tests_rs_helper() -> i32 { engine::compute(6) }\n",
  );
  // Declared by a test module file, so test code one level further down.
  r.write("src/testkit.rs", "mod fixtures;\n");
  r.write(
    "src/testkit/fixtures.rs",
    "use crate::engine;\npub fn fixture() -> i32 { engine::compute(8) }\n",
  );
  // A production module whose name merely starts with `test`.
  r.write(
    "src/testing.rs",
    "use crate::engine;\npub fn harness() -> i32 { engine::compute(9) }\n",
  );
  r
}

const TESTS: [&str; 5] = [
  "src/lib.rs::inline_tests::inline_calls_compute",
  "src/lib.rs::inline_tests::inline_helper",
  "src/tests.rs::tests_rs_calls_compute",
  "src/tests.rs::tests_rs_helper",
  "src/testkit/fixtures.rs::fixture",
];
const PRODUCTION: [&str; 3] = [
  "src/lib.rs::process",
  "src/lib.rs::test",
  "src/testing.rs::harness",
];

#[test]
fn callers_tell_rust_unit_tests_from_production() {
  let r = crate_with_unit_tests();
  let tests = ok(r.run(&["callers", "compute", ".", "--tests"]));
  assert!(tests.contains("# 5 caller(s)"), "{tests}");
  for caller in TESTS {
    assert!(tests.contains(caller), "{caller}: {tests}");
  }
  let production = ok(r.run(&["callers", "compute", ".", "--exclude-tests"]));
  assert!(production.contains("# 3 caller(s)"), "{production}");
  for caller in PRODUCTION {
    assert!(production.contains(caller), "{caller}: {production}");
  }
  // Production callers come first in the plain answer too, so a capped
  // display keeps them.
  let capped = ok(r.run(&["callers", "compute", ".", "--limit", "3"]));
  for caller in PRODUCTION {
    assert!(capped.contains(caller), "{caller}: {capped}");
  }
}

#[test]
fn impact_lists_rust_unit_tests_as_affected() {
  let r = crate_with_unit_tests();
  let report = ok(r.run(&["impact", "compute", ".", "--mode", "tests"]));
  assert!(report.contains("affected tests (5)"), "{report}");
  let production = ok(r.run(&[
    "impact",
    "compute",
    ".",
    "--mode",
    "dependents",
    "--exclude-tests",
  ]));
  assert!(production.contains("called by (3)"), "{production}");
  // The file loaded only under test is a test file in the file-level
  // section as well; `lib.rs` holds production code, so it stays.
  assert!(!production.contains("src/tests.rs"), "{production}");
  assert!(production.contains("src/lib.rs"), "{production}");
}

#[test]
fn reverse_deps_counts_a_test_module_file_as_a_test_file() {
  let r = crate_with_unit_tests();
  let tests = ok(r.run(&["reverse-deps", "src/engine.rs", "--tests"]));
  assert!(tests.contains("src/tests.rs"), "{tests}");
  assert!(!tests.contains("src/lib.rs"), "{tests}");
  let production = ok(r.run(&["reverse-deps", "src/engine.rs", "--exclude-tests"]));
  assert!(production.contains("src/lib.rs"), "{production}");
  assert!(!production.contains("src/tests.rs"), "{production}");
}

/// A module declared in `mod.rs` or `<dir>.rs` lives one directory down, and
/// `#[cfg(not(test))]` builds outside tests.
#[test]
fn a_test_module_file_is_found_from_mod_rs_and_dir_rs() {
  let r = Repo::new();
  r.write(
    "src/lib.rs",
    "pub mod engine;\npub mod a;\npub mod b;\n#[cfg(not(test))]\nmod real;\n",
  );
  r.write("src/engine.rs", "pub fn compute(x: i32) -> i32 { x + 1 }\n");
  r.write("src/a/mod.rs", "#[cfg(test)]\nmod checks;\n");
  r.write(
    "src/a/checks.rs",
    "use crate::engine;\npub fn from_mod_rs() -> i32 { engine::compute(1) }\n",
  );
  r.write("src/b.rs", "#[cfg(test)]\nmod checks;\n");
  r.write(
    "src/b/checks.rs",
    "use crate::engine;\npub fn from_dir_rs() -> i32 { engine::compute(2) }\n",
  );
  r.write(
    "src/real.rs",
    "use crate::engine;\npub fn not_a_test() -> i32 { engine::compute(3) }\n",
  );
  let tests = ok(r.run(&["callers", "compute", ".", "--tests"]));
  assert!(tests.contains("# 2 caller(s)"), "{tests}");
  assert!(tests.contains("src/a/checks.rs::from_mod_rs"), "{tests}");
  assert!(tests.contains("src/b/checks.rs::from_dir_rs"), "{tests}");
}

/// A file an inline test module declares is test code, and a file the
/// library loads stays production though a test module declares it too.
#[test]
fn a_module_file_follows_every_declaration_that_loads_it() {
  let r = Repo::new();
  r.write(
    "src/lib.rs",
    "pub mod engine;\npub mod shared;\n#[cfg(test)]\nmod checks {\n    mod fixtures;\n}\n",
  );
  r.write("src/main.rs", "#[cfg(test)]\nmod shared;\nfn main() {}\n");
  r.write("src/engine.rs", "pub fn compute(x: i32) -> i32 { x + 1 }\n");
  r.write(
    "src/checks/fixtures.rs",
    "use crate::engine;\npub fn fixture() -> i32 { engine::compute(1) }\n",
  );
  r.write(
    "src/shared.rs",
    "use crate::engine;\npub fn helper() -> i32 { engine::compute(2) }\n",
  );
  let tests = ok(r.run(&["callers", "compute", ".", "--tests"]));
  assert!(tests.contains("# 1 caller(s)"), "{tests}");
  assert!(tests.contains("src/checks/fixtures.rs::fixture"), "{tests}");
  let production = ok(r.run(&["callers", "compute", ".", "--exclude-tests"]));
  assert!(production.contains("src/shared.rs::helper"), "{production}");
}

/// The other places a Rust test hides: the methods of a `#[cfg(test)] impl`
/// (merged into their type), a file loaded as `mod test;`, and a module file
/// named `lib.rs` that a test module loads. A type named `tests` is no module.
#[test]
fn test_impls_test_modules_and_lib_named_modules() {
  let r = Repo::new();
  r.write(
    "src/lib.rs",
    "pub mod engine;\npub mod feature;\nmod test;\n\n\
     pub struct Worker;\nimpl Worker {\n    pub fn run(&self) -> i32 { engine::compute(1) }\n}\n\
     #[cfg(test)]\nimpl Worker {\n    fn exercise(&self) -> i32 { engine::compute(2) }\n}\n\
     #[allow(non_camel_case_types)]\npub struct tests;\n\
     impl tests {\n    pub fn serve(&self) -> i32 { engine::compute(3) }\n}\n",
  );
  r.write("src/engine.rs", "pub fn compute(x: i32) -> i32 { x + 1 }\n");
  r.write(
    "src/test.rs",
    "use crate::engine;\npub fn in_test_rs() -> i32 { engine::compute(4) }\n",
  );
  r.write("src/feature.rs", "#[cfg(test)]\nmod lib;\n");
  // The binary loading the library's root as a test module leaves the
  // library what it is.
  r.write("src/main.rs", "#[cfg(test)]\nmod lib;\nfn main() {}\n");
  r.write(
    "src/feature/lib.rs",
    "use crate::engine;\npub fn in_lib_named_module() -> i32 { engine::compute(5) }\n",
  );
  let tests = ok(r.run(&["callers", "compute", ".", "--tests"]));
  assert!(tests.contains("# 3 caller(s)"), "{tests}");
  for caller in [
    "src/lib.rs::Worker::exercise",
    "src/test.rs::in_test_rs",
    "src/feature/lib.rs::in_lib_named_module",
  ] {
    assert!(tests.contains(caller), "{caller}: {tests}");
  }
  let production = ok(r.run(&["callers", "compute", ".", "--exclude-tests"]));
  assert!(production.contains("# 2 caller(s)"), "{production}");
  assert!(
    production.contains("src/lib.rs::Worker::run"),
    "{production}"
  );
  assert!(
    production.contains("src/lib.rs::tests::serve"),
    "{production}"
  );
  // The test-only method shows its mark; the type keeps none.
  let map = ok(r.run(&["map", "src/lib.rs"]));
  assert!(map.contains("#[cfg(test)]"), "{map}");
}

/// Two definitions under `#[cfg(test)]` and `#[cfg(not(test))]` share one
/// name in the graph, which stays production; and an inline `mod checks {}`
/// loads no file, so it does not make `src/checks.rs` production.
#[test]
fn a_production_twin_and_an_inline_module_do_not_count() {
  let r = Repo::new();
  r.write(
    "src/lib.rs",
    "pub mod engine;\n#[cfg(test)]\nmod checks;\n\n\
     #[cfg(not(test))]\npub fn now() -> i32 { engine::compute(1) }\n\
     #[cfg(test)]\npub fn now() -> i32 { engine::compute(2) }\n\n\
     pub struct Worker;\n#[cfg(not(test))]\nimpl Worker {\n    pub fn run(&self) -> i32 { engine::compute(3) }\n}\n\
     #[cfg(test)]\nimpl Worker {\n    pub fn run(&self) -> i32 { engine::compute(4) }\n}\n",
  );
  r.write(
    "src/main.rs",
    "mod checks {\n    pub fn local() {}\n}\nfn main() {}\n",
  );
  r.write("src/engine.rs", "pub fn compute(x: i32) -> i32 { x + 1 }\n");
  r.write(
    "src/checks.rs",
    "use crate::engine;\npub fn helper() -> i32 { engine::compute(5) }\n",
  );
  let production = ok(r.run(&["callers", "compute", ".", "--exclude-tests"]));
  for caller in ["src/lib.rs::now", "src/lib.rs::Worker::run"] {
    assert!(production.contains(caller), "{caller}: {production}");
  }
  assert!(
    !production.contains("src/checks.rs::helper"),
    "{production}"
  );
  let tests = ok(r.run(&["callers", "compute", ".", "--tests"]));
  assert!(tests.contains("src/checks.rs::helper"), "{tests}");
}

/// An edit that adds `#[cfg(test)]`, or takes it away, reaches a cached
/// graph through the incremental update, as it does a fresh build.
#[test]
fn a_cfg_test_edit_updates_a_cached_graph() {
  let r = Repo::new();
  r.write("src/lib.rs", "mod checks;\npub fn compute() -> i32 { 1 }\n");
  r.write(
    "src/checks.rs",
    "pub fn check() -> i32 { crate::compute() }\n",
  );
  let before = ok(r.run(&["callers", "compute", ".", "--exclude-tests"]));
  assert!(before.contains("src/checks.rs::check"), "{before}");

  r.write(
    "src/lib.rs",
    "#[cfg(test)]\nmod checks;\npub fn compute() -> i32 { 1 }\n",
  );
  let after = ok(r.run(&["callers", "compute", ".", "--exclude-tests"]));
  assert!(after.contains("# 0 caller(s)"), "{after}");
  let tests = ok(r.run(&["callers", "compute", ".", "--tests"]));
  assert!(tests.contains("src/checks.rs::check"), "{tests}");

  // Taken away again: the module builds outside tests.
  r.write(
    "src/lib.rs",
    "pub mod checks;\npub fn compute() -> i32 { 1 }\n",
  );
  let restored = ok(r.run(&["callers", "compute", ".", "--exclude-tests"]));
  assert!(restored.contains("src/checks.rs::check"), "{restored}");
}
