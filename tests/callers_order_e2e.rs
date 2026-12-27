//! A capped `callers` or `impact` keeps the production callers, not whichever
//! files sort first (#191): with `__tests__/` ahead of `src/`, `--limit 3`
//! showed three tests and read as if nothing else called the symbol.

mod common;

use common::{stderr, stdout, Repo};
use std::process::Output;

fn ok(out: Output) -> String {
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  stdout(&out)
}

fn project() -> Repo {
  let r = Repo::new();
  r.write(
    "src/compute.ts",
    "export function compute(x: number): number {\n  return x + 1;\n}\n",
  );
  r.write(
    "src/prod.ts",
    "import { compute } from \"./compute\";\n\nexport function billing(): number {\n  return compute(1);\n}\n\n\
     export function shipping(): number {\n  return compute(2);\n}\n",
  );
  r.write(
    "__tests__/compute.test.ts",
    "import { compute } from \"../src/compute\";\n\nexport function testOne() { return compute(10); }\n\
     export function testTwo() { return compute(11); }\nexport function testThree() { return compute(12); }\n",
  );
  r
}

#[test]
fn a_capped_callers_list_keeps_the_production_callers() {
  let r = project();
  let out = ok(r.run(&["callers", "compute", "--limit", "3"]));
  assert!(out.contains("# 5 caller(s)"), "{out}");
  assert!(
    out.contains("src/prod.ts::billing") && out.contains("src/prod.ts::shipping"),
    "{out}"
  );
  assert_eq!(
    out.matches("__tests__/compute.test.ts::").count(),
    1,
    "{out}"
  );
}

#[test]
fn a_capped_impact_keeps_the_production_callers() {
  let r = project();
  let out = ok(r.run(&["impact", "compute", "--limit", "3"]));
  let called_by = out
    .split("← called by")
    .nth(1)
    .and_then(|rest| rest.split("\n\n").next())
    .unwrap_or_else(|| panic!("no called-by section: {out}"));
  assert!(
    called_by.contains("function billing") && called_by.contains("function shipping"),
    "{called_by}"
  );
  // Three rows: both production callers and the first test, not fewer.
  assert_eq!(called_by.matches("→ function").count(), 3, "{called_by}");
  assert!(called_by.contains("function testOne"), "{called_by}");
  // The tests are still all in their own section.
  let tests = out.split("affected tests").nth(1).unwrap_or("");
  for t in ["testOne", "testTwo", "testThree"] {
    assert!(tests.contains(t), "{t}: {out}");
  }
}

/// Every section of `callers <Type>` shares the budget, and production rows
/// get it first across all of them: a test calling `Base()`, listed in the
/// first section, does not take the only slot from a production subclass
/// listed under implementations after it.
#[test]
fn a_test_caller_does_not_crowd_out_a_production_implementation() {
  let r = Repo::new();
  r.write("src/base.py", "class Base:\n    pass\n");
  r.write(
    "src/impl.py",
    "from base import Base\n\n\nclass Impl(Base):\n    pass\n",
  );
  r.write(
    "tests/test_base.py",
    "from base import Base\n\n\ndef test_make():\n    return Base()\n",
  );
  let all = ok(r.run(&["callers", "Base"]));
  assert!(
    all.contains("test_make") && all.contains("class Impl"),
    "{all}"
  );
  let capped = ok(r.run(&["callers", "Base", "--limit", "1"]));
  assert!(capped.contains("class Impl"), "{capped}");
  assert!(!capped.contains("test_make"), "{capped}");
}

/// Minified JavaScript puts several callers on one line. The rows come from a
/// hash map, so a caller's two rows are deduplicated only if the sort keeps
/// them together (#303).
#[test]
fn a_type_with_several_callers_on_one_line_answers_the_same_every_time() {
  let r = Repo::new();
  r.write(
    "app.js",
    "class Foo{static make(){return new Foo()}}function a(){new Foo();Foo.make()}function b(){new Foo()}\n",
  );
  let first = ok(r.run(&["callers", "Foo"]));
  assert!(first.contains("## 3 construction(s)"), "{first}");
  let kept = first
    .lines()
    .find(|l| l.contains("app.js::a "))
    .unwrap_or_else(|| panic!("no row for a: {first}"));
  assert!(kept.contains("(Exact)"), "{first}");
  for _ in 0..30 {
    assert_eq!(ok(r.run(&["callers", "Foo"])), first);
  }
}
