//! A grouped Rust `use a::b::{x}` binds `x` and nothing else (#136). The
//! path was expanded as a name of its own, so the line also bound `b`, to
//! the module `a::b::a::b`, and that binding replaced a real import of `b`
//! earlier in the file.

mod common;

use common::{stderr, stdout, Repo};

#[test]
fn a_grouped_use_does_not_import_its_path() {
  let r = Repo::new();
  r.write(
    "Cargo.toml",
    "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
  );
  r.write(
    "src/lib.rs",
    "mod other;\nmod resolve;\n\
     use crate::other::resolve;\n\
     use crate::resolve::{helper};\n\
     pub fn go() { resolve(); helper(); }\n",
  );
  r.write(
    "src/resolve.rs",
    "pub fn resolve() {}\npub fn helper() {}\n",
  );
  r.write("src/other.rs", "pub fn resolve() {}\n");

  let out = r.run(&["callees", "go", "."]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  let callees = stdout(&out);
  // `resolve` is the function `use crate::other::resolve;` imports.
  assert!(
    callees.contains("src/other.rs::resolve  (Exact)"),
    "{callees}"
  );
  assert!(!callees.contains("src/resolve.rs::resolve"), "{callees}");
  assert!(
    callees.contains("src/resolve.rs::helper  (Exact)"),
    "{callees}"
  );
}
