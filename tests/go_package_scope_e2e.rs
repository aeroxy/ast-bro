//! A Go call without a receiver takes Go's scope (#171): the caller's own
//! package, then the packages it dot-imports, never another import. The
//! name-based passes kept the candidates the caller's imports reach, which
//! never include its own package's other files, so `Helper()` bound to an
//! imported package's `Helper` and the builtin `min` to another package's.
//! A name in lower case is its own package's alone.

mod common;

use common::{stderr, stdout, Repo};

fn ok(r: &Repo, args: &[&str]) -> String {
  let out = r.run(args);
  assert!(out.status.success(), "{args:?}: stderr: {}", stderr(&out));
  stdout(&out)
}

fn repo() -> Repo {
  let r = Repo::new();
  r.write("go.mod", "module example.com/shop\n\ngo 1.21\n");
  r.write(
    "util/util.go",
    "package util\n\nfunc Helper() int { return 1 }\n\n\
     func min(a, b int) int {\n\tif a < b {\n\t\treturn a\n\t}\n\treturn b\n}\n\n\
     type Buf struct{}\n\nfunc (b *Buf) flush() {}\n",
  );
  r.write(
    "app/a.go",
    "package app\n\nimport \"example.com/shop/util\"\n\n\
     func Run() int {\n\treturn Helper() + util.Helper() + min(1, 2)\n}\n",
  );
  r.write(
    "app/b.go",
    "package app\n\nfunc Helper() int { return 2 }\n",
  );
  r
}

#[test]
fn a_bare_call_finds_its_own_package_not_an_import() {
  let r = repo();
  // The external test package shares the directory, not the package.
  r.write(
    "app/ext_test.go",
    "package app_test\n\nimport \"testing\"\n\nfunc Helper() int { return 9 }\n\n\
     func TestRun(t *testing.T) { Helper() }\n",
  );
  let callees = ok(&r, &["callees", "Run", "."]);
  assert!(
    callees.contains("app/b.go::app::Helper  (Exact)"),
    "{callees}"
  );
  assert!(callees.contains("util/util.go::util::Helper"), "{callees}");
  // `min` here is the builtin.
  assert!(!callees.contains("util/util.go::util::min"), "{callees}");
  assert!(!callees.contains("app_test"), "{callees}");

  let callers = ok(&r, &["callers", "app/b.go:Helper", "."]);
  assert!(callers.contains("app/a.go::app::Run"), "{callers}");

  let callees = ok(&r, &["callees", "TestRun", "."]);
  assert!(
    callees.contains("app/ext_test.go::app_test::Helper  (Exact)"),
    "{callees}"
  );
}

#[test]
fn a_dot_import_is_searched_and_a_method_is_no_bare_call() {
  let r = repo();
  r.write(
    "dot/dot.go",
    "package dot\n\nfunc Dotted() int { return 4 }\n",
  );
  r.write(
    "app/c.go",
    "package app\n\nimport . \"example.com/shop/dot\"\n\n\
     type S struct{}\n\nfunc (s S) Meth() int { return 5 }\n\n\
     func Other() int {\n\treturn Dotted() + Meth()\n}\n",
  );
  let callees = ok(&r, &["callees", "Other", "."]);
  assert!(
    callees.contains("dot/dot.go::dot::Dotted  (Exact)"),
    "{callees}"
  );
  // Go calls a method through its receiver.
  assert!(!callees.contains("S::Meth"), "{callees}");
}

#[test]
fn a_dot_import_beside_an_alias_of_the_same_package_still_counts() {
  // The dep graph keeps one edge per target file, under the first name.
  let r = repo();
  r.write(
    "dot/dot.go",
    "package dot\n\nfunc Dotted() int { return 4 }\n",
  );
  r.write(
    "app/d.go",
    "package app\n\nimport (\n\td \"example.com/shop/dot\"\n\t. \"example.com/shop/dot\"\n)\n\n\
     func Both() int {\n\treturn d.Dotted() + Dotted()\n}\n",
  );
  let callees = ok(&r, &["callees", "Both", "."]);
  assert!(
    callees.contains("dot/dot.go::dot::Dotted  (Exact)"),
    "{callees}"
  );
  assert!(!callees.contains("[unresolved]"), "{callees}");
}

#[test]
fn an_unexported_method_is_its_own_package_s() {
  let r = repo();
  r.write(
    "app/w.go",
    "package app\n\ntype W struct{}\n\nfunc (w *W) flush() {}\n",
  );
  r.write(
    "app/run.go",
    "package app\n\nimport \"example.com/shop/util\"\n\n\
     func Save(w *W) {\n\tutil.Helper()\n\tw.flush()\n}\n",
  );
  let callees = ok(&r, &["callees", "Save", "."]);
  // The imported package's `flush` is unexported, so `w.flush()` is not it.
  assert!(
    !callees.contains("util/util.go::util::Buf::flush"),
    "{callees}"
  );
}

/// A test file's `min` in the caller's own package: the production call is
/// the builtin, as `go build` leaves the test file out. A test calls it.
#[test]
fn a_production_call_does_not_reach_its_package_s_test_file() {
  let r = repo();
  r.write(
    "app/a_test.go",
    "package app\n\nimport \"testing\"\n\nfunc min(a, b int) int { return a }\n\n\
     func TestMin(t *testing.T) { min(1, 2) }\n",
  );
  let callees = ok(&r, &["callees", "Run", "."]);
  assert!(!callees.contains("app/a_test.go"), "{callees}");
  let callees = ok(&r, &["callees", "TestMin", "."]);
  assert!(
    callees.contains("app/a_test.go::app::min  (Exact)"),
    "{callees}"
  );
}
