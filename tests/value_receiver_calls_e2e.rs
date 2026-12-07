//! A method call on a value reaches a method of the value's type, where the
//! syntax gives the type, and no project method of another type (#277).
//! `names.is_empty()` with `names: Vec<String>` is not a call to the
//! project's `Delta::is_empty`. Where the syntax gives no type, a builtin
//! method name (`is_empty`, `count`, `includes`) on a value stays
//! `Ambiguous` instead of `Inferred` by name.

mod common;

use common::{stderr, stdout, Repo};

fn callees(r: &Repo, symbol: &str) -> String {
  let out = r.run(&["callees", symbol, "."]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  stdout(&out)
}

fn callers(r: &Repo, symbol: &str) -> String {
  let out = r.run(&["callers", symbol, "."]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  stdout(&out)
}

/// The confidence of the callee line of `out` that names `target`.
fn edge<'a>(out: &'a str, target: &str) -> Option<&'a str> {
  out
    .lines()
    .find(|l| l.contains(target))
    .and_then(|l| l.rsplit_once('(').map(|(_, c)| c.trim_end_matches(')')))
}

const CARGO: &str = "[package]\nname = \"x\"\nversion = \"0.1.0\"\n";

// ---------- The three repros of the issue ----------

#[test]
fn a_rust_vec_receiver_does_not_reach_a_project_method() {
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write("src/lib.rs", "mod delta;\nmod user;\n");
  r.write(
    "src/delta.rs",
    "pub struct Delta;\n\nimpl Delta {\n    pub fn is_empty(&self) -> bool {\n        true\n    }\n}\n",
  );
  r.write(
    "src/user.rs",
    "use crate::delta::Delta;\n\npub fn count(names: Vec<String>, _d: Delta) -> usize {\n    if names.is_empty() {\n        0\n    } else {\n        names.len()\n    }\n}\n",
  );
  let out = callees(&r, "count");
  assert!(!out.contains("Delta::is_empty"), "{out}");
  let out = callers(&r, "Delta.is_empty");
  assert!(!out.contains("depth=1"), "{out}");
}

#[test]
fn a_python_value_of_unknown_type_does_not_reach_a_project_method_of_a_builtin_name() {
  let r = Repo::new();
  r.write(
    "palette.py",
    "class Palette:\n    def count(self, color):\n        return 0\n",
  );
  r.write(
    "views.py",
    "from palette import Palette\n\n\ndef tally(names, name):\n    return names.count(name)\n",
  );
  let out = callees(&r, "tally");
  assert!(!out.contains("Palette::count"), "{out}");
}

#[test]
fn a_typescript_array_receiver_does_not_reach_a_project_method() {
  let r = Repo::new();
  r.write(
    "tags.ts",
    "export class Tags {\n  includes(tag: string): boolean {\n    return false;\n  }\n}\n",
  );
  r.write(
    "main.ts",
    "import { Tags } from \"./tags\";\n\nexport function has(names: string[], name: string, _t: Tags): boolean {\n  return names.includes(name);\n}\n",
  );
  let out = callees(&r, "has");
  assert!(!out.contains("Tags::includes"), "{out}");
}

// ---------- Rust ----------

/// Two project types with a `size` method, and a `get` helper on one.
fn rust_project(r: &Repo, user: &str) {
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub mod boxx;\npub mod other;\npub mod user;\n",
  );
  r.write(
    "src/boxx.rs",
    "pub struct Boxx;\nimpl Boxx {\n    pub fn size(&self) -> usize { 0 }\n    pub fn get(&self) -> usize { 0 }\n    pub fn weigh(&self) -> usize { 0 }\n}\n",
  );
  r.write(
    "src/other.rs",
    "pub struct Other;\nimpl Other {\n    pub fn size(&self) -> usize { 1 }\n}\n",
  );
  r.write(
    "src/user.rs",
    &format!("use crate::boxx::Boxx;\nuse crate::other::Other;\n{user}"),
  );
}

#[test]
fn a_rust_receiver_of_unknown_type_keeps_a_project_name_and_holds_a_builtin_name() {
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write("src/lib.rs", "pub mod qn;\npub mod user;\n");
  r.write(
    "src/qn.rs",
    "pub struct Qn;\nimpl Qn {\n    pub fn name(&self) -> usize { 0 }\n    pub fn is_empty(&self) -> bool { true }\n}\n",
  );
  r.write(
    "src/user.rs",
    "use crate::qn::Qn;\n\
     pub fn names(qns: &[Qn]) -> usize { qns.iter().map(|qn| qn.name()).sum() }\n\
     pub fn empties(qns: &[Qn]) -> usize { qns.iter().filter(|qn| qn.is_empty()).count() }\n",
  );
  let out = callees(&r, "names");
  assert_eq!(edge(&out, "src/qn.rs::Qn::name"), Some("Inferred"), "{out}");
  let out = callees(&r, "empties");
  assert!(!out.contains("src/qn.rs::Qn::is_empty"), "{out}");
  assert_eq!(
    edge(&out, "[unresolved] is_empty"),
    Some("Ambiguous"),
    "{out}"
  );
}

#[test]
fn a_rust_box_or_generic_receiver_is_of_unknown_type() {
  let r = Repo::new();
  rust_project(
    &r,
    "pub fn on_box(b: Box<Boxx>) -> usize { b.get() }\n\
     pub fn on_generic<T: AsRef<Boxx>>(t: T) -> usize { t.size() }\n",
  );
  // `get` is a builtin name: held.
  let out = callees(&r, "on_box");
  assert!(!out.contains("src/boxx.rs::Boxx::get"), "{out}");
  // `size` is not: name-matched as before, two candidates.
  let out = callees(&r, "on_generic");
  assert_eq!(edge(&out, "[unresolved] size"), Some("Ambiguous"), "{out}");
}
