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
  // Windows prints `src\lib.rs:5`; the rows are looked up as `src/lib.rs:5`.
  stdout(&out).replace('\\', "/")
}

fn callers(r: &Repo, symbol: &str) -> String {
  let out = r.run(&["callers", symbol, "."]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  // Windows prints `src\lib.rs:5`; the rows are looked up as `src/lib.rs:5`.
  stdout(&out).replace('\\', "/")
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

// ---------- Python ----------

fn py_project(r: &Repo, user: &str) {
  r.write(
    "boxx.py",
    "class Boxx:\n    def size(self):\n        return 0\n\n    def get(self):\n        return 0\n\n    def weigh(self):\n        return 0\n",
  );
  r.write(
    "other.py",
    "class Other:\n    def size(self):\n        return 1\n",
  );
  r.write(
    "user.py",
    &format!("from boxx import Boxx\nfrom other import Other\n\n\n{user}"),
  );
}

#[test]
fn a_python_typed_receiver_reaches_its_type_s_method() {
  let r = Repo::new();
  py_project(
    &r,
    "def on_param(b: Boxx):\n    return b.size()\n\n\n\
     def on_ctor():\n    o = Other()\n    return o.size()\n\n\n\
     def on_list(xs: list):\n    return xs.weigh()\n\n\n\
     def on_helper(b: Boxx):\n    return b.get()\n",
  );
  let out = callees(&r, "on_param");
  assert_eq!(edge(&out, "boxx.py::Boxx::size"), Some("Exact"), "{out}");
  let out = callees(&r, "on_ctor");
  assert_eq!(edge(&out, "other.py::Other::size"), Some("Exact"), "{out}");
  let out = callees(&r, "on_list");
  assert!(!out.contains("::weigh"), "{out}");
  let out = callees(&r, "on_helper");
  assert_eq!(edge(&out, "boxx.py::Boxx::get"), Some("Exact"), "{out}");
}

#[test]
fn python_self_reaches_an_inherited_method() {
  let r = Repo::new();
  py_project(
    &r,
    "class Sub(Other):\n    def run(self):\n        return self.size()\n",
  );
  let out = callees(&r, "run");
  assert_eq!(edge(&out, "other.py::Other::size"), Some("Exact"), "{out}");
}

// ---------- TypeScript ----------

fn ts_project(r: &Repo, user: &str) {
  r.write(
    "boxx.ts",
    "export class Boxx {\n  size(): number { return 0; }\n  get(): number { return 0; }\n}\n",
  );
  r.write(
    "other.ts",
    "export class Other {\n  size(): number { return 1; }\n}\n",
  );
  r.write(
    "user.ts",
    &format!("import {{ Boxx }} from \"./boxx\";\nimport {{ Other }} from \"./other\";\n{user}"),
  );
}

#[test]
fn a_typescript_typed_receiver_reaches_its_type_s_method() {
  let r = Repo::new();
  ts_project(
    &r,
    "export function onParam(b: Boxx): number { return b.size(); }\n\
     export function onNew(): number { const o = new Other(); return o.size(); }\n\
     export function onHelper(b: Boxx): number { return b.get(); }\n\
     export class Holder {\n  b: Boxx = new Boxx();\n  viaField(): number { return this.b.size(); }\n}\n",
  );
  let out = callees(&r, "onParam");
  assert_eq!(edge(&out, "boxx.ts::Boxx::size"), Some("Exact"), "{out}");
  let out = callees(&r, "onNew");
  assert_eq!(edge(&out, "other.ts::Other::size"), Some("Exact"), "{out}");
  let out = callees(&r, "onHelper");
  assert_eq!(edge(&out, "boxx.ts::Boxx::get"), Some("Exact"), "{out}");
  let out = callees(&r, "viaField");
  assert_eq!(edge(&out, "boxx.ts::Boxx::size"), Some("Exact"), "{out}");
}

// ---------- Guards: what the receiver's type does not rule out ----------

#[test]
fn a_python_class_declared_in_the_function_is_of_unknown_type() {
  // The call graph does not hold a class written inside a test, so its
  // instance is of unknown type and keeps the inherited method. A project
  // class of the same name elsewhere is not the local class.
  let r = Repo::new();
  r.write(
    "app.py",
    "class Flask:\n    def test_client(self):\n        return 0\n",
  );
  r.write(
    "other.py",
    "class MyFlask:\n    def test_client(self):\n        return 1\n",
  );
  r.write(
    "test_app.py",
    "from app import Flask\n\n\ndef test_sub():\n    class MyFlask(Flask):\n        pass\n\n    app = MyFlask()\n    return app.test_client()\n",
  );
  let out = callees(&r, "test_sub");
  assert!(out.contains("app.py::Flask::test_client"), "{out}");
  assert!(!out.contains("other.py::MyFlask::test_client"), "{out}");
}

#[test]
fn a_rust_constructor_function_gives_no_type() {
  // `new`, `default` and `from` may return any type (`Result<Other, _>`,
  // `Arc<Other>`): taking `Other` from them reads a return type, and only
  // a declared type counts.
  let r = Repo::new();
  rust_project(
    &r,
    "impl Other {\n    pub fn new() -> Self { Other }\n}\n\
     impl Default for Other {\n    fn default() -> Self { Other }\n}\n\
     impl From<u8> for Other {\n    fn from(_: u8) -> Self { Other }\n}\n\
     pub fn on_new() -> usize { let o = Other::new(); o.size() }\n\
     pub fn on_default() -> usize { let o = Other::default(); o.size() }\n\
     pub fn on_from() -> usize { let o = Other::from(1u8); o.size() }\n",
  );
  for f in ["on_new", "on_default", "on_from"] {
    let out = callees(&r, f);
    assert_ne!(edge(&out, "Other::size"), Some("Exact"), "{f}: {out}");
  }
}

#[test]
fn a_called_function_s_declared_return_type_gives_no_type() {
  // Only a declared type counts: what a called function returns does not,
  // even where its signature declares it.
  let r = Repo::new();
  py_project(
    &r,
    "def make() -> Other:\n    return Other()\n\n\n\
     def on_call():\n    o = make()\n    return o.size()\n",
  );
  let out = callees(&r, "on_call");
  assert_ne!(edge(&out, "other.py::Other::size"), Some("Exact"), "{out}");

  let r = Repo::new();
  ts_project(
    &r,
    "function make(): Other { return new Other(); }\n\
     export function onCall(): number { const o = make(); return o.size(); }\n",
  );
  let out = callees(&r, "onCall");
  assert_ne!(edge(&out, "other.ts::Other::size"), Some("Exact"), "{out}");
}

#[test]
fn a_name_bound_again_or_generic_has_no_type() {
  // Flow does not count: a name bound twice with another type has none.
  let r = Repo::new();
  rust_project(
    &r,
    "pub fn rebound() -> usize {\n    let b: Boxx = Boxx;\n    let b = Other {};\n    b.size()\n}\n",
  );
  let out = callees(&r, "rebound");
  assert_ne!(edge(&out, "Other::size"), Some("Exact"), "{out}");
  assert_ne!(edge(&out, "Boxx::size"), Some("Exact"), "{out}");

  let r = Repo::new();
  py_project(
    &r,
    "def rebound(b: Boxx):\n    b = Other()\n    return b.size()\n",
  );
  let out = callees(&r, "rebound");
  assert_ne!(edge(&out, "other.py::Other::size"), Some("Exact"), "{out}");
  assert_ne!(edge(&out, "boxx.py::Boxx::size"), Some("Exact"), "{out}");

  // Generics do not count.
  let r = Repo::new();
  ts_project(
    &r,
    "export function generic<T extends Other>(t: T): number { return t.size(); }\n",
  );
  let out = callees(&r, "generic");
  assert_ne!(edge(&out, "other.ts::Other::size"), Some("Exact"), "{out}");
}

#[test]
fn a_rust_type_through_a_dependency_named_like_a_project_module_is_not_exact() {
  // In `x.rs`, `vendor::Opts` is the dependency's: the project's module is
  // `crate::vendor`. Which one a path means needs the file's module, as for
  // a path call (#278).
  let r = Repo::new();
  r.write(
    "Cargo.toml",
    "[package]\nname = \"x\"\nversion = \"0.1.0\"\n\n[dependencies]\nvendor = \"1\"\n",
  );
  r.write(
    "src/lib.rs",
    "pub mod vendor;\npub mod other;\npub mod x;\n",
  );
  r.write(
    "src/vendor.rs",
    "pub struct Opts;\nimpl Opts {\n    pub fn size(&self) -> usize { 0 }\n}\n",
  );
  r.write(
    "src/other.rs",
    "pub struct Other;\nimpl Other {\n    pub fn size(&self) -> usize { 1 }\n}\n",
  );
  r.write(
    "src/x.rs",
    "pub fn by_dependency(o: vendor::Opts) -> usize {\n    o.size()\n}\n\
     pub fn by_crate(o: crate::vendor::Opts) -> usize {\n    o.size()\n}\n",
  );
  let out = callees(&r, "by_dependency");
  assert_ne!(
    edge(&out, "src/vendor.rs::Opts::size"),
    Some("Exact"),
    "{out}"
  );
  let out = callees(&r, "by_crate");
  assert_eq!(
    edge(&out, "src/vendor.rs::Opts::size"),
    Some("Exact"),
    "{out}"
  );
}

// ---------- A type imported from outside the project ----------

#[test]
fn a_rust_std_type_named_like_a_project_type_reaches_no_project_method() {
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write("src/lib.rs", "pub mod err;\npub mod u;\npub mod v;\n");
  r.write(
    "src/err.rs",
    "pub struct Error;\nimpl Error {\n    pub fn kind(&self) -> u8 { 0 }\n}\n",
  );
  r.write(
    "src/u.rs",
    "use std::io::Error;\n\
     pub fn used(e: Error) -> u8 { let _ = e.kind(); 0 }\n\
     pub fn written(e: std::io::Error) { e.kind(); }\n",
  );
  r.write(
    "src/v.rs",
    "use crate::err::Error;\npub fn project(e: Error) -> u8 { e.kind() }\n",
  );
  for f in ["used", "written"] {
    let out = callees(&r, f);
    assert!(!out.contains("src/err.rs::Error::kind"), "{f}: {out}");
  }
  let out = callees(&r, "project");
  assert_eq!(
    edge(&out, "src/err.rs::Error::kind"),
    Some("Exact"),
    "{out}"
  );
}

#[test]
fn a_typescript_type_imported_from_a_package_reaches_no_project_method() {
  let r = Repo::new();
  r.write(
    "node.ts",
    "export class Node {\n  getKey(): string { return \"\"; }\n}\n",
  );
  r.write(
    "main.ts",
    "import { Node } from \"lexical\";\nexport function key(n: Node): string { return n.getKey(); }\n",
  );
  let out = callees(&r, "key");
  assert!(!out.contains("node.ts::Node::getKey"), "{out}");
}

// ---------- A type the project names otherwise, or does not declare ----------

#[test]
fn an_aliased_import_of_a_project_type_reaches_its_method() {
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write("src/lib.rs", "pub mod a;\npub mod user;\n");
  r.write(
    "src/a.rs",
    "pub struct Config;\nimpl Config {\n    pub fn load(&self) {}\n}\n",
  );
  r.write(
    "src/user.rs",
    "use crate::a::Config as Cfg;\npub fn f(c: &Cfg) {\n    c.load();\n}\n",
  );
  let out = callees(&r, "f");
  assert_eq!(edge(&out, "src/a.rs::Config::load"), Some("Exact"), "{out}");
  let out = callers(&r, "Config.load");
  assert!(out.contains("depth=1 src/user.rs::f"), "{out}");

  let r = Repo::new();
  r.write("a.py", "class Config:\n    def load(self):\n        pass\n");
  r.write(
    "user.py",
    "from a import Config as Cfg\n\n\ndef f(c: Cfg):\n    c.load()\n",
  );
  let out = callees(&r, "f");
  assert_eq!(edge(&out, "a.py::Config::load"), Some("Exact"), "{out}");

  let r = Repo::new();
  r.write("node.ts", "export class Node {\n  run(): void {}\n}\n");
  r.write(
    "main.ts",
    "import type { Node as Mine } from \"./node\";\nexport function b(n: Mine) {\n  n.run();\n}\n",
  );
  let out = callees(&r, "b");
  assert_eq!(edge(&out, "node.ts::Node::run"), Some("Exact"), "{out}");
}

#[test]
fn a_type_name_the_project_does_not_declare_is_of_unknown_type() {
  // A Python type variable, bound or not, names no type of its own.
  let r = Repo::new();
  r.write(
    "m.py",
    "from typing import TypeVar, Generic\n\nclass Runner:\n    def run(self):\n        pass\n\n\
     T = TypeVar(\"T\", bound=Runner)\n\n\
     def generic(x: T):\n    x.run()\n\n\
     def pep695[U: Runner](x: U):\n    x.run()\n\n\
     class Box(Generic[T]):\n    def go(self, x: T):\n        x.run()\n",
  );
  let out = callers(&r, "Runner.run");
  for f in ["m.py::generic", "m.py::pep695", "m.py::Box::go"] {
    assert!(out.contains(f), "{f}: {out}");
  }
  // A Rust associated type of a generic parameter.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub trait Runner {\n    fn run(&self) {}\n}\n\
     pub fn assoc<I: Iterator>(x: I::Item) where I::Item: Runner {\n    x.run();\n}\n",
  );
  let out = callees(&r, "assoc");
  assert_eq!(
    edge(&out, "src/lib.rs::Runner::run"),
    Some("Inferred"),
    "{out}"
  );
  // A TypeScript DOM type is no type of the language's own list.
  let r = Repo::new();
  r.write("view.ts", "export class View {\n  paint(): void {}\n}\n");
  r.write(
    "main.ts",
    "import { View } from \"./view\";\nexport function f(el: HTMLElement, _v: View) {\n  el.paint();\n}\n",
  );
  let out = callees(&r, "f");
  assert_eq!(
    edge(&out, "view.ts::View::paint"),
    Some("Inferred"),
    "{out}"
  );
}

#[test]
fn a_project_trait_on_a_foreign_type_keeps_its_call() {
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write("src/lib.rs", "mod ext;\nmod user;\n");
  r.write(
    "src/ext.rs",
    "use std::path::Path;\n\
     pub trait PathExt {\n    fn rel(&self) -> String;\n    fn dflt(&self) -> usize {\n        1\n    }\n}\n\
     impl PathExt for Path {\n    fn rel(&self) -> String {\n        String::new()\n    }\n}\n",
  );
  r.write(
    "src/user.rs",
    "use crate::ext::PathExt;\nuse std::path::Path;\n\n\
     pub fn f(p: &Path) -> String {\n    p.dflt();\n    p.rel()\n}\n\n\
     pub fn g(s: String) -> usize {\n    s.dflt2()\n}\n\n\
     pub trait StrExt {\n    fn dflt2(&self) -> usize;\n}\n\
     impl StrExt for String {\n    fn dflt2(&self) -> usize {\n        2\n    }\n}\n",
  );
  let out = callees(&r, "f");
  assert_eq!(
    edge(&out, "src/ext.rs::PathExt::dflt"),
    Some("Inferred"),
    "{out}"
  );
  let out = callers(&r, "impl_Path.rel");
  assert!(out.contains("src/user.rs::f"), "{out}");
  let out = callers(&r, "impl_String.dflt2");
  assert!(out.contains("src/user.rs::g"), "{out}");
}

#[test]
fn a_type_from_outside_the_project_leaves_no_possible_caller() {
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write("src/lib.rs", "pub mod thing;\npub mod user;\n");
  r.write(
    "src/thing.rs",
    "pub struct Thing;\nimpl Thing {\n    pub fn close_it(&self) {}\n}\n",
  );
  r.write(
    "src/user.rs",
    "use tempfile::TempDir;\npub fn f(t: TempDir) {\n    t.close_it();\n}\n",
  );
  let out = callers(&r, "Thing.close_it");
  assert!(!out.contains("src/user.rs"), "{out}");
}

#[test]
fn a_type_from_outside_the_project_decides_a_call_an_earlier_rule_emptied() {
  // A free function is no candidate of a call on a value, and test code is
  // none of production code: the call has no candidates before the
  // receiver rule, and its type still says it reaches no project method.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write("src/lib.rs", "pub mod w;\npub mod u;\n");
  r.write(
    "src/w.rs",
    "pub fn weigh() -> usize { 0 }\n#[cfg(test)]\nmod tests {\n    pub struct T;\n    impl T {\n        pub fn tare(&self) {}\n    }\n}\n",
  );
  r.write(
    "src/u.rs",
    "pub fn f(xs: Vec<u8>) -> usize { xs.weigh() }\npub fn g(xs: Vec<u8>) { xs.tare() }\n",
  );
  for target in ["weigh", "tare"] {
    let out = callers(&r, target);
    assert!(!out.contains("recv=xs"), "{target}: {out}");
  }
}

// ---------- A project type and methods of other project types ----------

#[test]
fn a_project_receiver_type_reaches_no_method_of_an_unrelated_type() {
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write("src/lib.rs", "mod a;\nmod b;\nmod c;\npub fn top() {}\n");
  r.write(
    "src/a.rs",
    "use crate::b;\nuse crate::top;\nuse serde::Serialize;\n\n#[derive(Serialize)]\npub struct Thing;\n\n\
     pub fn go<S: serde::Serializer>(t: &Thing, s: S) {\n    b::helper();\n    top();\n    let _ = t.serialize(s);\n}\n",
  );
  r.write("src/b.rs", "pub fn helper() {}\n");
  r.write(
    "src/c.rs",
    "pub fn helper() {}\npub struct C;\nimpl C {\n    pub fn serialize(&self) -> String {\n        String::new()\n    }\n}\n",
  );
  let out = callees(&r, "go");
  assert!(!out.contains("src/c.rs::C::serialize"), "{out}");
  // The type cannot rule `C::serialize` out (a derive the call graph does
  // not see), so the call stays a possible caller, never a resolved one.
  let out = callers(&r, "C.serialize");
  assert!(out.starts_with("# 0 caller(s)"), "{out}");
}

#[test]
fn a_project_receiver_type_keeps_the_trait_methods_it_may_have() {
  // A trait implemented in another file than the type.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write("src/lib.rs", "pub mod foo;\npub mod ext;\npub mod user;\n");
  r.write(
    "src/foo.rs",
    "pub trait A {\n    fn a(&self) {}\n}\npub struct Foo;\nimpl A for Foo {}\n",
  );
  r.write(
    "src/ext.rs",
    "use crate::foo::Foo;\npub trait B {\n    fn b_default(&self) {}\n}\nimpl B for Foo {}\n",
  );
  r.write(
    "src/user.rs",
    "use crate::ext::B;\nuse crate::foo::{Foo, A};\npub fn go(f: &Foo) {\n    f.a();\n}\npub fn go_b(f: &Foo) {\n    f.b_default();\n}\n",
  );
  let out = callees(&r, "go");
  assert_eq!(edge(&out, "src/foo.rs::A::a"), Some("Exact"), "{out}");
  let out = callees(&r, "go_b");
  assert_eq!(
    edge(&out, "src/ext.rs::B::b_default"),
    Some("Exact"),
    "{out}"
  );

  // A trait that no base of the type names, and a `Deref` target's method.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub mod inner;\npub mod other;\nuse inner::Inner;\nuse std::ops::Deref;\n\
     pub trait Shape {\n    fn area(&self) -> u8 {\n        0\n    }\n}\n\
     pub struct Wrapper(Inner);\nimpl Deref for Wrapper {\n    type Target = Inner;\n    fn deref(&self) -> &Inner {\n        &self.0\n    }\n}\n\
     pub fn through_deref(w: Wrapper) {\n    w.poke();\n}\n\
     pub struct Plain;\n\
     pub fn unnamed_trait(p: Plain) -> u8 {\n    p.area()\n}\n",
  );
  r.write(
    "src/inner.rs",
    "pub struct Inner;\nimpl Inner {\n    pub fn poke(&self) {}\n}\n",
  );
  r.write(
    "src/other.rs",
    "pub struct Other;\nimpl Other {\n    pub fn area(&self) -> u8 {\n        1\n    }\n}\n",
  );
  let out = callees(&r, "through_deref");
  assert_eq!(
    edge(&out, "src/inner.rs::Inner::poke"),
    Some("Inferred"),
    "{out}"
  );
  // `Plain` has no `area`: a trait it may implement and another type both
  // stay candidates, and neither is `Exact`.
  let out = callees(&r, "unnamed_trait");
  assert_eq!(edge(&out, "[unresolved] area"), Some("Ambiguous"), "{out}");
  let out = callers(&r, "Shape.area");
  assert!(out.contains("src/lib.rs::unnamed_trait"), "{out}");
}

// ---------- A path call is no call on a value ----------

#[test]
fn a_path_through_a_generic_parameter_is_no_value_call() {
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write("src/lib.rs", "pub mod t;\npub mod user;\n");
  r.write(
    "src/t.rs",
    "pub trait Make {\n    fn parse(s: &str) -> Self;\n    fn build(s: &str) -> Self;\n}\n",
  );
  r.write(
    "src/user.rs",
    "use crate::t::Make;\npub fn generic<T: Make>(s: &str) -> T {\n    T::parse(s)\n}\n",
  );
  let out = callees(&r, "generic");
  assert_eq!(
    edge(&out, "src/t.rs::Make::parse"),
    Some("Inferred"),
    "{out}"
  );
}

// ---------- A type outside the project that project types extend ----------

#[test]
fn a_type_outside_the_project_reaches_the_methods_of_its_project_subtypes() {
  // A `dyn Write` may be a project type that implements `Write`.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write("src/lib.rs", "pub mod s;\npub mod u;\n");
  r.write(
    "src/s.rs",
    "use std::io::Write;\npub struct Sink;\nimpl Write for Sink {\n    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> { Ok(b.len()) }\n    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }\n}\n",
  );
  r.write(
    "src/u.rs",
    "use std::io::Write;\npub fn emit(w: &mut dyn Write) {\n    let _ = w.flush();\n}\n",
  );
  let out = callers(&r, "Sink.flush");
  assert!(out.contains("src/u.rs::emit"), "{out}");

  // A Python `Exception` may be a project exception.
  let r = Repo::new();
  r.write(
    "m.py",
    "class AppError(Exception):\n    def describe(self):\n        return \"e\"\n\n\n\
     def f(e: Exception):\n    return e.describe()\n",
  );
  let out = callers(&r, "AppError.describe");
  assert!(out.contains("m.py::f"), "{out}");
}

// ---------- A project type and the methods of its project subtypes ----------

#[test]
fn a_method_only_a_subtype_defines_stays_a_possible_target() {
  // A value of a project type may be a value of a project subtype, so
  // `self.step()` in `Base` may reach `Child.step`. The declared type
  // allows it, and no other type is inferred.
  let r = Repo::new();
  r.write(
    "base.py",
    "class Base:\n    def run(self):\n        self.step()\n",
  );
  r.write(
    "child.py",
    "from base import Base\n\n\nclass Child(Base):\n    def step(self):\n        return 1\n",
  );
  let out = callers(&r, "child.py:Child.step");
  assert!(out.contains("base.py::Base::run"), "{out}");
}

#[test]
fn a_method_a_subtype_overrides_is_no_exact_call_to_the_type_s_method() {
  // `s.area()` on a `dyn Shape` or a TS `Shape` may reach each project
  // implementation, so each stays a possible callee.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub mod circle;\npub trait Shape {\n    fn area(&self) -> u32 { 0 }\n}\n\
     pub fn total(s: &dyn Shape) -> u32 {\n    s.area()\n}\n",
  );
  r.write(
    "src/circle.rs",
    "use crate::Shape;\npub struct Circle;\nimpl Shape for Circle {\n    fn area(&self) -> u32 { 1 }\n}\n",
  );
  r.write(
    "shape.ts",
    "export interface Shape {\n  area(): number;\n}\nexport function sum(s: Shape): number {\n  return s.area();\n}\n",
  );
  r.write(
    "square.ts",
    "import { Shape } from \"./shape\";\nexport class Square implements Shape {\n  area(): number { return 4; }\n}\n",
  );
  let out = callers(&r, "src/circle.rs:Circle.area");
  assert!(out.contains("src/lib.rs::total"), "{out}");
  // `shape.ts` imports no implementation, so pass C keeps the interface's
  // method, but not as `Exact`.
  let out = callees(&r, "shape.ts:sum");
  assert_eq!(
    edge(&out, "shape.ts::Shape::area"),
    Some("Inferred"),
    "{out}"
  );
}

// ---------- A type written through a module, or with no import ----------

#[test]
fn a_type_through_a_module_outside_the_project_reaches_no_project_class() {
  // `requests.Session` is the package's `Session`, not the project's, and
  // `THREE.Scene` is the package's `Scene`. A type through a project module
  // (`models.Foo`) still reaches its class.
  let r = Repo::new();
  r.write(
    "sess.py",
    "class Session:\n    def fetch_all(self):\n        return 1\n\n\nclass Other:\n    def fetch_all(self):\n        return 2\n",
  );
  r.write(
    "models.py",
    "class Foo:\n    def weigh(self):\n        return 1\n\n\nclass Bar:\n    def weigh(self):\n        return 2\n",
  );
  r.write(
    "use.py",
    "import requests\nimport models\n\n\ndef b(s: requests.Session):\n    return s.fetch_all()\n\n\n\
     def c():\n    s = requests.Session()\n    return s.fetch_all()\n\n\n\
     def d(f: models.Foo):\n    return f.weigh()\n",
  );
  r.write(
    "scene.ts",
    "export class Scene {\n  render(): void {}\n}\nexport class Other {\n  render(): void {}\n}\n",
  );
  r.write(
    "use.ts",
    "import * as THREE from \"three\";\nimport * as m from \"./scene\";\n\
     export function a(s: THREE.Scene) { s.render(); }\n\
     export function b() { const s = new THREE.Scene(); s.render(); }\n\
     export function c(s: m.Scene) { s.render(); }\n",
  );
  for (caller, target) in [
    ("use.py:b", "sess.py::Session::fetch_all"),
    ("use.py:c", "sess.py::Session::fetch_all"),
    ("use.ts:a", "scene.ts::Scene::render"),
    ("use.ts:b", "scene.ts::Scene::render"),
  ] {
    let out = callees(&r, caller);
    assert_ne!(edge(&out, target), Some("Exact"), "{caller}: {out}");
  }
  let out = callees(&r, "use.py:d");
  assert_eq!(edge(&out, "models.py::Foo::weigh"), Some("Exact"), "{out}");
  let out = callees(&r, "use.ts:c");
  assert_eq!(
    edge(&out, "scene.ts::Scene::render"),
    Some("Exact"),
    "{out}"
  );
}

#[test]
fn a_python_or_typescript_type_no_import_brings_in_is_of_unknown_type() {
  // With no import and no declaration in the file, `Notification` is a
  // global (the DOM's), not the project's class of the name. A class the
  // file declares is still its type.
  let r = Repo::new();
  r.write(
    "note.ts",
    "export class Notification {\n  close(): void {}\n}\nexport class Other {\n  close(): void {}\n}\n",
  );
  r.write(
    "use.ts",
    "export function c(n: Notification) {\n  n.close();\n}\n\
     class Local {\n  close(): void {}\n}\nexport function d(l: Local) {\n  l.close();\n}\n",
  );
  r.write(
    "note.py",
    "class Notification:\n    def close(self):\n        return 1\n\n\nclass Other:\n    def close(self):\n        return 2\n",
  );
  r.write("use.py", "def c(n: Notification):\n    return n.close()\n");
  let out = callees(&r, "use.ts:c");
  assert_ne!(
    edge(&out, "note.ts::Notification::close"),
    Some("Exact"),
    "{out}"
  );
  let out = callees(&r, "use.py:c");
  assert_ne!(
    edge(&out, "note.py::Notification::close"),
    Some("Exact"),
    "{out}"
  );
  let out = callees(&r, "use.ts:d");
  assert_eq!(edge(&out, "use.ts::Local::close"), Some("Exact"), "{out}");
}

// ---------- JavaScript ----------

#[test]
fn a_javascript_receiver_follows_the_rules_of_typescript() {
  // A `.js` file goes through the TypeScript adapter. `new Scene()` and a
  // class field give the type; a name bound again, or a parameter beside a
  // block's `const` of its name, has none.
  let r = Repo::new();
  r.write(
    "scene.js",
    "export class Scene {\n  render() {}\n}\nexport class Other {\n  render() {}\n}\n",
  );
  r.write(
    "use.js",
    "import { Scene, Other } from \"./scene.js\";\n\
     export function typed() {\n  const s = new Scene();\n  s.render();\n}\n\
     export function rebound(other) {\n  let x = new Scene();\n  x = other;\n  x.render();\n}\n\
     export function param(x) {\n  {\n    const x = new Scene();\n  }\n  x.render();\n}\n\
     export class Holder {\n  scene = new Scene();\n  draw() { this.scene.render(); }\n}\n",
  );
  let target = "scene.js::Scene::render";
  let out = callees(&r, "use.js:typed");
  assert_eq!(edge(&out, target), Some("Exact"), "{out}");
  let out = callees(&r, "use.js:Holder.draw");
  assert_eq!(edge(&out, target), Some("Exact"), "{out}");
  for caller in ["use.js:rebound", "use.js:param"] {
    let out = callees(&r, caller);
    assert_ne!(edge(&out, target), Some("Exact"), "{caller}: {out}");
  }
}

#[test]
fn a_destructuring_or_logical_assignment_binds_the_name_again() {
  // `[x] = xs`, `({ x } = o)`, `x &&= y`, `x ||= y`, `x ??= y` and
  // `x += y` assign `x` again, as `x = other` does, so after them `x` has
  // no type. A name the target only reads (the object of `[a.b] = xs`, a
  // default, a computed key) keeps its type.
  for ext in ["js", "ts"] {
    let r = Repo::new();
    r.write(
      &format!("a.{ext}"),
      "export class A {\n  work() {}\n}\nexport class B {\n  work() {}\n}\n\
       export function typed() {\n  let x = new A();\n  x.work();\n}\n\
       export function m1(xs) {\n  let a = new A();\n  [a.b] = xs;\n  a.work();\n}\n\
       export function m2(xs) {\n  let d = new A();\n  let x;\n  [x = d] = xs;\n  d.work();\n}\n\
       export function m3(o) {\n  let d = new A();\n  let x;\n  ({ x = d } = o);\n  d.work();\n}\n\
       export function m4(xs, k) {\n  let a = new A();\n  let x;\n  ({ [a]: x, y: a[k] } = xs);\n  a.work();\n}\n\
       export function d1(xs) {\n  let x = new A();\n  [x] = xs;\n  x.work();\n}\n\
       export function d2(o) {\n  let x = new A();\n  ({ x } = o);\n  x.work();\n}\n\
       export function d3(o) {\n  let x = new A();\n  ({ k: x } = o);\n  x.work();\n}\n\
       export function l1(y) {\n  let x = new A();\n  x &&= y;\n  x.work();\n}\n\
       export function l2(y) {\n  let x = new A();\n  x ||= y;\n  x.work();\n}\n\
       export function l3(y) {\n  let x = new A();\n  x ??= y;\n  x.work();\n}\n\
       export function p1(y) {\n  let x = new A();\n  x += y;\n  x.work();\n}\n",
    );
    let target = format!("a.{ext}::A::work");
    for f in ["typed", "m1", "m2", "m3", "m4"] {
      let out = callees(&r, &format!("a.{ext}:{f}"));
      assert_eq!(edge(&out, &target), Some("Exact"), "{ext} {f}: {out}");
    }
    for f in ["d1", "d2", "d3", "l1", "l2", "l3", "p1"] {
      let out = callees(&r, &format!("a.{ext}:{f}"));
      assert_ne!(edge(&out, &target), Some("Exact"), "{ext} {f}: {out}");
    }
  }
}

#[test]
fn a_field_two_structs_of_one_name_type_apart_has_no_type() {
  // `Handle` is declared twice, once per platform, with another type for
  // `inner`, so `self.inner` has no one type.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub struct A;\nimpl A { pub fn go(&self) {} }\npub struct B;\nimpl B { pub fn go(&self) {} }\n\
     #[cfg(unix)]\npub struct Handle { inner: A }\n#[cfg(windows)]\npub struct Handle { inner: B }\n\
     impl Handle {\n    pub fn run(&self) { self.inner.go(); }\n}\n",
  );
  let out = callees(&r, "src/lib.rs:Handle.run");
  assert_ne!(edge(&out, "src/lib.rs::A::go"), Some("Exact"), "{out}");
}

// ---------- A JavaScript class, whose bases the call graph does not hold ----------

#[test]
fn a_javascript_class_s_type_rules_out_no_method_a_base_or_subclass_may_define() {
  // The adapter records no base of a JavaScript class, so its type knows
  // neither ancestors nor subtypes. `this` may be a subclass value, and a
  // method of a base is not among the class's own: those calls keep their
  // candidates. A value the file constructs is of that class, so its own
  // method stays `Exact`.
  let r = Repo::new();
  r.write(
    "base.js",
    "export class Base {\n  run() { this.step(); }\n  shared() { return 0; }\n}\n",
  );
  r.write(
    "child.js",
    "import { Base } from \"./base.js\";\nexport class Child extends Base {\n  step() { return 1; }\n  own() { return 2; }\n}\n",
  );
  r.write(
    "other.js",
    "export class Other {\n  shared() { return 3; }\n  own() { return 4; }\n}\n",
  );
  r.write(
    "use.js",
    "import { Child } from \"./child.js\";\nimport { Other } from \"./other.js\";\n\
     export function go() {\n  const c = new Child();\n  c.shared();\n  c.own();\n  return Other;\n}\n",
  );
  let out = callers(&r, "child.js:Child.step");
  assert!(out.contains("base.js::Base::run"), "{out}");
  let out = callers(&r, "base.js:Base.shared");
  assert!(out.contains("use.js::go"), "{out}");
  let out = callees(&r, "use.js:go");
  assert_eq!(edge(&out, "child.js::Child::own"), Some("Exact"), "{out}");
}

// ---------- A project type promotes a call, but removes no candidate ----------

#[test]
fn a_project_type_removes_no_candidate_it_cannot_rule_out() {
  // A project type knows its declared bases and subtypes only. A mixin's
  // `self` may sit in a class with another base, a class may match a TS
  // interface or a Python `Protocol` with no `implements`, a Python
  // `__getattr__` passes calls on, and a JavaScript base is not recorded:
  // each call keeps its candidates, so `callers` still lists it.
  let r = Repo::new();
  r.write(
    "base.py",
    "class Base:\n    def save(self):\n        pass\n",
  );
  r.write(
    "mixins.py",
    "class SaveMixin:\n    def helper(self):\n        self.save()\n",
  );
  r.write(
    "models.py",
    "from base import Base\nfrom mixins import SaveMixin\n\n\nclass Model(SaveMixin, Base):\n    pass\n",
  );
  r.write(
    "runner.ts",
    "export interface Runner {\n  run(): void;\n}\n",
  );
  r.write("job.ts", "export class Job {\n  run() {}\n}\n");
  r.write(
    "go.ts",
    "import { Runner } from \"./runner\";\nimport { Job } from \"./job\";\n\
     export function go(r: Runner) {\n  r.run();\n}\nexport function main() {\n  go(new Job());\n}\n",
  );
  r.write(
    "proto.py",
    "from typing import Protocol\n\n\nclass Shape(Protocol):\n    def area(self) -> int: ...\n",
  );
  r.write(
    "square.py",
    "class Square:\n    def area(self) -> int:\n        return 4\n",
  );
  r.write(
    "use_shape.py",
    "from proto import Shape\nfrom square import Square\n\n\ndef total(s: Shape):\n    return s.area()\n",
  );
  r.write(
    "inner.py",
    "class Inner:\n    def poke(self):\n        pass\n",
  );
  r.write(
    "wrap.py",
    "from inner import Inner\n\n\nclass Wrapper:\n    def __init__(self, inner: Inner):\n        self._inner = inner\n\n\
     \x20   def __getattr__(self, name):\n        return getattr(self._inner, name)\n\n\ndef go(w: Wrapper):\n    w.poke()\n",
  );
  r.write("jsbase.js", "export class JsBase {\n  run() {}\n}\n");
  r.write(
    "jsfoo.js",
    "import { JsBase } from \"./jsbase.js\";\nexport class JsFoo extends JsBase {\n  stop() {}\n}\n",
  );
  r.write(
    "mixed.ts",
    "import { JsFoo } from \"./jsfoo.js\";\nimport { JsBase } from \"./jsbase.js\";\n\
     export function mixed(x: JsFoo) {\n  x.run();\n}\n",
  );
  for (target, caller) in [
    ("base.py:Base.save", "mixins.py::SaveMixin::helper"),
    ("job.ts:Job.run", "go.ts::go"),
    ("square.py:Square.area", "use_shape.py::total"),
    ("inner.py:Inner.poke", "wrap.py::go"),
    ("jsbase.js:JsBase.run", "mixed.ts::mixed"),
  ] {
    let out = callers(&r, target);
    assert!(out.contains(caller), "{target}:\n{out}");
  }
}

#[test]
fn a_class_called_through_a_value_gives_no_type() {
  // `db.Session()` and `new reg.Session()` call an attribute of a value,
  // whose type is a return or field type, not a declared one. Only a bare
  // class name or one through a module import gives a type.
  let r = Repo::new();
  r.write(
    "other.py",
    "class Other:\n    def close(self):\n        pass\n",
  );
  r.write(
    "app.py",
    "from other import Other\n\n\nclass Session:\n    def close(self):\n        pass\n\n\n\
     class Factory:\n    def Session(self):\n        return Other()\n\n\n\
     def go(db: Factory):\n    s = db.Session()\n    s.close()\n",
  );
  r.write("other.ts", "export class Other {\n  close() {}\n}\n");
  r.write(
    "app.ts",
    "import { Other } from \"./other\";\nexport class Session {\n  close() {}\n}\n\
     export function go(reg: any) {\n  const s = new reg.Session();\n  s.close();\n}\n",
  );
  let out = callers(&r, "other.py:Other.close");
  assert!(out.contains("app.py::go"), "{out}");
  let out = callers(&r, "other.ts:Other.close");
  assert!(out.contains("app.ts::go"), "{out}");
}

#[test]
fn an_enum_variant_literal_is_a_value_of_the_enum() {
  // `Expr::Call { .. }` builds an `Expr`, not a project `struct Call`.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub mod call;\npub mod expr;\nuse crate::expr::Expr;\n\
     pub fn go() -> usize {\n    let e = Expr::Call { args: 1 };\n    e.name().len()\n}\n",
  );
  r.write(
    "src/call.rs",
    "pub struct Call {\n    pub args: u32,\n}\nimpl Call {\n    pub fn name(&self) -> &str {\n        \"call\"\n    }\n}\n",
  );
  r.write(
    "src/expr.rs",
    "pub enum Expr {\n    Call { args: u32 },\n    Lit(u32),\n}\nimpl Expr {\n    pub fn name(&self) -> &str {\n        \"expr\"\n    }\n}\n",
  );
  let out = callees(&r, "go");
  assert_eq!(
    edge(&out, "src/expr.rs::Expr::name"),
    Some("Exact"),
    "{out}"
  );
  assert!(!out.contains("src/call.rs::Call::name"), "{out}");
}

#[test]
fn a_field_a_method_assigns_another_type_has_no_type() {
  // `conn = new Foo()` declares the field; `this.conn = new Bar()` in
  // another method binds it again with another type, so it has none.
  let r = Repo::new();
  r.write("foo.js", "export class Foo {\n  run() {}\n}\n");
  r.write("bar.js", "export class Bar {\n  run() {}\n}\n");
  r.write(
    "svc.js",
    "import { Foo } from \"./foo.js\";\nimport { Bar } from \"./bar.js\";\n\
     export class Svc {\n  conn = new Foo();\n  swap() {\n    this.conn = new Bar();\n  }\n  go() {\n    this.conn.run();\n  }\n}\n",
  );
  let out = callers(&r, "bar.js:Bar.run");
  assert!(out.contains("svc.js::Svc::go"), "{out}");
}

#[test]
fn a_project_type_with_no_method_of_the_name_holds_its_candidates() {
  // `Thing` has no `serialize` the call graph sees (a derive), so the
  // type cannot rule `C::serialize` out, nor make it the target. The call
  // keeps it as a possible callee, but pass C does not bind it, though the
  // file imports `c`.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write("src/lib.rs", "mod a;\nmod c;\n");
  r.write(
    "src/a.rs",
    "use crate::c;\nuse serde::Serialize;\n\n#[derive(Serialize)]\npub struct Thing;\n\n\
     pub fn go<S: serde::Serializer>(t: &Thing, s: S) {\n    let _ = t.serialize(s);\n    let _ = c::C;\n}\n",
  );
  r.write(
    "src/c.rs",
    "pub struct C;\nimpl C {\n    pub fn serialize(&self) -> String {\n        String::new()\n    }\n}\n",
  );
  let out = callees(&r, "go");
  assert!(!out.contains("src/c.rs::C::serialize"), "{out}");
  let out = callers(&r, "C.serialize");
  assert!(out.starts_with("# 0 caller(s)"), "{out}");
  assert!(out.contains("src/a.rs::go"), "{out}");
}

// ---------- A class tree the nearest-ancestor walk cannot decide ----------

#[test]
fn a_python_class_with_two_bases_makes_no_exact_call() {
  // Python looks a method up in the MRO, not one level at a time: for
  // `C(A, B)` with `A(X)`, `c.run()` reaches `X.run` before `B.run`. A
  // class in the ancestry with two project bases makes no call `Exact`.
  let r = Repo::new();
  r.write(
    "m.py",
    "class X:\n    def run(self): pass\nclass B:\n    def run(self): pass\n\
     class A(X):\n    pass\nclass C(A, B):\n    pass\ndef go(c: C):\n    c.run()\n",
  );
  r.write(
    "n.py",
    "class P:\n    def m(self): pass\nclass Q(P):\n    pass\nclass S:\n    def m(self): pass\n\
     class Root(Q, S):\n    pass\ndef go2(r: Root):\n    r.m()\n",
  );
  let out = callees(&r, "go");
  assert_ne!(edge(&out, "m.py::B::run"), Some("Exact"), "{out}");
  assert_ne!(edge(&out, "m.py::X::run"), Some("Exact"), "{out}");
  let out = callees(&r, "go2");
  assert_ne!(edge(&out, "n.py::S::m"), Some("Exact"), "{out}");
  assert_ne!(edge(&out, "n.py::P::m"), Some("Exact"), "{out}");
  // A class's own method comes first in its MRO, and so does the method of
  // an ancestor before the class with two bases.
  r.write(
    "o.py",
    "class OX:\n    def run(self): pass\nclass OB:\n    def run(self): pass\n\
     class OA(OX):\n    pass\nclass OC(OA, OB):\n    def run(self): pass\nclass OD(OC):\n    pass\n\
     def go3(c: OC):\n    c.run()\ndef go4(d: OD):\n    d.run()\n",
  );
  let out = callees(&r, "go3");
  assert_eq!(edge(&out, "o.py::OC::run"), Some("Exact"), "{out}");
  let out = callees(&r, "go4");
  assert_eq!(edge(&out, "o.py::OC::run"), Some("Exact"), "{out}");
  // A first base imported under another name, or from outside the project,
  // may define the method before the project base does.
  r.write("pbase.py", "class PBase:\n    def act(self): pass\n");
  r.write("pother.py", "class POther:\n    def act(self): pass\n");
  r.write(
    "pchild.py",
    "from pbase import PBase as Parent\nfrom pother import POther\nfrom django.contrib.auth.mixins import LoginRequiredMixin\n\
     class PChild(Parent, POther):\n    pass\nclass PView(LoginRequiredMixin, POther):\n    pass\n\
     def go5(x: PChild):\n    x.act()\ndef go6(v: PView):\n    v.act()\n",
  );
  let out = callees(&r, "go5");
  assert_ne!(edge(&out, "pother.py::POther::act"), Some("Exact"), "{out}");
  let out = callees(&r, "go6");
  assert_ne!(edge(&out, "pother.py::POther::act"), Some("Exact"), "{out}");
}

#[test]
fn a_python_base_that_defines_no_method_keeps_a_single_inheritance_call_exact() {
  // `ABC`, `object` and `Generic[T]` define no method a project calls, so
  // `C(A, ABC)` follows `A` alone, and `c.run()` reaches `X.run`.
  let r = Repo::new();
  r.write(
    "m.py",
    "import typing\nfrom abc import ABC\nclass X:\n    def run(self): pass\nclass B:\n    def run(self): pass\n\
     class A(X, object, typing.Generic[T]):\n    pass\nclass C(A, ABC):\n    pass\ndef go(c: C):\n    c.run()\n",
  );
  let out = callees(&r, "go");
  assert_eq!(edge(&out, "m.py::X::run"), Some("Exact"), "{out}");
}

#[test]
fn a_base_name_two_project_types_share_makes_no_exact_call() {
  // `Child(Base)` names `a.mod.Base`, whose base `Root` has `run`; the
  // unrelated `b.mod.Base` has `run` too. The base's name does not say
  // which `Base` it is.
  let r = Repo::new();
  r.write("root.py", "class Root:\n    def run(self): pass\n");
  r.write("a/__init__.py", "");
  r.write(
    "a/mod.py",
    "from root import Root\nclass Base(Root):\n    pass\n",
  );
  r.write("b/__init__.py", "");
  r.write("b/mod.py", "class Base:\n    def run(self): pass\n");
  r.write(
    "child.py",
    "from a.mod import Base\nclass Child(Base):\n    pass\ndef go(c: Child):\n    c.run()\n",
  );
  let out = callees(&r, "go");
  assert_ne!(edge(&out, "b/mod.py::Base::run"), Some("Exact"), "{out}");
  assert_ne!(edge(&out, "root.py::Root::run"), Some("Exact"), "{out}");
}

#[test]
fn a_class_tree_deeper_than_the_walk_makes_no_exact_call() {
  // `C17` overrides `m` seventeen levels below `C0`; the walk of the
  // subtypes stops before it, so it cannot say that none overrides `m`.
  let r = Repo::new();
  let mut src = String::from("class C0:\n    def m(self): pass\n");
  for i in 1..17 {
    src.push_str(&format!("class C{i}(C{}):\n    pass\n", i - 1));
  }
  src.push_str("class C17(C16):\n    def m(self): pass\ndef go(x: C0):\n    x.m()\n");
  src.push_str("def up(x: C17):\n    x.m()\n");
  r.write("m.py", &src);
  let out = callees(&r, "go");
  assert_ne!(edge(&out, "m.py::C0::m"), Some("Exact"), "{out}");
  assert_eq!(edge(&out, "[unresolved] m"), Some("Ambiguous"), "{out}");
  // The receiver's own method is the nearest, however deep its ancestors.
  let out = callees(&r, "up");
  assert_eq!(edge(&out, "m.py::C17::m"), Some("Exact"), "{out}");
}

#[test]
fn a_subtype_through_a_renamed_import_makes_no_exact_call() {
  // `Child(Parent)` extends `Base` under the name its file imports it by,
  // so the subtypes of `Base` miss `Child`'s override of `m`, and
  // `Grand`'s below it. An unrelated `Parent` elsewhere changes nothing.
  let r = Repo::new();
  r.write("p.py", "class Parent:\n    pass\n");
  r.write(
    "base.py",
    "class Base:\n    def m(self): pass\n    def n(self): pass\n",
  );
  r.write(
    "child.py",
    "from base import Base as Parent\nclass Child(Parent):\n    def m(self): pass\n",
  );
  r.write(
    "use.py",
    "from base import Base\ndef go(x: Base):\n    x.m()\ndef go2(x: Base):\n    x.n()\n",
  );
  let out = callees(&r, "go");
  assert_ne!(edge(&out, "base.py::Base::m"), Some("Exact"), "{out}");
  r.write(
    "child.py",
    "from base import Base as Parent\nclass Child(Parent):\n    pass\n",
  );
  r.write(
    "grand.py",
    "from child import Child\nclass Grand(Child):\n    def m(self): pass\n",
  );
  let out = callees(&r, "go");
  assert_ne!(edge(&out, "base.py::Base::m"), Some("Exact"), "{out}");
  // No subtype defines `n`.
  let out = callees(&r, "go2");
  assert_eq!(edge(&out, "base.py::Base::n"), Some("Exact"), "{out}");
  // The Rust form: `impl Parent for Child` after `use crate::base::Base as Parent;`.
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub mod base;\npub mod child;\npub mod user;\n",
  );
  r.write("src/base.rs", "pub trait Base {\n    fn m(&self) {}\n}\n");
  r.write(
    "src/child.rs",
    "use crate::base::Base as Parent;\npub struct Child;\nimpl Parent for Child {\n    fn m(&self) {}\n}\n",
  );
  r.write(
    "src/user.rs",
    "use crate::base::Base;\npub fn rgo(x: &dyn Base) {\n    x.m();\n}\n",
  );
  let out = callees(&r, "rgo");
  assert_ne!(edge(&out, "src/base.rs::Base::m"), Some("Exact"), "{out}");
}

#[test]
fn a_subtype_through_two_renamed_imports_makes_no_exact_call() {
  // `Mid(P)` extends `Base` under the name its import gives it, and
  // `Leaf(Q)` extends `Mid` the same way and overrides `run`: an `x: Base`
  // may be a `Leaf`. The answer is the one without the type.
  let r = Repo::new();
  r.write("base.py", "class Base:\n    def run(self):\n        pass\n");
  r.write(
    "mid.py",
    "from base import Base as P\n\nclass Mid(P):\n    pass\n",
  );
  r.write(
    "leaf.py",
    "from mid import Mid as Q\n\nclass Leaf(Q):\n    def run(self):\n        pass\n",
  );
  r.write(
    "main.py",
    "from base import Base\n\ndef go(x: Base):\n    x.run()\n",
  );
  let out = callees(&r, "go");
  assert_eq!(edge(&out, "base.py::Base::run"), Some("Inferred"), "{out}");
  // With `Leaf`'s `run` gone, no subtype overrides it.
  r.write(
    "leaf.py",
    "from mid import Mid as Q\n\nclass Leaf(Q):\n    pass\n",
  );
  let out = callees(&r, "go");
  assert_eq!(edge(&out, "base.py::Base::run"), Some("Exact"), "{out}");
}

#[test]
fn a_base_under_an_import_alias_is_not_the_project_type_of_that_name() {
  // `Child(Parent)` extends `Base`, which its file imports as `Parent`;
  // the project's own `Parent` is another class. The walk does not look
  // the base up by the name as written, and the call keeps the answer it
  // has without the type.
  let r = Repo::new();
  r.write("base.py", "class Base:\n    def run(self):\n        pass\n");
  r.write(
    "parent.py",
    "class Parent:\n    def run(self):\n        pass\n",
  );
  r.write(
    "child.py",
    "from base import Base as Parent\n\nclass Child(Parent):\n    pass\n",
  );
  r.write(
    "main.py",
    "from child import Child\n\ndef go(x: Child):\n    x.run()\n",
  );
  let out = callees(&r, "go");
  assert_eq!(edge(&out, "parent.py::Parent::run"), None, "{out}");
  assert_eq!(edge(&out, "base.py::Base::run"), Some("Inferred"), "{out}");
  // The Rust form: `impl Parent for Child` after `use crate::base::Base as
  // Parent;`, beside a project trait `Parent`.
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub mod base;\npub mod parent;\npub mod child;\npub mod user;\n",
  );
  r.write("src/base.rs", "pub trait Base {\n    fn m(&self) {}\n}\n");
  r.write(
    "src/parent.rs",
    "pub trait Parent {\n    fn m(&self) {}\n}\n",
  );
  r.write(
    "src/child.rs",
    "use crate::base::Base as Parent;\npub struct Child;\nimpl Parent for Child {}\n",
  );
  r.write(
    "src/user.rs",
    "use crate::child::Child;\npub fn rgo(x: Child) {\n    x.m();\n}\n",
  );
  let out = callees(&r, "rgo");
  assert_eq!(edge(&out, "src/parent.rs::Parent::m"), None, "{out}");
  assert_eq!(
    edge(&out, "src/base.rs::Base::m"),
    Some("Inferred"),
    "{out}"
  );
}

#[test]
fn a_class_of_a_base_no_project_type_has_keeps_another_type_s_call_exact() {
  // `Other` extends `Exception` and `Dict`, which no project type has, one
  // of them through a renamed import, and is no subtype of `Base`: its `m`
  // leaves `x.m()` an `Exact` call to `Base::m`.
  let r = Repo::new();
  r.write("base.py", "class Base:\n    def m(self): pass\n");
  r.write(
    "other.py",
    "from typing import Dict as D\nclass Other(Exception, D):\n    def m(self): pass\n",
  );
  r.write(
    "use.py",
    "from base import Base\nimport other\ndef go(x: Base):\n    x.m()\n",
  );
  let out = callees(&r, "go");
  assert_eq!(edge(&out, "base.py::Base::m"), Some("Exact"), "{out}");
}

#[test]
fn a_typescript_interface_s_signature_makes_no_exact_call() {
  // `A extends B implements Runner`: the nearest level `{B, Runner}` has
  // `run` only as the interface's signature, which has no body. The value
  // runs `X.run`, which `B` inherits.
  let r = Repo::new();
  r.write("x.ts", "export class X {\n  run(): void {}\n}\n");
  r.write(
    "b.ts",
    "import { X } from './x';\nexport class B extends X {}\n",
  );
  r.write("i.ts", "export interface Runner {\n  run(): void;\n}\n");
  r.write(
    "a.ts",
    "import { B } from './b';\nimport { Runner } from './i';\n\
     export class A extends B implements Runner {\n  go(): void {\n    this.run();\n  }\n}\n\
     export function useA(a: A): void {\n  a.run();\n}\n",
  );
  let out = callees(&r, "A.go");
  assert_ne!(edge(&out, "i.ts::Runner::run"), Some("Exact"), "{out}");
  let out = callees(&r, "useA");
  assert_ne!(edge(&out, "i.ts::Runner::run"), Some("Exact"), "{out}");
  let out = callers(&r, "X.run");
  assert!(out.contains("a.ts:5"), "{out}");
  assert!(out.contains("a.ts:9"), "{out}");
  // A class that has the method itself still decides the call.
  r.write(
    "c.ts",
    "import { Runner } from './i';\n\
     export class C implements Runner {\n  run(): void {}\n}\n\
     export function useC(c: C): void {\n  c.run();\n}\n",
  );
  let out = callees(&r, "useC");
  assert_eq!(edge(&out, "c.ts::C::run"), Some("Exact"), "{out}");
}

#[test]
fn a_python_protocol_s_method_an_explicit_subclass_inherits_stays_exact() {
  // An explicit subclass of a `Protocol` inherits the method's body, so
  // the call reaches it.
  let r = Repo::new();
  r.write(
    "m.py",
    "from typing import Protocol\nclass Runner(Protocol):\n    def run(self):\n        return 1\n\
     class A(Runner):\n    pass\ndef go(a: A):\n    a.run()\n",
  );
  let out = callees(&r, "go");
  assert_eq!(edge(&out, "m.py::Runner::run"), Some("Exact"), "{out}");
}

#[test]
fn a_python_subtype_s_other_base_makes_no_exact_call() {
  // `C(Mixin, A)` is a subtype of `A`, and its MRO reaches `Mixin.run`
  // first: an `x: A` may be a `C`, so `x.run()` is no `Exact` call to
  // `A::run`.
  let r = Repo::new();
  r.write(
    "m.py",
    "class A:\n    def run(self): pass\n    def own(self): pass\nclass Mixin:\n    def run(self): pass\n\
     class C(Mixin, A):\n    pass\ndef go(x: A):\n    x.run()\ndef go2(x: A):\n    x.own()\n",
  );
  let out = callees(&r, "go");
  assert_ne!(edge(&out, "m.py::A::run"), Some("Exact"), "{out}");
  let out = callers(&r, "Mixin.run");
  assert!(out.contains("m.py:9"), "{out}");
  // No other base has `own`.
  let out = callees(&r, "go2");
  assert_eq!(edge(&out, "m.py::A::own"), Some("Exact"), "{out}");
  // Rust and TypeScript have no MRO: a type with two bases changes nothing.
  r.write(
    "t.ts",
    "export class TA {\n  run(): void {}\n}\nexport interface TMixin {\n  run(): void;\n}\n\
     export class TC extends TA implements TMixin {}\n\
     export function tgo(x: TA): void {\n  x.run();\n}\n",
  );
  let out = callees(&r, "tgo");
  assert_eq!(edge(&out, "t.ts::TA::run"), Some("Exact"), "{out}");
}

#[test]
fn a_parameter_named_like_a_class_is_a_value_of_its_own_type() {
  // `Service` in `go` is the parameter of type `Other`, not the class:
  // `Service.work()` runs `Other.work`, not the static `Service.work`.
  let r = Repo::new();
  r.write(
    "a.ts",
    "export class Service { static work() {} }\nexport class Other { work() {} }\n\
     export function go(Service: Other) { Service.work(); }\n",
  );
  let out = callees(&r, "go");
  assert!(!out.contains("a.ts::Service::work"), "{out}");
  assert_eq!(edge(&out, "a.ts::Other::work"), Some("Exact"), "{out}");
  r.write(
    "m.py",
    "class PService:\n    @staticmethod\n    def work(): pass\nclass POther:\n    def work(self): pass\n\
     def pgo(PService: POther):\n    PService.work()\n",
  );
  let out = callees(&r, "pgo");
  assert!(!out.contains("m.py::PService::work"), "{out}");
  assert_eq!(edge(&out, "m.py::POther::work"), Some("Exact"), "{out}");
}

#[test]
fn a_rust_receiver_type_through_a_chain_of_uses_is_the_project_s() {
  // `Config` comes through `cfg`, which is `crate::config`: the type is
  // the project's, not one outside it.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub mod config;\npub mod app;\npub mod other;\n",
  );
  r.write(
    "src/config.rs",
    "pub struct Config;\nimpl Config { pub fn load(&self) {} }\n",
  );
  r.write(
    "src/other.rs",
    "pub struct Other;\nimpl Other { pub fn load(&self) {} }\n",
  );
  r.write(
    "src/app.rs",
    "use crate::config as cfg;\nuse cfg::Config;\npub fn go(c: Config) { c.load(); }\n",
  );
  let out = callers(&r, "Config.load");
  assert!(out.contains("src/app.rs:3"), "{out}");
  let out = callees(&r, "go");
  assert!(!out.contains("src/other.rs::Other::load"), "{out}");
  // A chain that starts outside the project stays outside it.
  r.write(
    "src/lib.rs",
    "pub mod config;\npub mod app;\npub mod other;\npub mod error;\npub mod io_user;\n",
  );
  r.write(
    "src/error.rs",
    "pub struct Error;\nimpl Error { pub fn kind(&self) {} }\n",
  );
  r.write(
    "src/io_user.rs",
    "use std::io as sio;\nuse sio::Error;\npub fn fail(e: Error) { e.kind(); }\n",
  );
  let out = callees(&r, "fail");
  assert!(!out.contains("src/error.rs::Error::kind"), "{out}");
}

#[test]
fn an_outside_type_s_project_subtype_keeps_the_methods_of_its_other_bases() {
  // `Child` extends the outside `External` and the project `Mixin`: an
  // `x: External` may be a `Child`, so `x.foo()` may run `Mixin.foo`.
  let r = Repo::new();
  r.write(
    "m.py",
    "from ext import External\n\nclass Mixin:\n    def foo(self): pass\n\n\
     class Child(Mixin, External):\n    pass\n\ndef go(x: External):\n    x.foo()\n",
  );
  let out = callers(&r, "Mixin.foo");
  assert_eq!(edge(&out, "m.py:10"), Some("Inferred"), "{out}");
  r.write(
    "t.ts",
    "import { TExternal } from \"ext\";\nexport class TMixin { tfoo() {} }\n\
     export class TChild extends TMixin implements TExternal {}\n\
     export function tgo(x: TExternal) { x.tfoo(); }\n",
  );
  let out = callers(&r, "TMixin.tfoo");
  assert_eq!(edge(&out, "t.ts:4"), Some("Inferred"), "{out}");
  // A Rust `dyn Write` has only `Write`'s methods: the other trait of its
  // implementor adds no candidate, so the answer does not change.
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub trait Other { fn foo(&self); }\npub struct Sink;\nimpl std::io::Write for Sink {\n    \
     fn write(&mut self, b: &[u8]) -> std::io::Result<usize> { Ok(b.len()) }\n    \
     fn flush(&mut self) -> std::io::Result<()> { Ok(()) }\n}\n\
     impl Other for Sink { fn foo(&self) {} }\npub fn rgo(w: &dyn std::io::Write) { w.foo(); }\n",
  );
  let out = callees(&r, "rgo");
  assert_eq!(
    edge(&out, "src/lib.rs::Sink::foo"),
    Some("Inferred"),
    "{out}"
  );
}

#[test]
fn a_rust_impl_for_an_outside_type_named_like_a_project_type_keeps_its_methods() {
  // The project has a `struct Path` and an `impl PathExt for
  // std::path::Path`: `p.ext()` on a `std::path::Path` may run
  // `PathExt::ext`.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub mod ext;\npub mod other;\npub mod user;\n",
  );
  r.write(
    "src/other.rs",
    "pub struct Path;\nimpl Path { pub fn new() -> Path { Path } }\n",
  );
  r.write(
    "src/ext.rs",
    "pub trait PathExt { fn ext(&self); }\nimpl PathExt for std::path::Path { fn ext(&self) {} }\n",
  );
  r.write(
    "src/user.rs",
    "use crate::ext::PathExt;\npub fn go(p: &std::path::Path) { p.ext(); }\n",
  );
  let out = callers(&r, "PathExt.ext");
  assert_eq!(edge(&out, "src/user.rs:2"), Some("Ambiguous"), "{out}");
  // An `impl` written with a path takes the type's name, also with no
  // project `struct Path`.
  r.write("src/lib.rs", "pub mod ext;\npub mod user;\n");
  std::fs::remove_file(r.path().join("src/other.rs")).unwrap();
  let out = callers(&r, "PathExt.ext");
  assert_eq!(edge(&out, "src/user.rs:2"), Some("Ambiguous"), "{out}");
  r.write(
    "src/lib.rs",
    "pub mod ext;\npub mod other;\npub mod user;\n",
  );
  r.write(
    "src/other.rs",
    "pub struct Path;\nimpl Path { pub fn new() -> Path { Path } }\n",
  );
  // The same with the outside type imported by name (`impl_Path`).
  r.write(
    "src/ext.rs",
    "use std::path::Path;\npub trait PathExt { fn ext(&self); }\nimpl PathExt for Path { fn ext(&self) {} }\n",
  );
  let out = callers(&r, "PathExt.ext");
  assert_eq!(edge(&out, "src/user.rs:2"), Some("Ambiguous"), "{out}");
}

#[test]
fn a_block_local_named_like_a_class_does_not_change_the_call_after_the_block() {
  // The class `Service` binds the name in the module, so the `const
  // Service` in the `if` block gives no type after the block: the call on
  // line 6 runs the static `Service.work`, not `Other.work`.
  let r = Repo::new();
  r.write(
    "a.ts",
    "export class Service { static work() {} }\nexport class Other { work() {} }\n\
     declare const c: boolean;\nexport function go() {\n\
     \x20 if (c) { const Service = new Other(); Service.work(); }\n  Service.work();\n}\n\
     export abstract class Base { static work() {} }\nexport function ab() {\n\
     \x20 if (c) { const Base = new Other(); Base.work(); }\n  Base.work();\n}\n",
  );
  let row = |out: &str, line: &str| -> String {
    out
      .lines()
      .find(|l| l.trim_start().starts_with(line))
      .unwrap_or_else(|| panic!("no row {line}: {out}"))
      .to_string()
  };
  let out = callees(&r, "go");
  let after = row(&out, "a.ts:6 ");
  assert!(after.contains("a.ts::Service::work"), "{out}");
  assert_eq!(edge(&after, "a.ts::Service::work"), Some("Exact"), "{out}");
  let out = callers(&r, "Service.work");
  assert!(out.contains("a.ts::go"), "{out}");
  let out = callees(&r, "ab");
  let after = row(&out, "a.ts:11 ");
  assert!(after.contains("a.ts::Base::work"), "{out}");
  assert_eq!(edge(&after, "a.ts::Base::work"), Some("Exact"), "{out}");
}

#[test]
fn a_rust_type_renamed_from_outside_the_project_gives_no_type() {
  // `Shared` is `std::sync::Arc`, a wrapper that passes `x.work()` on to
  // the `Thing` it holds. A type renamed from outside the project gives no
  // type, so the call keeps main's answer: a possible call to each `work`.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub mod wrap;\nuse std::sync::Arc as Shared;\nuse std::path::PathBuf as P;\n\
     use crate::wrap::Wrapper as W;\n\
     pub struct Thing;\nimpl Thing {\n    pub fn work(&self) {}\n}\n\
     pub struct Other;\nimpl Other {\n    pub fn work(&self) {}\n}\n\
     pub fn shared(x: Shared<Thing>) {\n    x.work();\n}\n\
     pub fn renamed(x: P) {\n    x.work();\n}\n\
     pub fn wrapped(x: W<Thing>) {\n    x.work();\n}\n",
  );
  r.write(
    "src/wrap.rs",
    "pub struct Wrapper<T>(pub T);\nimpl<T> std::ops::Deref for Wrapper<T> {\n    \
     type Target = T;\n    fn deref(&self) -> &T {\n        &self.0\n    }\n}\n",
  );
  let out = callers(&r, "Thing.work");
  for site in ["src/lib.rs:14", "src/lib.rs:17", "src/lib.rs:20"] {
    assert!(out.contains(site), "{site}: {out}");
  }
  let out = callees(&r, "shared");
  assert_eq!(edge(&out, "[unresolved] work"), Some("Ambiguous"), "{out}");
}

#[test]
fn an_outside_type_s_subtype_through_an_import_alias_keeps_its_methods() {
  // `Child` extends `External` under the name `Parent` its import gives
  // it: an `x: External` may be a `Child`, so `x.work()` may run
  // `Child.work`, as it may without the alias.
  let r = Repo::new();
  r.write(
    "kids.py",
    "from vendor import External as Parent\n\nclass Child(Parent):\n    def work(self):\n        pass\n",
  );
  r.write(
    "main.py",
    "from vendor import External\n\ndef go(x: External):\n    x.work()\n",
  );
  let out = callers(&r, "Child.work");
  assert_eq!(edge(&out, "main.py:4"), Some("Ambiguous"), "{out}");
}

#[test]
fn an_outside_type_s_subtype_below_the_walk_s_cap_keeps_its_methods() {
  // `C17` overrides nothing: it adds `foo` eighteen levels below `list`.
  // An `x: list` may be a `C17`, so `x.foo()` may run `C17.foo`, however
  // deep the class tree.
  let r = Repo::new();
  let mut src = String::from("class C0(list):\n    pass\n");
  for i in 1..17 {
    src.push_str(&format!("class C{i}(C{}):\n    pass\n", i - 1));
  }
  src.push_str("class C17(C16):\n    def foo(self):\n        pass\n");
  r.write("chain.py", &src);
  r.write("main.py", "def go(x: list):\n    x.foo()\n");
  let out = callers(&r, "C17.foo");
  assert_eq!(edge(&out, "main.py:2"), Some("Ambiguous"), "{out}");
}

#[test]
fn a_typescript_base_under_an_import_alias_is_not_the_project_type_of_that_name() {
  // `Child extends Parent` extends `Base`, which its file imports as
  // `Parent`; the project's own `Parent` is another class. As in Python,
  // the walk does not decide above such a base, and the call keeps the
  // answer it has without the type.
  let r = Repo::new();
  r.write("base.ts", "export class Base {\n  run() {}\n}\n");
  r.write("parent.ts", "export class Parent {\n  run() {}\n}\n");
  r.write(
    "child.ts",
    "import { Base as Parent } from './base';\nexport class Child extends Parent {}\n",
  );
  r.write(
    "main.ts",
    "import { Child } from './child';\nexport function go(x: Child) {\n  x.run();\n}\n",
  );
  let out = callees(&r, "go");
  assert_eq!(edge(&out, "parent.ts::Parent::run"), None, "{out}");
  assert_eq!(edge(&out, "base.ts::Base::run"), Some("Inferred"), "{out}");
  // A default import names a class whose declared name the file does not
  // say: the same.
  r.write("base.ts", "export default class Base {\n  run() {}\n}\n");
  r.write(
    "child.ts",
    "import Parent from './base';\nexport class Child extends Parent {}\n",
  );
  let out = callees(&r, "go");
  assert_eq!(edge(&out, "parent.ts::Parent::run"), None, "{out}");
  assert_eq!(edge(&out, "base.ts::Base::run"), Some("Inferred"), "{out}");
  // An outside class under an alias: an `x: External` may be a `Kid`, so
  // `x.work()` may run `Kid.work`, as in Python.
  r.write(
    "kids.ts",
    "import { External as Parent } from 'vendor';\nexport class Kid extends Parent {\n  work() {}\n}\n",
  );
  r.write(
    "outside.ts",
    "import { External } from 'vendor';\nexport function ogo(x: External) {\n  x.work();\n}\n",
  );
  let out = callers(&r, "Kid.work");
  assert_eq!(edge(&out, "outside.ts:3"), Some("Ambiguous"), "{out}");
}

// ---------- A subtype whose base the tables cannot follow ----------

#[test]
fn a_python_subtype_the_tables_cannot_follow_makes_no_exact_call() {
  // Each `cN` overrides `rN` of `Base` through a base the tables do not
  // map to `Base`: a module-qualified re-export, a star import, a chain
  // of re-exports, a value alias, a direct re-export, a class declared in
  // a function. `r0` has no override.
  let r = Repo::new();
  r.write(
    "base.py",
    "class Base:\n    def r0(self): pass\n    def r1(self): pass\n    def r2(self): pass\n\
     \x20   def r3(self): pass\n    def r4(self): pass\n    def r5(self): pass\n\
     \x20   def r7(self): pass\n",
  );
  r.write("reexp.py", "from base import Base as Parent3\n");
  r.write("reexp2.py", "from reexp import Parent3 as Parent4\n");
  r.write(
    "c1.py",
    "import reexp\n\nclass C1(reexp.Parent3):\n    def r1(self): pass\n",
  );
  r.write(
    "c2.py",
    "from reexp import *\n\nclass C2(Parent3):\n    def r2(self): pass\n",
  );
  r.write(
    "c3.py",
    "from reexp2 import Parent4\n\nclass C3(Parent4):\n    def r3(self): pass\n",
  );
  r.write(
    "c4.py",
    "from base import Base\n\nAlias = Base\n\nclass C4(Alias):\n    def r4(self): pass\n",
  );
  r.write(
    "c5.py",
    "from reexp import Parent3\n\nclass C5(Parent3):\n    def r5(self): pass\n",
  );
  // A class declared inside a function.
  r.write(
    "c7.py",
    "def build():\n    from base import Base as Parent\n\n\
     \x20   class C7(Parent):\n        def r7(self): pass\n\n    return C7\n",
  );
  r.write(
    "use.py",
    "from base import Base\n\n\
     def u0(b: Base): b.r0()\ndef u1(b: Base): b.r1()\ndef u2(b: Base): b.r2()\n\
     def u3(b: Base): b.r3()\ndef u4(b: Base): b.r4()\ndef u5(b: Base): b.r5()\n\
     def u7(b: Base): b.r7()\n",
  );
  let out = callees(&r, "u0");
  assert_eq!(edge(&out, "Base::r0"), Some("Exact"), "{out}");
  for i in [1, 2, 3, 4, 5, 7] {
    let out = callees(&r, &format!("u{i}"));
    assert_ne!(
      edge(&out, &format!("Base::r{i}")),
      Some("Exact"),
      "u{i}: {out}"
    );
  }
}

#[test]
fn a_typescript_subtype_through_a_value_a_call_or_a_function_makes_no_exact_call() {
  let r = Repo::new();
  r.write(
    "base.ts",
    "export class Base {\n  r0(): void {}\n  r3(): void {}\n  r6(): void {}\n  r7(): void {}\n}\n",
  );
  // A class declared inside a function.
  r.write(
    "c7.ts",
    "import { Base } from './base';\n\
     export function build() {\n  class C7 extends Base {\n    r7(): void {}\n  }\n  return C7;\n}\n",
  );
  r.write(
    "c3.ts",
    "import { Base } from './base';\nconst Parent = Base;\n\
     export class C3 extends Parent {\n  r3(): void {}\n}\n",
  );
  r.write(
    "c6.ts",
    "import { Base } from './base';\n\
     function Mix<T extends new (...a: any[]) => object>(B: T) { return class extends B {}; }\n\
     export class C6 extends Mix(Base) {\n  r6(): void {}\n}\n",
  );
  r.write(
    "use.ts",
    "import { Base } from './base';\n\
     export function u0(b: Base): void { b.r0(); }\n\
     export function u3(b: Base): void { b.r3(); }\n\
     export function u6(b: Base): void { b.r6(); }\n\
     export function u7(b: Base): void { b.r7(); }\n",
  );
  let out = callees(&r, "u0");
  assert_eq!(edge(&out, "Base::r0"), Some("Exact"), "{out}");
  for i in [3, 6, 7] {
    let out = callees(&r, &format!("u{i}"));
    assert_ne!(
      edge(&out, &format!("Base::r{i}")),
      Some("Exact"),
      "u{i}: {out}"
    );
  }
}

#[test]
fn a_project_class_named_like_an_unfollowable_python_base_makes_no_exact_call() {
  // `Parent3` in `c1.py` (through the module), `c2.py` (a star import)
  // and `c5.py` (an import from `reexp.py`) is `Base` by `reexp.py`'s
  // `from base import Base as Parent3`. `other.py` declares a class
  // `Parent3` too, which none of them imports: it does not make their base
  // a type the tables follow. `c6.py` imports `other`'s `Parent3` and stays
  // its subtype.
  let r = Repo::new();
  r.write(
    "base.py",
    "class Base:\n    def r0(self): pass\n    def r1(self): pass\n    def r2(self): pass\n\
     \x20   def r5(self): pass\n",
  );
  r.write("reexp.py", "from base import Base as Parent3\n");
  r.write("other.py", "class Parent3:\n    def r6(self): pass\n");
  r.write(
    "c1.py",
    "import reexp\n\nclass C1(reexp.Parent3):\n    def r1(self): pass\n",
  );
  r.write(
    "c2.py",
    "from reexp import *\n\nclass C2(Parent3):\n    def r2(self): pass\n",
  );
  r.write(
    "c5.py",
    "from reexp import Parent3\n\nclass C5(Parent3):\n    def r5(self): pass\n",
  );
  r.write(
    "c6.py",
    "from other import Parent3\n\nclass C6(Parent3):\n    def r6(self): pass\n",
  );
  r.write(
    "use.py",
    "from base import Base\nfrom other import Parent3\n\n\
     def u0(b: Base): b.r0()\ndef u1(b: Base): b.r1()\ndef u2(b: Base): b.r2()\n\
     def u5(b: Base): b.r5()\ndef u6(p: Parent3): p.r6()\n",
  );
  let out = callees(&r, "u0");
  assert_eq!(edge(&out, "Base::r0"), Some("Exact"), "{out}");
  for i in [1, 2, 5] {
    let out = callees(&r, &format!("u{i}"));
    assert_ne!(
      edge(&out, &format!("Base::r{i}")),
      Some("Exact"),
      "u{i}: {out}"
    );
  }
  // `C6` overrides `r6` of `other`'s `Parent3`, which the tables follow.
  let out = callees(&r, "u6");
  assert_ne!(edge(&out, "Parent3::r6"), Some("Exact"), "{out}");
}

#[test]
fn a_typescript_base_a_re_export_renames_makes_no_exact_call() {
  // `Parent3` in `c1.ts` (imported from `reexp.ts`), `c2.ts` (from
  // `reexp2.ts`, which re-exports `reexp.ts` with `export *`), `c5.ts`
  // (`ns.Parent3` after `import * as ns from './reexp'`), `c8.ts` (`P`
  // after `import { Parent3 as P } from './reexp'`) and the class `make`
  // declares in `c6.ts` is `Base` by `reexp.ts`'s `export { Base as
  // Parent3 } from './base'`: a base the tables cannot follow, whether or
  // not a project class `Parent3` elsewhere shares its name. `c3.ts`
  // extends `Base` itself, `c4.ts` a class from a package and `c7.ts` the
  // builtin `Error`, beside imports from the project: those bases are
  // followed as before.
  let r = Repo::new();
  r.write(
    "base.ts",
    "export class Base {\n  r0(): void {}\n  r1(): void {}\n  r2(): void {}\n  r3(): void {}\n\
     \x20 r4(): void {}\n  r5(): void {}\n  r6(): void {}\n  r7(): void {}\n}\n",
  );
  r.write("reexp.ts", "export { Base as Parent3 } from './base';\n");
  r.write("reexp2.ts", "export * from './reexp';\n");
  r.write(
    "c1.ts",
    "import { Parent3 } from './reexp';\nexport class C1 extends Parent3 {\n  r1(): void {}\n}\n",
  );
  r.write(
    "c2.ts",
    "import { Parent3 } from './reexp2';\nexport class C2 extends Parent3 {\n  r2(): void {}\n}\n",
  );
  r.write(
    "c3.ts",
    "import { Base } from './base';\nexport class C3 extends Base {}\n",
  );
  r.write(
    "c4.ts",
    "import { Widget } from 'vendor';\nimport { Base } from './base';\n\
     export class C4 extends Widget {\n  r3(): void {}\n}\nexport const b = Base;\n",
  );
  r.write(
    "c5.ts",
    "import * as ns from './reexp';\nexport class C5 extends ns.Parent3 {\n  r5(): void {}\n}\n",
  );
  r.write(
    "c6.ts",
    "import { Parent3 } from './reexp';\n\
     export function make() {\n  class C6 extends Parent3 {\n    r6(): void {}\n  }\n  return C6;\n}\n",
  );
  r.write(
    "c7.ts",
    "import { Base } from './base';\n\
     export class C7 extends Error {\n  r4(): void {}\n}\nexport const b = Base;\n",
  );
  r.write(
    "c8.ts",
    "import { Parent3 as P } from './reexp';\nexport class C8 extends P {\n  r7(): void {}\n}\n",
  );
  let mut user = String::from("import { Base } from './base';\n");
  for i in 0..=7 {
    user.push_str(&format!(
      "export function u{i}(b: Base): void {{ b.r{i}(); }}\n"
    ));
  }
  r.write("use.ts", &user);
  let check = |r: &Repo| {
    for i in 0..=7 {
      let out = callees(r, &format!("u{i}"));
      let got = edge(&out, &format!("Base::r{i}"));
      if [0, 3, 4].contains(&i) {
        assert_eq!(got, Some("Exact"), "u{i}: {out}");
      } else {
        assert_ne!(got, Some("Exact"), "u{i}: {out}");
      }
    }
  };
  check(&r);
  // A project class `Parent3` that none of them imports.
  r.write("other.ts", "export class Parent3 {}\n");
  check(&r);
}

#[test]
fn a_local_class_whose_base_a_function_star_import_may_bind_makes_no_exact_call() {
  // `P` in `make` is `Base` by `from reexp import *` in the function
  // (Python 2 allows a star import there), which binds no name the
  // function's own table holds: the class may override `r1` of `Base`.
  let r = Repo::new();
  r.write(
    "base.py",
    "class Base:\n    def r0(self): pass\n    def r1(self): pass\n",
  );
  r.write("reexp.py", "from base import Base as P\n");
  r.write(
    "c.py",
    "def make():\n    from reexp import *\n    class C(P):\n        def r1(self): pass\n    return C\n",
  );
  r.write(
    "use.py",
    "from base import Base\n\ndef u0(b: Base): b.r0()\ndef u1(b: Base): b.r1()\n",
  );
  let out = callees(&r, "u0");
  assert_eq!(edge(&out, "Base::r0"), Some("Exact"), "{out}");
  let out = callees(&r, "u1");
  assert_ne!(edge(&out, "Base::r1"), Some("Exact"), "{out}");
}

#[test]
fn a_base_the_tables_cannot_follow_is_not_walked_up_by_name() {
  // `C1 extends Parent3` imports `Parent3` from `reexp.ts`, which
  // re-exports `Base` under that name: a base the tables cannot follow.
  // `c.r0()` on a `C1` reaches `Base::r0`, not the `r0` of the unrelated
  // `class Parent3` in `other.ts`, and without `other.ts` it is no less a
  // caller of `Base.r0`: the call keeps its candidates, as on main, also
  // for a builtin method name (`c.get()`), as the type is known. `c3`
  // extends `Base` itself and `c.r1()` is `C1`'s own method: both stay
  // `Exact`.
  let r = Repo::new();
  r.write(
    "base.ts",
    "export class Base {\n  r0(): void {}\n  r1(): void {}\n  get(): void {}\n}\n",
  );
  r.write("reexp.ts", "export { Base as Parent3 } from './base';\n");
  r.write(
    "c1.ts",
    "import { Parent3 } from './reexp';\nexport class C1 extends Parent3 {\n  r1(): void {}\n}\n",
  );
  r.write(
    "c3.ts",
    "import { Base } from './base';\nexport class C3 extends Base {}\n",
  );
  r.write("other.ts", "export class Parent3 {\n  r0(): void {}\n}\n");
  r.write(
    "v.ts",
    "import { C1 } from './c1';\nimport { C3 } from './c3';\n\
     export function v0(c: C1): void { c.r0(); }\n\
     export function v1(c: C1): void { c.r1(); }\n\
     export function v3(c: C3): void { c.r0(); }\n\
     export function v4(c: C1): void { c.get(); }\n",
  );
  let check = |r: &Repo| {
    let out = callees(r, "v0");
    assert_eq!(edge(&out, "Base::r0"), Some("Inferred"), "{out}");
    assert!(!out.contains("Parent3::r0"), "{out}");
    let out = callers(r, "Base.r0");
    assert!(out.lines().any(|l| l.contains("depth=1 v.ts::v0")), "{out}");
    let out = callers(r, "Base.get");
    assert!(out.lines().any(|l| l.contains("depth=1 v.ts::v4")), "{out}");
    let out = callees(r, "v1");
    assert_eq!(edge(&out, "C1::r1"), Some("Exact"), "{out}");
    let out = callees(r, "v3");
    assert_eq!(edge(&out, "Base::r0"), Some("Exact"), "{out}");
  };
  check(&r);
  std::fs::remove_file(r.path().join("other.ts")).unwrap();
  check(&r);
  // The same in Python, where `reexp.py` binds `Parent3` to `Base`.
  let r = Repo::new();
  r.write(
    "base.py",
    "class Base:\n    def r0(self): pass\n    def r1(self): pass\n    def get(self): pass\n",
  );
  r.write("reexp.py", "from base import Base as Parent3\n");
  r.write(
    "c1.py",
    "from reexp import Parent3\n\nclass C1(Parent3):\n    def r1(self): pass\n",
  );
  r.write(
    "c3.py",
    "from base import Base\n\nclass C3(Base):\n    pass\n",
  );
  r.write("other.py", "class Parent3:\n    def r0(self): pass\n");
  r.write(
    "v.py",
    "from c1 import C1\nfrom c3 import C3\n\n\
     def v0(c: C1): c.r0()\ndef v1(c: C1): c.r1()\ndef v3(c: C3): c.r0()\n\
     def v4(c: C1): c.get()\n",
  );
  let check = |r: &Repo| {
    let out = callees(r, "v0");
    assert_eq!(edge(&out, "Base::r0"), Some("Inferred"), "{out}");
    assert!(!out.contains("Parent3::r0"), "{out}");
    let out = callers(r, "Base.r0");
    assert!(out.lines().any(|l| l.contains("depth=1 v.py::v0")), "{out}");
    let out = callers(r, "Base.get");
    assert!(out.lines().any(|l| l.contains("depth=1 v.py::v4")), "{out}");
    let out = callees(r, "v1");
    assert_eq!(edge(&out, "C1::r1"), Some("Exact"), "{out}");
    let out = callees(r, "v3");
    assert_eq!(edge(&out, "Base::r0"), Some("Exact"), "{out}");
  };
  check(&r);
  std::fs::remove_file(r.path().join("other.py")).unwrap();
  check(&r);
}

#[test]
fn a_python_base_an_import_renames_is_a_project_type_only_where_its_file_declares_it() {
  // `P` in `c1.py` is `from reexp import Parent3 as P`, and `reexp.py`
  // binds `Parent3` to `Base`: a base the tables cannot follow, though an
  // unrelated `other.py` declares a class `Parent3`. `c6.py` imports
  // `other`'s `Parent3` as `Q` and stays its subtype, so it overrides no
  // method of `Base`.
  let r = Repo::new();
  r.write(
    "base.py",
    "class Base:\n    def r0(self): pass\n    def r1(self): pass\n    def r7(self): pass\n",
  );
  r.write("reexp.py", "from base import Base as Parent3\n");
  r.write("other.py", "class Parent3:\n    def r6(self): pass\n");
  r.write(
    "c1.py",
    "from reexp import Parent3 as P\n\nclass C1(P):\n    def r1(self): pass\n",
  );
  r.write(
    "c6.py",
    "from other import Parent3 as Q\n\nclass C6(Q):\n    def r6(self): pass\n    def r7(self): pass\n",
  );
  r.write(
    "use.py",
    "from base import Base\nfrom other import Parent3\n\n\
     def u0(b: Base): b.r0()\ndef u1(b: Base): b.r1()\ndef u6(p: Parent3): p.r6()\n\
     def u7(b: Base): b.r7()\n",
  );
  let out = callees(&r, "u0");
  assert_eq!(edge(&out, "Base::r0"), Some("Exact"), "{out}");
  let out = callees(&r, "u1");
  assert_eq!(edge(&out, "Base::r1"), Some("Inferred"), "{out}");
  let out = callees(&r, "u6");
  assert_ne!(edge(&out, "Parent3::r6"), Some("Exact"), "{out}");
  let out = callees(&r, "u7");
  assert_eq!(edge(&out, "Base::r7"), Some("Exact"), "{out}");
}

#[test]
fn a_python_base_name_a_file_binds_twice_is_one_the_tables_cannot_follow() {
  // `Parent` is `m.Other` by its import, then `Base` by `Parent = Base`:
  // `Child(Parent)` may be a subtype of either, so its `work` may
  // override `Base.work`. Without the assignment, `Child` extends
  // `Other` and the call on `Base` stays `Exact`.
  let r = Repo::new();
  r.write(
    "m.py",
    "class Base:\n    def work(self): pass\nclass Other:\n    def work(self): pass\n",
  );
  r.write(
    "f.py",
    "from m import Base\nfrom m import Other as Parent\nParent = Base\n\
     class Child(Parent):\n    def work(self): pass\n\n\
     def go(x: Base):\n    x.work()\n",
  );
  let out = callees(&r, "go");
  assert!(!out.contains("(Exact)"), "{out}");
  r.write(
    "f.py",
    "from m import Base\nfrom m import Other as Parent\n\
     class Child(Parent):\n    def work(self): pass\n\n\
     def go(x: Base):\n    x.work()\n",
  );
  let out = callees(&r, "go");
  assert_eq!(edge(&out, "Base::work"), Some("Exact"), "{out}");
}

/// A Python class chain `{prefix}0` … `{prefix}{n}` below `top`, each
/// class extending the next.
fn python_chain(prefix: &str, n: usize, top: &str) -> String {
  let mut out = format!("class {prefix}{n}({top}): pass\n");
  for i in (0..n).rev() {
    out.push_str(&format!("class {prefix}{i}({prefix}{}): pass\n", i + 1));
  }
  out
}

#[test]
fn an_ancestry_walk_its_cap_cuts_short_keeps_the_candidates() {
  // 20 levels between a type and the method: past the walk's cap of 16
  // an ancestor the walk does not see may have it.
  // A type outside the project: `Child(M0, External)` inherits `Root.foo`.
  let r = Repo::new();
  r.write(
    "a.py",
    &format!(
      "from vendor import External\n\nclass Root:\n    def foo(self): pass\n{}\
       class Child(M0, External): pass\n\ndef go(x: External):\n    x.foo()\n",
      python_chain("M", 20, "Root")
    ),
  );
  let out = callers(&r, "Root.foo");
  assert!(out.contains("a.py::go"), "{out}");
  // A project type with the method 20 levels up.
  let r = Repo::new();
  r.write(
    "a.py",
    &format!(
      "class Root:\n    def foo(self): pass\n{}\ndef go(x: L0):\n    x.foo()\n",
      python_chain("L", 20, "Root")
    ),
  );
  let out = callees(&r, "go");
  assert_eq!(edge(&out, "Root::foo"), Some("Inferred"), "{out}");
  // A subtype `C(Mixin, A)` whose `Mixin` reaches `X.run` 20 levels up:
  // Python's MRO runs `X.run` for a `C`, so `x.run()` on an `A` is not
  // `A.run` for sure.
  let r = Repo::new();
  r.write(
    "a.py",
    &format!(
      "class X:\n    def run(self): pass\n{}class Mixin(N0): pass\n\
       class A:\n    def run(self): pass\nclass C(Mixin, A): pass\n\n\
       def go(x: A):\n    x.run()\n",
      python_chain("N", 20, "X")
    ),
  );
  let out = callees(&r, "go");
  assert!(!out.contains("(Exact)"), "{out}");
}

#[test]
fn a_python_receiver_type_is_a_project_type_only_where_its_import_s_file_declares_it() {
  // `reexp.py` binds `Parent` to `Base`, and an unrelated `other.py`
  // declares a class `Parent`: `x: Parent` after `from reexp import
  // Parent` is no `other.Parent`, also under `as P` and as a
  // construction. Without the rename it is `Base`, as before.
  for user in [
    "from reexp import Parent\n\ndef go(x: Parent):\n    x.run()\n",
    "from reexp import Parent as P\n\ndef go(x: P):\n    x.run()\n",
    "from reexp import Parent\n\ndef go():\n    x = Parent()\n    x.run()\n",
  ] {
    let r = Repo::new();
    r.write("base.py", "class Base:\n    def run(self): pass\n");
    r.write("reexp.py", "from base import Base as Parent\n");
    r.write("other.py", "class Parent:\n    def run(self): pass\n");
    r.write("use.py", user);
    let out = callees(&r, "go");
    assert!(!out.contains("other.py::Parent::run"), "{user}: {out}");
    let out = callers(&r, "Base.run");
    assert!(out.contains("use.py::go"), "{user}: {out}");
  }
}

// ---------- Review round on the rebased stack (aeroxy, #284) ----------

/// `lzma.py` only re-exports `LZMADecompressor` from a C module, and an
/// unrelated `zipfile.py` declares a class of that name.
fn lzma_project(r: &Repo, import: &str) {
  r.write(
    "lzma.py",
    "from _lzma import LZMACompressor, LZMADecompressor\n",
  );
  r.write(
    "zipfile.py",
    "class LZMADecompressor:\n    def decompress(self, data):\n        return data\n",
  );
  r.write(
    "test_lzma.py",
    &format!(
      "{import}\n\ndef go(lzd: LZMADecompressor):\n    lzd.decompress(b\"\")\n\ndef make():\n    lzd = LZMADecompressor()\n    lzd.decompress(b\"\")\n"
    ),
  );
}

#[test]
fn a_python_name_after_the_first_of_an_import_is_read_from_its_module() {
  // The type of the second name of `from lzma import A, B` comes from
  // `lzma.py` as the first's does: `lzma.py` does not declare it, so the
  // receiver has no project type, and `zipfile.py`'s class of that name is
  // not it (cpython's `test_lzma.py`).
  let r = Repo::new();
  lzma_project(&r, "from lzma import LZMACompressor, LZMADecompressor");
  for f in ["go", "make"] {
    let out = callees(&r, f);
    assert_ne!(
      edge(&out, "zipfile.py::LZMADecompressor::decompress"),
      Some("Exact"),
      "{f}: {out}"
    );
  }
  let out = callers(&r, "LZMADecompressor.decompress");
  assert!(out.contains("test_lzma.py::go"), "{out}");
  assert!(out.contains("test_lzma.py::make"), "{out}");
}

#[test]
fn a_python_name_first_or_alone_in_its_import_is_read_from_its_module() {
  // Guards for the fix above: the first name, and a name imported alone,
  // already came from their module.
  for import in [
    "from lzma import LZMADecompressor, LZMACompressor",
    "from lzma import LZMADecompressor",
  ] {
    let r = Repo::new();
    lzma_project(&r, import);
    let out = callees(&r, "go");
    assert_ne!(
      edge(&out, "zipfile.py::LZMADecompressor::decompress"),
      Some("Exact"),
      "{import}: {out}"
    );
  }
}

#[test]
fn a_sibling_submodule_of_a_python_import_is_not_the_module_it_names() {
  // `from app import models, schemas` reads `models.User` from the package
  // `app/models/`, which only re-exports it. The sibling `app/schemas.py`
  // is another module, so its own `User` is not the receiver's type. The
  // same for `from a import X, b`, where `a/b.py` declares another `X`.
  let r = Repo::new();
  r.write("app/__init__.py", "");
  r.write("app/models/__init__.py", "from .user import User\n");
  r.write(
    "app/models/user.py",
    "class User:\n    def verify(self):\n        pass\n",
  );
  r.write(
    "app/schemas.py",
    "class User:\n    def verify(self):\n        pass\n",
  );
  r.write(
    "app/api.py",
    "from app import models, schemas\n\ndef handler(u: models.User):\n    u.verify()\n",
  );
  r.write(
    "app/api_rel.py",
    "from . import models, schemas\n\ndef handler_rel(u: models.User):\n    u.verify()\n",
  );
  for f in ["handler", "handler_rel"] {
    let out = callees(&r, f);
    assert_ne!(
      edge(&out, "app/schemas.py::User::verify"),
      Some("Exact"),
      "{f}: {out}"
    );
  }
  let r = Repo::new();
  r.write("a/__init__.py", "from c import X\n");
  r.write("a/b.py", "class X:\n    def run(self):\n        pass\n");
  r.write("c.py", "class X:\n    def run(self):\n        pass\n");
  r.write(
    "main.py",
    "from a import X, b\n\ndef go(x: X):\n    x.run()\n",
  );
  let out = callees(&r, "go");
  assert_ne!(edge(&out, "a/b.py::X::run"), Some("Exact"), "{out}");
}

#[test]
fn a_python_module_named_like_a_name_it_declares_is_not_its_own_submodule() {
  // `from foo import foo, T`: `foo` is a function of `foo.py`, not a
  // submodule `foo/foo.py`, so its edge is the module's own file, and that
  // file takes `T` from a package outside the project. The unrelated
  // `bar.py::T` is not the receiver's type. The same with a relative import
  // inside a package, and with `foo` second.
  for (files, main) in [
    (
      vec![(
        "foo.py",
        "from extpkg import T\n\ndef foo():\n    return 1\n",
      )],
      (
        "main.py",
        "from foo import foo, T\n\ndef run(t: T):\n    t.m()\n",
      ),
    ),
    (
      vec![(
        "foo.py",
        "from extpkg import T\n\ndef foo():\n    return 1\n",
      )],
      (
        "main.py",
        "from foo import T, foo\n\ndef run(t: T):\n    t.m()\n",
      ),
    ),
    (
      vec![
        ("pkg/__init__.py", ""),
        (
          "pkg/foo.py",
          "from extpkg import T\n\ndef foo():\n    return 1\n",
        ),
      ],
      (
        "pkg/main.py",
        "from .foo import foo, T\n\ndef run(t: T):\n    t.m()\n",
      ),
    ),
  ] {
    let r = Repo::new();
    r.write("bar.py", "class T:\n    def m(self):\n        return 1\n");
    for (f, src) in &files {
      r.write(f, src);
    }
    r.write(main.0, main.1);
    let out = callees(&r, "run");
    assert_ne!(
      edge(&out, "bar.py::T::m"),
      Some("Exact"),
      "{}: {out}",
      main.1
    );
  }
}

#[test]
fn a_python_type_read_through_an_imported_submodule_is_not_from_the_parent_s_file() {
  // `from app import models, helper` binds `models` to the submodule
  // `app/models.py`, so `models.User` is the `User` that file names (here
  // from a package outside the project), not the one `app/__init__.py`
  // declares beside `helper`. The same with the submodule last.
  for import in ["models, helper", "helper, models"] {
    let r = Repo::new();
    r.write(
      "app/__init__.py",
      "class User:\n    def verify(self):\n        return 1\n\ndef helper():\n    return 2\n",
    );
    r.write("app/models.py", "from real import User\n");
    r.write(
      "main.py",
      &format!("from app import {import}\n\ndef run(u: models.User):\n    u.verify()\n"),
    );
    let out = callees(&r, "run");
    assert_ne!(
      edge(&out, "app/__init__.py::User::verify"),
      Some("Exact"),
      "{import}: {out}"
    );
  }
}

#[test]
fn a_python_type_s_method_comes_from_the_type_the_import_names_not_from_its_namesake() {
  // `app/config.py` declares `Config(BaseConfig)` with no `load`, and an
  // unrelated `tools/config.py` declares another `Config` with `load`. The
  // receiver's type is `app.config.Config`, so the call is not `Exact` to
  // `tools/config.py`'s method of a class that only shares the name.
  let r = Repo::new();
  r.write("app/__init__.py", "");
  r.write("tools/__init__.py", "");
  r.write(
    "app/base.py",
    "class BaseConfig:\n    def load(self):\n        return 1\n",
  );
  r.write(
    "app/config.py",
    "from app.base import BaseConfig\n\nclass Config(BaseConfig):\n    pass\n",
  );
  r.write(
    "tools/config.py",
    "class Config:\n    def load(self):\n        return 2\n",
  );
  r.write(
    "main.py",
    "from app.config import Config\n\ndef go(c: Config):\n    c.load()\n",
  );
  let out = callees(&r, "go");
  assert_ne!(
    edge(&out, "tools/config.py::Config::load"),
    Some("Exact"),
    "{out}"
  );
}

/// A project `File` with `as_raw_fd`, and `use std::fs::File;` in
/// `src/reaper.rs`; `root` adds lines to `src/lib.rs`.
fn std_module_project(r: &Repo, root: &str) {
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    &format!("pub mod fs;\npub mod reaper;\n{root}"),
  );
  r.write("src/fs/mod.rs", "pub mod file;\npub use file::File;\n");
  r.write(
    "src/fs/file.rs",
    "pub struct File;\n\nimpl File {\n    pub fn as_raw_fd(&self) -> i32 {\n        0\n    }\n}\n",
  );
  r.write(
    "src/reaper.rs",
    "use std::fs::File;\nuse std::os::fd::AsRawFd;\n\npub fn go(f: &File) -> i32 {\n    f.as_raw_fd()\n}\n",
  );
}

#[test]
fn a_project_module_named_std_does_not_make_std_a_project_path() {
  // tokio has `src/loom/std/`. A module named `std` anywhere in the tree
  // does not make `use std::fs::File;` a project type: the call is not
  // `Exact` to the project's `File::as_raw_fd`, and stays a possible
  // caller of it.
  for (root, extra) in [("pub(crate) mod loom;\n", true), ("mod std {}\n", false)] {
    let r = Repo::new();
    std_module_project(&r, root);
    if extra {
      r.write("src/loom/mod.rs", "pub(crate) mod std;\n");
      r.write("src/loom/std/mod.rs", "pub(crate) mod sys {}\n");
    }
    let out = callees(&r, "go");
    assert_ne!(
      edge(&out, "src/fs/file.rs::File::as_raw_fd"),
      Some("Exact"),
      "{root}: {out}"
    );
    let out = callers(&r, "File.as_raw_fd");
    assert!(out.contains("src/reaper.rs::go"), "{root}: {out}");
  }
}

#[test]
fn a_module_named_core_that_the_caller_s_file_declares_is_the_project_s() {
  // `pub mod core;` in `src/lib.rs` makes `core::Thing` there the
  // project's type, as `pub mod std;` does for `std::Mutexx` in
  // `src/loom/mod.rs`: the call keeps its project method, also for a
  // builtin method name.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub mod core;\npub mod loom;\n\npub fn go(y: core::Thing) -> usize {\n    y.len()\n}\n",
  );
  r.write(
    "src/core.rs",
    "pub struct Thing;\n\nimpl Thing {\n    pub fn len(&self) -> usize {\n        0\n    }\n}\n",
  );
  r.write(
    "src/loom/mod.rs",
    "pub mod std;\n\npub fn in_loom(m: std::Mutexx) -> usize {\n    m.len()\n}\n",
  );
  r.write(
    "src/loom/std.rs",
    "pub struct Mutexx;\n\nimpl Mutexx {\n    pub fn len(&self) -> usize {\n        0\n    }\n}\n",
  );
  let out = callers(&r, "Thing.len");
  assert!(out.contains("depth=1 src/lib.rs::go"), "{out}");
  let out = callers(&r, "Mutexx.len");
  assert!(out.contains("depth=1 src/loom/mod.rs::in_loom"), "{out}");
  // The same for an inline module.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "mod core {\n    pub struct T;\n    impl T {\n        pub fn len(&self) -> usize {\n            0\n        }\n    }\n}\n\npub fn g(t: core::T) -> usize {\n    t.len()\n}\n",
  );
  let out = callers(&r, "T.len");
  assert!(out.contains("depth=1 src/lib.rs::g"), "{out}");
}

#[test]
fn a_python_name_the_module_holds_is_read_from_its_file_also_when_dotted() {
  // `m.B` after `from pkg import helper, m`, where `pkg/__init__.py` binds
  // `m` to a package outside the project: the module's own file says the
  // type is not the project's `other.py::B`. The same for a class head
  // (`Outer.B`, with `Outer` from outside).
  let r = Repo::new();
  r.write(
    "pkg/__init__.py",
    "import extlib as m\nfrom extlib import Outer\n\ndef helper():\n    return 1\n",
  );
  r.write(
    "other.py",
    "class B:\n    def go(self):\n        return 3\n\nclass Outer:\n    class B:\n        def go2(self):\n            return 1\n",
  );
  r.write(
    "main.py",
    "from pkg import helper, m, Outer\n\ndef run(x: m.B):\n    x.go()\n\ndef run2(x: Outer.B):\n    x.go2()\n",
  );
  for (f, target) in [
    ("run", "other.py::B::go"),
    ("run2", "other.py::Outer::B::go2"),
  ] {
    let out = callees(&r, f);
    assert_ne!(edge(&out, target), Some("Exact"), "{f}: {out}");
  }
  // A class the module declares, read through its first name after another
  // name of the import, stays `Exact`.
  let r = Repo::new();
  r.write(
    "m.py",
    "class Outer:\n    class Inner:\n        def work(self):\n            return 1\n\ndef helper():\n    return 2\n",
  );
  r.write(
    "other.py",
    "class Inner:\n    def work(self):\n        return 3\n",
  );
  r.write(
    "main.py",
    "from m import helper, Outer\n\ndef run(x: Outer.Inner):\n    x.work()\n",
  );
  let out = callees(&r, "run");
  assert_eq!(
    edge(&out, "m.py::Outer::Inner::work"),
    Some("Exact"),
    "{out}"
  );
}

#[test]
fn a_python_project_folder_named_like_a_module_is_not_its_package() {
  // The project's root folder is `foo/`, and `from foo import foo, T`
  // reads the module `foo.py` (or the package `foo/__init__.py`) in it:
  // the folder above is not a package `foo`, so `foo.py` is not a
  // submodule of itself.
  for module in ["foo.py", "foo/__init__.py"] {
    let r = Repo::new();
    r.write(
      &format!("foo/{module}"),
      "from extpkg import T\n\ndef foo():\n    return 1\n",
    );
    r.write(
      "foo/bar.py",
      "class T:\n    def m(self):\n        return 1\n",
    );
    // `foo/` is a repository of its own, so it is the project's root.
    std::fs::create_dir_all(r.path().join("foo/.git")).unwrap();
    r.write(
      "foo/main.py",
      "from foo import foo, T\n\ndef run(t: T):\n    t.m()\n",
    );
    let out = r.run_in(&r.path().join("foo"), &["callees", "run", "."]);
    let out = stdout(&out).replace('\\', "/");
    assert_ne!(edge(&out, "bar.py::T::m"), Some("Exact"), "{module}: {out}");
  }
}

// ---------- TypeScript: a type name is read from the file its import names ----------

#[test]
fn a_typescript_type_from_a_barrel_that_renames_it_is_not_a_namesake() {
  // `barrel.ts` has `export { Real as Alias } from "./real"`, and an
  // unrelated `other.ts` declares a class `Alias`: `x: Alias` from the
  // barrel is not `other.ts::Alias` (item 4 of the #284 review).
  let r = Repo::new();
  r.write("real.ts", "export class Real {\n  work() {}\n}\n");
  r.write("barrel.ts", "export { Real as Alias } from \"./real\";\n");
  r.write("other.ts", "export class Alias {\n  work() {}\n}\n");
  r.write(
    "main.ts",
    "import { Alias } from \"./barrel\";\nexport function go(x: Alias) {\n  x.work();\n}\n",
  );
  let out = callees(&r, "go");
  assert_ne!(edge(&out, "other.ts::Alias::work"), Some("Exact"), "{out}");
}

#[test]
fn a_typescript_type_the_imported_file_does_not_declare_is_not_a_namesake() {
  // `typescripts.ts` holds `Symbols` in a form the outline has no class
  // for, and another folder declares a class `Symbols`: the import names
  // the first file, so the class is not the receiver's type (the shape
  // from vscode in the #284 review).
  let r = Repo::new();
  r.write(
    "lib/typescripts.ts",
    "export namespace Symbols {\n  export function make() {}\n}\n",
  );
  r.write(
    "other/symbols.ts",
    "export class Symbols {\n  make() {}\n}\n",
  );
  r.write(
    "lib/main.ts",
    "import { Symbols } from \"./typescripts\";\nexport function go(x: Symbols) {\n  x.make();\n}\n",
  );
  let out = callees(&r, "go");
  assert_ne!(
    edge(&out, "other/symbols.ts::Symbols::make"),
    Some("Exact"),
    "{out}"
  );
}

#[test]
fn a_typescript_base_from_a_package_is_not_a_project_namesake() {
  // `import { Base } from "vendor"`, `class Child extends Base`, and an
  // unrelated project `class Base`: `c.run()` on a `Child` is not the
  // project's `Base::run` (item 5 of the #284 review).
  let r = Repo::new();
  r.write(
    "child.ts",
    "import { Base } from \"vendor\";\nexport class Child extends Base {}\n",
  );
  r.write("other.ts", "export class Base {\n  run() {}\n}\n");
  r.write(
    "main.ts",
    "import { Child } from \"./child\";\nexport function go(c: Child) {\n  c.run();\n}\n",
  );
  let out = callees(&r, "go");
  assert_ne!(edge(&out, "other.ts::Base::run"), Some("Exact"), "{out}");
}

#[test]
fn a_typescript_type_is_the_class_its_import_names_through_export_star() {
  // Two project classes `Svc`: the import, directly or through an
  // `export *` barrel, names one, so the call is that class's method.
  let r = Repo::new();
  r.write("a/svc.ts", "export class Svc {\n  run() {}\n}\n");
  r.write("b/svc.ts", "export class Svc {\n  run() {}\n}\n");
  r.write("a/index.ts", "export * from \"./svc\";\n");
  r.write(
    "main.ts",
    "import { Svc } from \"./a/svc\";\nexport function go(x: Svc) {\n  x.run();\n}\n",
  );
  r.write(
    "main2.ts",
    "import { Svc } from \"./a\";\nexport function go2(x: Svc) {\n  x.run();\n}\n",
  );
  for f in ["go", "go2"] {
    let out = callees(&r, f);
    assert_eq!(
      edge(&out, "a/svc.ts::Svc::run"),
      Some("Exact"),
      "{f}: {out}"
    );
  }
}

#[test]
fn a_rust_type_a_glob_from_outside_may_bring_in_is_not_a_project_namesake() {
  // `use std::path::*;` (or a dependency's `use vendor::*;`) and a project
  // `mine::Path` the file does not import: `p.is_file()` may be
  // `std::path::Path`'s, so it is not the project's (item 6 of the #284
  // review).
  for glob in ["std::path::*", "vendor::*"] {
    let r = Repo::new();
    r.write("Cargo.toml", CARGO);
    // A project module named `std` elsewhere (tokio's `src/loom/std/`)
    // does not make the caller's `std` the project's.
    r.write(
      "src/lib.rs",
      "pub mod mine;\npub mod user;\npub mod loom;\n",
    );
    r.write("src/loom/mod.rs", "pub mod std;\n");
    r.write("src/loom/std/mod.rs", "pub struct Mutex;\n");
    r.write(
      "src/mine.rs",
      "pub struct Path;\nimpl Path {\n    pub fn is_file(&self) -> bool {\n        true\n    }\n}\n",
    );
    r.write(
      "src/user.rs",
      &format!("use {glob};\npub fn go(p: &Path) -> bool {{\n    p.is_file()\n}}\n"),
    );
    let out = callees(&r, "go");
    assert_ne!(
      edge(&out, "src/mine.rs::Path::is_file"),
      Some("Exact"),
      "{glob}: {out}"
    );
  }
}

#[test]
fn a_rust_type_beside_a_glob_from_outside_stays_the_project_s_where_it_is_known() {
  // A project glob (`use crate::mine::*;`) brings in the project's type,
  // and a type of the caller's own file is that file's, also beside a glob
  // from outside.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write("src/lib.rs", "pub mod mine;\npub mod a;\n");
  r.write(
    "src/mine.rs",
    "pub struct Path;\nimpl Path {\n    pub fn is_file(&self) -> bool {\n        true\n    }\n}\n",
  );
  r.write(
    "src/a.rs",
    "use crate::mine::*;\npub fn by_glob(p: &Path) -> bool {\n    p.is_file()\n}\n",
  );
  let out = callees(&r, "by_glob");
  assert_eq!(
    edge(&out, "src/mine.rs::Path::is_file"),
    Some("Exact"),
    "{out}"
  );
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write("src/lib.rs", "pub mod b;\n");
  r.write(
    "src/b.rs",
    "use std::path::*;\npub struct Path;\nimpl Path {\n    pub fn is_file(&self) -> bool {\n        true\n    }\n}\n\
     pub fn own(p: &Path) -> bool {\n    p.is_file()\n}\n",
  );
  let out = callees(&r, "own");
  assert_eq!(
    edge(&out, "src/b.rs::Path::is_file"),
    Some("Exact"),
    "{out}"
  );
}

// ---------- Rust: a type is the project's only when its path is followed to its declaration ----------

const METHOD: &str = "impl T {\n    pub fn work(&self) {}\n}\n";

fn rust_type(name: &str) -> String {
  format!("pub struct {name};\n{}", METHOD.replace('T', name))
}

#[test]
fn a_rust_type_a_cfg_pair_of_globs_re_exports_is_not_one_of_them() {
  // tokio's `crate::loom`: `loom/mod.rs` globs `self::std::*` in one `cfg`
  // and `self::mocked::*` in another, and `std`'s inline `mod sync` binds
  // `Condvar` from the project in one `cfg` and from `std` in another.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write("src/lib.rs", "pub mod loom;\npub mod user;\n");
  r.write(
    "src/loom/mod.rs",
    "#[cfg(not(loom))]\nmod std;\n#[cfg(not(loom))]\npub(crate) use self::std::*;\n\
     #[cfg(loom)]\nmod mocked;\n#[cfg(loom)]\npub(crate) use self::mocked::*;\n",
  );
  r.write(
    "src/loom/std/mod.rs",
    "mod parking_lot;\npub(crate) mod sync {\n    #[cfg(feature = \"parking_lot\")]\n    \
     pub(crate) use crate::loom::std::parking_lot::Condvar;\n    \
     #[cfg(not(feature = \"parking_lot\"))]\n    pub(crate) use std::sync::Condvar;\n}\n",
  );
  r.write("src/loom/std/parking_lot.rs", &rust_type("Condvar"));
  r.write(
    "src/loom/mocked.rs",
    "pub(crate) mod sync {\n    pub(crate) use loom::sync::*;\n}\n",
  );
  r.write(
    "src/user.rs",
    "use crate::loom::sync::Condvar;\npub fn go(c: &Condvar) {\n    c.work();\n}\n",
  );
  let out = callees(&r, "go");
  assert_ne!(
    edge(&out, "src/loom/std/parking_lot.rs::Condvar::work"),
    Some("Exact"),
    "{out}"
  );
}

#[test]
fn a_rust_type_a_module_re_exports_from_a_submodule_is_that_type() {
  // `task/mod.rs` has `mod join_set; pub use join_set::JoinSet;`, and
  // another module declares a `JoinSet`: `use crate::task::JoinSet;`
  // names `task/join_set.rs`'s, by `use`, by a written path, and by the
  // crate's own name from an integration test.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub mod task;\npub mod other;\npub mod user;\n",
  );
  r.write(
    "src/task/mod.rs",
    "mod join_set;\npub use join_set::JoinSet;\n",
  );
  r.write("src/task/join_set.rs", &rust_type("JoinSet"));
  r.write("src/other.rs", &rust_type("JoinSet"));
  r.write(
    "src/user.rs",
    "use crate::task::JoinSet;\npub fn by_use(s: &JoinSet) {\n    s.work();\n}\n\
     pub fn by_path(s: &crate::task::JoinSet) {\n    s.work();\n}\n",
  );
  r.write(
    "tests/it.rs",
    "use x::task::JoinSet;\nfn by_crate(s: &JoinSet) {\n    s.work();\n}\n",
  );
  for f in ["by_use", "by_path", "by_crate"] {
    let out = callees(&r, f);
    assert_eq!(
      edge(&out, "src/task/join_set.rs::JoinSet::work"),
      Some("Exact"),
      "{f}: {out}"
    );
  }
}

#[test]
fn a_rust_type_by_the_crate_s_name_is_not_an_inline_module_s_namesake() {
  // `x::sync::RwLock` from an integration test, where `sync/mod.rs`
  // re-exports `rwlock::RwLock` and `loom/mocked.rs` declares its own
  // `mod sync { pub struct RwLock; }`: the path names `sync/rwlock.rs`'s.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write("src/lib.rs", "pub mod sync;\npub mod loom;\n");
  r.write("src/sync/mod.rs", "mod rwlock;\npub use rwlock::RwLock;\n");
  r.write("src/sync/rwlock.rs", &rust_type("RwLock"));
  r.write("src/loom/mod.rs", "pub mod mocked;\n");
  r.write(
    "src/loom/mocked.rs",
    &format!("pub mod sync {{\n{}}}\n", rust_type("RwLock")),
  );
  r.write(
    "tests/it.rs",
    "use x::sync::RwLock;\nfn by_crate(l: &RwLock) {\n    l.work();\n}\n",
  );
  let out = callees(&r, "by_crate");
  assert_ne!(
    edge(&out, "src/loom/mocked.rs::sync::RwLock::work"),
    Some("Exact"),
    "{out}"
  );
}

#[test]
fn a_rust_type_a_module_re_exports_from_outside_is_not_a_project_namesake() {
  // `mod a { pub use std::path::Path; }` and `a.rs`'s `pub use
  // std::path::Path;`: `crate::a::Path` names `std`'s, not a project
  // `Path` elsewhere.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write("src/lib.rs", "pub mod a;\npub mod b;\npub mod user;\n");
  r.write("src/a.rs", "pub use std::path::Path;\n");
  r.write("src/b.rs", &rust_type("Path"));
  r.write(
    "src/user.rs",
    "use crate::a::Path;\npub fn go(p: &Path) {\n    p.work();\n}\n",
  );
  let out = callees(&r, "go");
  assert_ne!(edge(&out, "src/b.rs::Path::work"), Some("Exact"), "{out}");
}

#[test]
fn a_rust_type_a_project_glob_brings_in_is_that_type() {
  // `use crate::task::*;` brings in `task/join_set.rs`'s `JoinSet`
  // through `task/mod.rs`'s re-export, beside another `JoinSet`.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub mod task;\npub mod other;\npub mod user;\n",
  );
  r.write(
    "src/task/mod.rs",
    "mod join_set;\npub use join_set::JoinSet;\n",
  );
  r.write("src/task/join_set.rs", &rust_type("JoinSet"));
  r.write("src/other.rs", &rust_type("JoinSet"));
  r.write(
    "src/user.rs",
    "use crate::task::*;\npub fn go(s: &JoinSet) {\n    s.work();\n}\n",
  );
  let out = callees(&r, "go");
  assert_eq!(
    edge(&out, "src/task/join_set.rs::JoinSet::work"),
    Some("Exact"),
    "{out}"
  );
}

#[test]
fn a_rust_type_re_exported_beside_an_inline_namesake_is_the_re_exported_one() {
  // `a.rs` re-exports `b.rs`'s `T` and declares another `T` in its inline
  // `mod inner`: `use crate::a::T;` names `b.rs`'s, and
  // `crate::a::inner::T` the inline one. And the mirror: `a2.rs` declares
  // a `T` and its inline `mod inner` re-exports `c.rs`'s.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub mod a;\npub mod a2;\npub mod b;\npub mod c;\npub mod user;\n",
  );
  r.write(
    "src/a.rs",
    &format!(
      "pub use crate::b::T;\npub mod inner {{\n{}}}\n",
      rust_type("T")
    ),
  );
  r.write("src/b.rs", &rust_type("T"));
  r.write("src/c.rs", &rust_type("T"));
  r.write(
    "src/a2.rs",
    &format!(
      "{}pub mod inner {{\n    pub use crate::c::T;\n}}\n",
      rust_type("T")
    ),
  );
  r.write(
    "src/user.rs",
    "use crate::a::T;\npub fn by_use(t: &T) {\n    t.work();\n}\n\
     pub fn mirror(t: &crate::a2::inner::T) {\n    t.work();\n}\n",
  );
  let out = callees(&r, "by_use");
  assert_ne!(
    edge(&out, "src/a.rs::inner::T::work"),
    Some("Exact"),
    "{out}"
  );
  let out = callees(&r, "mirror");
  assert_ne!(edge(&out, "src/a2.rs::T::work"), Some("Exact"), "{out}");
}

// ---------- Review 18 ----------

#[test]
fn a_rust_type_beside_a_glob_from_outside_keeps_main_s_caller() {
  // `use crate::types::*;` and `use std::io::prelude::*;`: `x.len()` on
  // `x: T` keeps main's `Inferred` row, though a name std also has.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write("src/lib.rs", "pub mod types;\npub mod user;\n");
  r.write(
    "src/types.rs",
    "pub struct T;\nimpl T {\n    pub fn len(&self) -> usize {\n        0\n    }\n}\n",
  );
  r.write(
    "src/user.rs",
    "use crate::types::*;\nuse std::io::prelude::*;\npub fn go(x: T) {\n    x.len();\n}\n",
  );
  let out = callees(&r, "go");
  assert!(edge(&out, "src/types.rs::T::len").is_some(), "{out}");
  assert_ne!(edge(&out, "src/types.rs::T::len"), Some("Exact"), "{out}");
}

#[test]
fn a_typescript_type_through_a_named_re_export_keeps_main_s_caller() {
  // `a/index.ts` has `export { Svc } from "./svc"`, which is not followed:
  // `x.get()` keeps a row to `a/svc.ts`, though a name builtins have.
  let r = Repo::new();
  r.write("a/svc.ts", "export class Svc {\n  get(): void {}\n}\n");
  r.write("a/index.ts", "export { Svc } from \"./svc\";\n");
  r.write(
    "main.ts",
    "import { Svc } from \"./a\";\nexport function go(x: Svc): void {\n  x.get();\n}\n",
  );
  let out = callees(&r, "go");
  assert!(edge(&out, "a/svc.ts::Svc::get").is_some(), "{out}");
}

#[test]
fn a_typescript_barrel_s_export_star_counts_after_its_own_import_of_the_file() {
  // The barrel imports `helper` from `./svc` before `export * from
  // "./svc"`; the dep graph keeps one edge per file, the first.
  let r = Repo::new();
  r.write(
    "a/svc.ts",
    "export class Svc {\n  get(): void {}\n}\nexport function helper(): void {}\n",
  );
  r.write("b/svc.ts", "export class Svc {\n  get(): void {}\n}\n");
  r.write(
    "a/index.ts",
    "import { helper } from \"./svc\";\nexport * from \"./svc\";\nhelper();\n",
  );
  r.write(
    "main.ts",
    "import { Svc } from \"./a\";\nexport function go(x: Svc): void {\n  x.get();\n}\n",
  );
  let out = callees(&r, "go");
  assert_eq!(edge(&out, "a/svc.ts::Svc::get"), Some("Exact"), "{out}");
}

#[test]
fn a_typescript_barrel_s_namespace_line_brings_in_no_name() {
  // `import * as other from "./other"` and `export * as other from
  // "./other"` bind the module under one name; neither re-exports `Svc`.
  for line in [
    "import * as other from \"./other\";\nexport const o = other;\n",
    "export * as other from \"./other\";\n",
  ] {
    let r = Repo::new();
    r.write("real.ts", "export class Real {\n  run(): void {}\n}\n");
    r.write("other.ts", "export class Svc {\n  run(): void {}\n}\n");
    r.write(
      "barrel.ts",
      &format!("{line}export {{ Real as Svc }} from \"./real\";\n"),
    );
    r.write(
      "main.ts",
      "import { Svc } from \"./barrel\";\nexport function go(x: Svc): void {\n  x.run();\n}\n",
    );
    let out = callees(&r, "go");
    assert_ne!(
      edge(&out, "other.ts::Svc::run"),
      Some("Exact"),
      "{line}{out}"
    );
  }
}

#[test]
fn a_python_dotted_import_binds_its_first_name_not_its_last() {
  // `import services.User` binds `services`; `User` is the one `from
  // models import helper, User` binds.
  let r = Repo::new();
  r.write("services/__init__.py", "");
  r.write(
    "services/User.py",
    "class User:\n    def save(self):\n        pass\n",
  );
  r.write(
    "models.py",
    "class User:\n    def save(self):\n        pass\n\ndef helper():\n    pass\n",
  );
  r.write(
    "main.py",
    "import services.User\nfrom models import helper, User\n\ndef run(u: User):\n    u.save()\n",
  );
  let out = callees(&r, "run");
  assert_ne!(
    edge(&out, "services/User.py::User::save"),
    Some("Exact"),
    "{out}"
  );
}

#[test]
fn a_python_name_a_package_declares_beside_a_submodule_of_its_name_is_the_package_s() {
  // `pkg/__init__.py` declares `class T` and `pkg/T.py` exists: `from pkg
  // import T, helper` reads the class, as Python takes the attribute
  // first.
  let r = Repo::new();
  r.write(
    "pkg/__init__.py",
    "class T:\n    def append(self):\n        return 1\n\ndef helper():\n    return 1\n",
  );
  r.write("pkg/T.py", "def other():\n    return 2\n");
  r.write(
    "main.py",
    "from pkg import T, helper\n\ndef r1(t: T):\n    t.append()\n",
  );
  let out = callees(&r, "r1");
  assert!(edge(&out, "pkg/__init__.py::T::append").is_some(), "{out}");
}

const LEN: &str =
  "impl T {\n    pub fn work(&self) {}\n    pub fn len(&self) -> usize {\n        0\n    }\n}\n";

#[test]
fn a_rust_type_a_glob_finds_beside_a_test_module_s_glob_keeps_main_s_caller() {
  // `use crate::types::*;`, and `use super::*;` in `mod tests`: the test
  // module's glob is not the file's.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write("src/lib.rs", "pub mod types;\npub mod user;\n");
  r.write("src/types.rs", &format!("pub struct T;\n{LEN}"));
  r.write(
    "src/user.rs",
    "use crate::types::*;\npub fn go(x: T) {\n    x.len();\n}\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn t() {\n        go(T);\n    }\n}\n",
  );
  let out = callees(&r, "go");
  assert!(edge(&out, "src/types.rs::T::len").is_some(), "{out}");
}

#[test]
fn a_rust_type_a_glob_finds_beside_an_enum_s_glob_keeps_main_s_caller() {
  // `use Kind::*;` brings in `Kind`'s variants, no type.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write("src/lib.rs", "pub mod types;\npub mod user;\n");
  r.write("src/types.rs", &format!("pub struct T;\n{LEN}"));
  r.write(
    "src/user.rs",
    "use crate::types::*;\nuse Kind::*;\npub enum Kind {\n    A,\n}\npub fn go(x: T, k: Kind) {\n    x.len();\n    match k {\n        A => {}\n    }\n}\n",
  );
  let out = callees(&r, "go");
  assert!(edge(&out, "src/types.rs::T::len").is_some(), "{out}");
}

#[test]
fn a_rust_type_a_module_re_exports_beside_a_prelude_s_re_export_keeps_main_s_caller() {
  // `lib.rs` has `pub use error::Error;` and `pub mod prelude { pub use
  // crate::Error; }`: both lead to `src/error.rs`.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub mod error;\npub mod user;\npub use error::Error;\npub mod prelude {\n    pub use crate::Error;\n}\n",
  );
  r.write(
    "src/error.rs",
    &format!("pub struct Error;\n{}", LEN.replace('T', "Error")),
  );
  r.write(
    "src/user.rs",
    "use crate::Error;\npub fn go(e: Error) {\n    e.len();\n}\npub fn go2(e: crate::prelude::Error) {\n    e.len();\n}\n",
  );
  for f in ["go", "go2"] {
    let out = callees(&r, f);
    assert!(
      edge(&out, "src/error.rs::Error::len").is_some(),
      "{f}: {out}"
    );
  }
}

#[test]
fn a_rust_type_past_many_globs_keeps_main_s_caller() {
  // `lib.rs` has 40 times `pub mod mN; pub use mN::*;`; `m3.rs` declares
  // `T`.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  let mut lib = String::from("pub mod user;\n");
  for i in 0..40 {
    lib.push_str(&format!("pub mod m{i};\npub use m{i}::*;\n"));
    let body = if i == 3 {
      format!("pub struct T;\n{LEN}")
    } else {
      rust_type(&format!("S{i}"))
    };
    r.write(&format!("src/m{i}.rs"), &body);
  }
  r.write("src/lib.rs", &lib);
  r.write(
    "src/user.rs",
    "use crate::T;\npub fn go(x: &T) -> usize {\n    x.len()\n}\n",
  );
  let out = callees(&r, "go");
  assert!(edge(&out, "src/m3.rs::T::len").is_some(), "{out}");
}

#[test]
fn a_rust_type_in_an_inline_module_is_not_read_from_the_file_s_scope() {
  // `super::T` in `mod tests` of `a.rs` is `a::T`; `T` and `self::T` in
  // `mod sub` are `sub::T`, whatever the file's `use` binds.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    &format!("pub mod a;\npub mod b;\npub mod other;\npub struct T;\n{LEN}"),
  );
  r.write(
    "src/a.rs",
    &format!("pub struct T;\n{}mod tests {{\n    pub fn go(x: super::T) {{\n        x.work();\n    }}\n}}\n", LEN.replace("0\n", "1\n")),
  );
  r.write("src/other.rs", &format!("pub struct T;\n{LEN}"));
  r.write(
    "src/b.rs",
    &format!("use crate::other::T;\npub mod sub {{\npub struct T;\n{LEN}pub fn inner(x: T) {{\n    x.work();\n}}\npub fn inner2(x: self::T) {{\n    x.work();\n}}\n}}\n"),
  );
  let out = callees(&r, "tests.go");
  assert_ne!(edge(&out, "src/lib.rs::T::work"), Some("Exact"), "{out}");
  for f in ["inner", "inner2"] {
    let out = callees(&r, &format!("sub.{f}"));
    assert_ne!(
      edge(&out, "src/other.rs::T::work"),
      Some("Exact"),
      "{f}: {out}"
    );
  }
}

#[test]
fn a_rust_type_followed_to_its_file_takes_no_impl_of_a_namesake() {
  // `d.rs` has `use crate::c::T; impl T { … }`: its methods are `c::T`'s,
  // not those of the `a::T` that `user.rs` follows to.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub mod a;\npub mod c;\npub mod d;\npub mod user;\n",
  );
  r.write(
    "src/a.rs",
    "pub struct T;\npub trait W {\n    fn work(&self) {}\n}\nimpl W for T {}\n",
  );
  r.write("src/c.rs", "pub struct T;\n");
  r.write(
    "src/d.rs",
    "use crate::c::T;\nimpl T {\n    pub fn work(&self) {}\n}\n",
  );
  r.write(
    "src/user.rs",
    "use crate::a::{T, W};\npub fn go(x: T) {\n    x.work();\n}\n",
  );
  let out = callees(&r, "go");
  assert_ne!(edge(&out, "src/d.rs::impl_T::work"), Some("Exact"), "{out}");
}

#[test]
fn a_typescript_base_no_import_binds_is_not_another_file_s_class() {
  // `class Child extends Error {}` with no import of `Error` extends the
  // global `Error`: an ES module sees another file's class only through an
  // import, so the project's unrelated `class Error` is not the base
  // (Greptile on #281, `receiver.rs:1428`).
  let r = Repo::new();
  r.write(
    "other.ts",
    "export class Error {\n  toString() {\n    return \"wrong\";\n  }\n}\n",
  );
  r.write(
    "child.ts",
    "class Child extends Error {}\nexport function go(x: Child) {\n  return x.toString();\n}\n",
  );
  let out = callees(&r, "go");
  assert_ne!(
    edge(&out, "other.ts::Error::toString"),
    Some("Exact"),
    "{out}"
  );
}

#[test]
fn a_typescript_base_a_declare_const_binds_is_not_another_file_s_class() {
  // `declare const Base: any;` binds the base in the file itself, so the
  // project's `class Base` in another file is not it.
  let r = Repo::new();
  r.write(
    "base.ts",
    "export class Root {\n  stop() {}\n}\nexport class Base extends Root {}\n",
  );
  r.write(
    "a.ts",
    "declare const Base: any;\nexport class Child extends Base {}\nexport function go(c: Child) {\n  c.stop();\n}\n",
  );
  let out = callees(&r, "go");
  assert_ne!(edge(&out, "base.ts::Root::stop"), Some("Exact"), "{out}");
}

#[test]
fn a_typescript_base_the_file_declares_stays_the_project_s() {
  // The guard: a base the caller's file declares is still that class.
  let r = Repo::new();
  r.write(
    "child.ts",
    "class Base {\n  run() {}\n}\nclass Child extends Base {}\nexport function go(c: Child) {\n  c.run();\n}\n",
  );
  let out = callees(&r, "go");
  assert_eq!(edge(&out, "child.ts::Base::run"), Some("Exact"), "{out}");
}

#[test]
fn a_typescript_barrel_s_named_re_export_of_the_name_keeps_main_s_caller() {
  // `export { Svc } from "./real"` beside `export * from "./other"`: the
  // named line wins, and it is not followed, so `other.ts`'s `Svc` is not
  // the type (Greptile and CodeRabbit on the round-19 push).
  let r = Repo::new();
  r.write("real.ts", "export class Svc {\n  run() {}\n}\n");
  r.write("other.ts", "export class Svc {\n  run() {}\n}\n");
  r.write(
    "barrel.ts",
    "export { Svc } from \"./real\";\nexport * from \"./other\";\n",
  );
  r.write(
    "main.ts",
    "import { Svc } from \"./barrel\";\nexport function go(x: Svc) {\n  x.run();\n}\n",
  );
  let out = callees(&r, "go");
  assert_ne!(edge(&out, "other.ts::Svc::run"), Some("Exact"), "{out}");
}

#[test]
fn a_typescript_barrel_s_renamed_re_export_keeps_the_star() {
  // `export { Svc as Other }` gives the barrel no `Svc`, so `export *` does.
  let r = Repo::new();
  r.write("real.ts", "export class Svc {\n  run() {}\n}\n");
  r.write("other.ts", "export class Svc {\n  run() {}\n}\n");
  r.write(
    "barrel.ts",
    "export { Svc as Other } from \"./real\";\nexport * from \"./other\";\n",
  );
  r.write(
    "main.ts",
    "import { Svc } from \"./barrel\";\nexport function go(x: Svc) {\n  x.run();\n}\n",
  );
  let out = callees(&r, "go");
  assert_eq!(edge(&out, "other.ts::Svc::run"), Some("Exact"), "{out}");
}

#[test]
fn a_typescript_barrel_s_named_re_export_of_another_name_keeps_the_star() {
  // The guard: a named line for another name leaves `export *` the source
  // of `Svc`.
  let r = Repo::new();
  r.write(
    "real.ts",
    "export class Svc {\n  run() {}\n}\nexport function h() {}\n",
  );
  r.write("other.ts", "export class Svc {\n  run() {}\n}\n");
  r.write(
    "barrel.ts",
    "export { h } from \"./real\";\nexport * from \"./other\";\n",
  );
  r.write(
    "main.ts",
    "import { Svc } from \"./barrel\";\nexport function go(x: Svc) {\n  x.run();\n}\n",
  );
  let out = callees(&r, "go");
  assert_eq!(edge(&out, "other.ts::Svc::run"), Some("Exact"), "{out}");
}

#[test]
fn a_python_dotted_type_is_not_read_from_a_submodule_another_import_names() {
  // `import pkg` and `import pkg.sub`: `pkg.User` is `pkg/__init__.py`'s
  // name (here from outside), not `pkg/sub.py`'s `User` (CodeRabbit on the
  // round-19 push).
  let r = Repo::new();
  r.write("pkg/__init__.py", "from vendor import User\n");
  r.write(
    "pkg/sub.py",
    "class User:\n    def save(self):\n        pass\n",
  );
  r.write(
    "main.py",
    "import pkg\nimport pkg.sub\n\ndef go(u: pkg.User):\n    u.save()\n",
  );
  let out = callees(&r, "go");
  assert_ne!(edge(&out, "pkg/sub.py::User::save"), Some("Exact"), "{out}");
  // The guard: `pkg.sub.User` keeps the submodule's method.
  r.write(
    "main2.py",
    "import pkg.sub\n\ndef go2(u: pkg.sub.User):\n    u.save()\n",
  );
  let out = callees(&r, "go2");
  assert!(edge(&out, "pkg/sub.py::User::save").is_some(), "{out}");
}

#[test]
fn a_rust_type_through_a_path_module_is_the_placed_file_s() {
  // `#[path = "arch/general.rs"] pub mod general;` and `#[path =
  // "general.rs"] pub mod other;`: `crate::general::T` is
  // `src/arch/general.rs`'s `T`, not `src/general.rs`'s (CodeRabbit on the
  // round-19 push).
  let r = Repo::new();
  r.write(
    "Cargo.toml",
    "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
  );
  r.write(
    "src/lib.rs",
    "#[path = \"arch/general.rs\"]\npub mod general;\n#[path = \"general.rs\"]\npub mod other;\npub mod user;\n",
  );
  let t = "pub struct T;\nimpl T {\n    pub fn work(&self) {}\n}\n";
  r.write("src/arch/general.rs", t);
  r.write("src/general.rs", t);
  r.write(
    "src/user.rs",
    "use crate::general::T;\npub fn go(x: T) {\n    x.work();\n}\n",
  );
  let out = callees(&r, "go");
  assert_ne!(
    edge(&out, "src/general.rs::T::work"),
    Some("Exact"),
    "{out}"
  );
}

/// A qualified name is cut at the first `::`, so a caller in a file whose path
/// holds one is told by its file: `d::1/main.py` still reaches what it
/// imports, and `a::1.py` does not reach `a::2.py`.
#[cfg(unix)]
#[test]
fn a_caller_in_a_path_with_colons_reaches_what_its_file_imports() {
  let r = Repo::new();
  let work = |class: &str| format!("class {class}:\n    def work(self):\n        pass\n");
  r.write("helper.py", &work("A"));
  r.write("other.py", &work("B"));
  r.write("a::2.py", &work("C"));
  let main = |name: &str| format!("def {name}(x):\n    x.work()\n");
  r.write(
    "d::1/main.py",
    &format!("import helper\n{}", main("imports_it")),
  );
  r.write("a::1.py", &main("imports_none"));

  let out = callees(&r, "imports_it");
  assert!(out.contains("helper.py::A::work  (Inferred)"), "{out}");
  let out = callees(&r, "imports_none");
  assert!(out.contains("[unresolved] work  (Ambiguous)"), "{out}");

  // `helper.py` alone changes what the caller reaches.
  r.write("helper.py", &format!("import other\n{}", work("A")));
  let out = callees(&r, "imports_it");
  assert!(out.contains("[unresolved] work  (Ambiguous)"), "{out}");
}

#[test]
fn a_mixin_beside_an_outside_base_under_an_alias_stays_a_callee() {
  // `Child` names `External` as `Parent`, so an `External` may be a `Child`,
  // which has `foo` from its other base.
  let r = Repo::new();
  r.write(
    "sub.py",
    "from vendor import External as Parent\n\nclass Mixin:\n    def foo(self):\n        pass\n\nclass Child(Mixin, Parent):\n    pass\n",
  );
  r.write(
    "other.py",
    "class Other:\n    def foo(self):\n        pass\n",
  );
  r.write(
    "main.py",
    "from vendor import External\nimport sub\n\ndef go(x: External):\n    x.foo()\n",
  );
  let out = callees(&r, "go");
  assert_eq!(edge(&out, "sub.py::Mixin::foo"), Some("Inferred"), "{out}");
}

#[test]
fn a_rust_type_under_an_alias_of_an_outside_trait_stays_a_callee() {
  // `Disk` implements `Store` as `Backend`, so a `dyn Store` may be a `Disk`.
  let r = Repo::new();
  r.write(
    "src/main.rs",
    "mod sink;\nuse vendor::Store;\n\nfn go(s: &dyn Store) {\n    s.save();\n}\n",
  );
  r.write(
    "src/sink.rs",
    "use vendor::Store as Backend;\n\npub struct Disk;\n\nimpl Backend for Disk {\n    fn save(&self) {}\n}\n",
  );
  let out = callees(&r, "go");
  assert_eq!(
    edge(&out, "src/sink.rs::Disk::save"),
    Some("Inferred"),
    "{out}"
  );
}
