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
  // The tests are still all in their own section.
  let tests = out.split("affected tests").nth(1).unwrap_or("");
  for t in ["testOne", "testTwo", "testThree"] {
    assert!(tests.contains(t), "{t}: {out}");
  }
}
