//! A generic Rust `impl` joins its type as a plain one does (#98). The
//! impl kept its generic arguments in the name it was matched by
//! (`impl_Box2<T>` against `Box2`), so it stayed a separate declaration:
//! `callers Box2.get` found nothing, and `implements Shape` listed
//! `impl_Sq<T>` instead of the struct.

mod common;

use common::{stderr, stdout, Repo};

fn ok(r: &Repo, args: &[&str]) -> String {
  let out = r.run(args);
  assert!(out.status.success(), "{args:?}: stderr: {}", stderr(&out));
  stdout(&out)
}

fn repo() -> Repo {
  let r = Repo::new();
  r.write(
    "Cargo.toml",
    "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
  );
  r.write(
    "src/lib.rs",
    "pub struct Box2<T> { v: T }\n\
     impl<T: Clone> Box2<T> {\n    pub fn get(&self) -> T { self.v.clone() }\n}\n\
     pub fn use_it(b: &Box2<i32>) -> i32 { b.get() }\n\n\
     pub trait Shape { fn area(&self) -> u32; }\n\
     pub struct Sq<T> { s: T }\n\
     impl<T> Shape for Sq<T> { fn area(&self) -> u32 { 1 } }\n\
     pub struct Plain;\n\
     impl Shape for Plain { fn area(&self) -> u32 { 2 } }\n",
  );
  r
}

#[test]
fn a_generic_impl_joins_its_type() {
  let r = repo();
  let map = ok(&r, &["map", "src/lib.rs"]);
  assert!(!map.contains("impl "), "{map}");
  let box2 = map.split("pub struct Box2<T>").nth(1).unwrap_or_default();
  let box2 = box2.split("\n\n").next().unwrap_or_default();
  assert!(box2.contains("pub fn get(&self) -> T"), "{map}");

  let callers = ok(&r, &["callers", "Box2.get", "."]);
  assert!(callers.contains("src/lib.rs::use_it"), "{callers}");
}

#[test]
fn a_generic_trait_impl_lifts_the_trait_into_the_type() {
  let r = repo();
  let implementors = ok(&r, &["implements", "Shape", "."]);
  assert!(implementors.contains("struct Sq"), "{implementors}");
  assert!(implementors.contains("struct Plain"), "{implementors}");
  assert!(!implementors.contains("impl_"), "{implementors}");
}
