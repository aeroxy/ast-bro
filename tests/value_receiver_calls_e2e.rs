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
fn a_rust_typed_receiver_reaches_its_type_s_method() {
  let r = Repo::new();
  rust_project(
    &r,
    "pub fn on_param(b: &Boxx) -> usize { b.size() }\n\
     pub fn on_other(o: &mut Other) -> usize { o.size() }\n\
     pub fn on_let() -> usize { let b: Boxx = Boxx; b.size() }\n\
     pub fn on_new() -> usize { let o = Other {}; o.size() }\n\
     pub fn on_helper(b: Boxx) -> usize { b.get() }\n\
     pub fn past_a_closure(b: &Boxx, mut v: Vec<u8>) -> usize {\n    v.sort_by(|b, c| b.cmp(c));\n    b.size()\n}\n",
  );
  let out = callees(&r, "on_param");
  assert_eq!(
    edge(&out, "src/boxx.rs::Boxx::size"),
    Some("Exact"),
    "{out}"
  );
  let out = callees(&r, "on_other");
  assert_eq!(
    edge(&out, "src/other.rs::Other::size"),
    Some("Exact"),
    "{out}"
  );
  let out = callees(&r, "on_let");
  assert_eq!(
    edge(&out, "src/boxx.rs::Boxx::size"),
    Some("Exact"),
    "{out}"
  );
  let out = callees(&r, "on_new");
  assert_eq!(
    edge(&out, "src/other.rs::Other::size"),
    Some("Exact"),
    "{out}"
  );
  // A project method of a builtin name, on a value of its type.
  let out = callees(&r, "on_helper");
  assert_eq!(edge(&out, "src/boxx.rs::Boxx::get"), Some("Exact"), "{out}");
  // A closure parameter of the same name binds in the closure only.
  let out = callees(&r, "past_a_closure");
  assert_eq!(
    edge(&out, "src/boxx.rs::Boxx::size"),
    Some("Exact"),
    "{out}"
  );
}

#[test]
fn a_rust_std_typed_receiver_reaches_no_project_method() {
  let r = Repo::new();
  rust_project(
    &r,
    "pub fn on_vec(xs: Vec<u8>) -> usize { xs.weigh() }\n\
     pub fn on_str(s: &str) -> usize { s.weigh() }\n",
  );
  for f in ["on_vec", "on_str"] {
    let out = callees(&r, f);
    assert!(!out.contains("::weigh"), "{f}: {out}");
  }
}

#[test]
fn rust_self_and_a_field_reach_the_type_s_method() {
  let r = Repo::new();
  rust_project(
    &r,
    "pub struct Holder {\n    pub b: Boxx,\n}\n\
     impl Holder {\n    pub fn via_field(&self) -> usize { self.b.size() }\n}\n\
     impl Other {\n    pub fn via_self(&self) -> usize { self.size() }\n}\n",
  );
  let out = callees(&r, "via_field");
  assert_eq!(
    edge(&out, "src/boxx.rs::Boxx::size"),
    Some("Exact"),
    "{out}"
  );
  let out = callees(&r, "via_self");
  assert_eq!(
    edge(&out, "src/other.rs::Other::size"),
    Some("Exact"),
    "{out}"
  );
}

#[test]
fn rust_paths_and_import_bindings_keep_resolving() {
  let r = Repo::new();
  rust_project(
    &r,
    "pub fn on_path() -> usize { Boxx.get() + crate::boxx::Boxx.size() }\n",
  );
  r.write(
    "src/lib.rs",
    "pub mod boxx;\npub mod other;\npub mod user;\npub mod opts;\npub mod inst;\n",
  );
  r.write(
    "src/opts.rs",
    "#[derive(Debug)]\npub struct InstallOpts;\nimpl Default for InstallOpts {\n    fn default() -> Self { InstallOpts }\n}\n",
  );
  r.write(
    "src/inst.rs",
    "use crate::opts::InstallOpts;\npub fn make() -> InstallOpts { InstallOpts::default() }\n",
  );
  let out = callees(&r, "make");
  assert!(out.contains("src/opts.rs::InstallOpts::default"), "{out}");
}

// ---------- Java, Kotlin, C# ----------

// ---------- C++, Go, PHP, Ruby ----------

// ---------- Guards: what the receiver's type does not rule out ----------

#[test]
fn a_rust_from_call_gives_its_type() {
  let r = Repo::new();
  rust_project(
    &r,
    "impl From<u8> for Other {\n    fn from(_: u8) -> Self { Other }\n}\n\
     pub fn on_from() -> usize { let o = Other::from(1u8); o.size() }\n",
  );
  let out = callees(&r, "on_from");
  assert_eq!(
    edge(&out, "src/other.rs::Other::size"),
    Some("Exact"),
    "{out}"
  );
}
