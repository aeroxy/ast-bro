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

/// A value named like a module that `{self}` binds is still a value: Rust
/// looks up `config.load()` apart from modules, so the parameter's type
/// decides, not the module `config`.
#[test]
fn a_value_named_like_a_self_bound_module_keeps_its_type() {
  let r = Repo::new();
  r.write(
    "Cargo.toml",
    "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
  );
  r.write(
    "src/lib.rs",
    "pub mod config;\npub mod other;\npub mod user;\n",
  );
  r.write(
    "src/config.rs",
    "pub struct Config;\nimpl Config {\n    pub fn load(&self) {}\n}\n",
  );
  r.write("src/other.rs", "pub fn load() {}\n");
  r.write(
    "src/user.rs",
    "use crate::config::{self, Config};\n\
     pub fn param(config: &Config) {\n    config.load();\n}\n",
  );

  let out = r.run(&["callees", "param", "."]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  let callees = stdout(&out);
  assert!(
    callees.contains("src/config.rs::Config::load  (Exact)"),
    "{callees}"
  );
}

/// A bare call is in Rust's value namespace, so a binding of a whole
/// module (`use crate::resolve::{self};`) does not answer `resolve()`:
/// the glob `use crate::f::*;` may bring the function in.
#[test]
fn a_lone_self_binding_does_not_answer_a_bare_call() {
  let r = Repo::new();
  r.write(
    "Cargo.toml",
    "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
  );
  r.write(
    "src/lib.rs",
    "pub mod f;\npub mod resolve;\npub mod user;\n",
  );
  r.write("src/f.rs", "pub fn resolve() {}\n");
  r.write("src/resolve.rs", "pub fn resolve() {}\npub fn run() {}\n");
  r.write(
    "src/user.rs",
    "use crate::f::*;\nuse crate::resolve::{self};\n\
     pub fn bare_call() {\n    resolve();\n}\n\
     pub fn through() {\n    resolve::run();\n}\n",
  );

  let out = r.run(&["callees", "bare_call", "."]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  let callees = stdout(&out);
  assert!(
    !callees.contains("src/resolve.rs::resolve  (Exact)"),
    "{callees}"
  );
  let out = r.run(&["callees", "through", "."]);
  let callees = stdout(&out);
  assert!(
    callees.contains("src/resolve.rs::run  (Exact)"),
    "{callees}"
  );
}
