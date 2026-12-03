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

#[test]
fn a_use_of_a_module_does_not_replace_a_function_of_its_name() {
  // `{self}` binds the module `resolve`, which Rust keeps apart from the
  // function `resolve` the line before imports: `resolve()` calls the
  // function.
  let r = Repo::new();
  r.write(
    "Cargo.toml",
    "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
  );
  r.write(
    "src/lib.rs",
    "mod f;\nmod m;\n\
     use crate::f::resolve;\n\
     use crate::m::resolve::{self};\n\
     pub fn go() { resolve(); }\n",
  );
  r.write("src/m/mod.rs", "pub mod resolve;\n");
  r.write("src/m/resolve.rs", "pub fn resolve() {}\n");
  r.write("src/f.rs", "pub fn resolve() {}\n");

  let out = r.run(&["callees", "go", "."]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  let callees = stdout(&out);
  assert!(callees.contains("src/f.rs::resolve  (Exact)"), "{callees}");
  assert!(!callees.contains("src/m/resolve.rs::resolve"), "{callees}");
}
