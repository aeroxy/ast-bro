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

#[test]
fn a_typescript_static_call_through_a_class_keeps_its_target() {
  let r = Repo::new();
  r.write(
    "store.ts",
    "export class Store {\n  static get(k: string): string { return k; }\n}\n",
  );
  r.write(
    "other.ts",
    "export class Other {\n  get(k: string): string { return k; }\n}\n",
  );
  r.write(
    "main.ts",
    "import { Store } from \"./store\";\nexport function read(): string { return Store.get(\"a\"); }\n",
  );
  let out = callees(&r, "read");
  assert!(out.contains("store.ts::Store::get"), "{out}");
}

// ---------- Java, Kotlin, C# ----------

#[test]
fn a_java_typed_receiver_reaches_its_type_s_method() {
  let r = Repo::new();
  r.write(
    "lib/Boxx.java",
    "package lib;\npublic class Boxx { public int size() { return 0; } public int weigh() { return 0; } }\n",
  );
  r.write(
    "lib/Other.java",
    "package lib;\npublic class Other { public int size() { return 1; } }\n",
  );
  r.write(
    "app/User.java",
    "package app;\nimport lib.Boxx;\nimport lib.Other;\nimport java.util.List;\n\
     public class User {\n  private Other o;\n\
     int onList(List<Integer> xs) { return xs.weigh(); }\n\
     int onParam(Boxx p) { return p.size(); }\n\
     int onNew() { var b = new Boxx(); return b.size(); }\n\
     int onField() { return this.o.size(); }\n}\n",
  );
  let out = callees(&r, "onList");
  assert!(!out.contains("::weigh"), "{out}");
  let out = callees(&r, "onParam");
  assert_eq!(
    edge(&out, "lib/Boxx.java::lib::Boxx::size").or(edge(&out, "Boxx::size")),
    Some("Exact"),
    "{out}"
  );
  let out = callees(&r, "onNew");
  assert_eq!(edge(&out, "Boxx::size"), Some("Exact"), "{out}");
  let out = callees(&r, "onField");
  assert_eq!(edge(&out, "Other::size"), Some("Exact"), "{out}");
}

#[test]
fn a_kotlin_typed_receiver_reaches_its_type_s_method() {
  let r = Repo::new();
  r.write(
    "lib/Boxx.kt",
    "package lib\nclass Boxx { fun size(): Int { return 0 }\n fun weigh(): Int { return 0 } }\n",
  );
  r.write(
    "lib/Other.kt",
    "package lib\nclass Other { fun size(): Int { return 1 } }\n",
  );
  r.write(
    "app/User.kt",
    "package app\nimport lib.Boxx\nimport lib.Other\n\
     fun onList(xs: List<Int>): Int { return xs.weigh() }\n\
     fun onParam(p: Boxx): Int { return p.size() }\n\
     fun onCtor(): Int { val o = Other(); return o.size() }\n",
  );
  let out = callees(&r, "onList");
  assert!(!out.contains("::weigh"), "{out}");
  let out = callees(&r, "onParam");
  assert_eq!(edge(&out, "Boxx::size"), Some("Exact"), "{out}");
  let out = callees(&r, "onCtor");
  assert_eq!(edge(&out, "Other::size"), Some("Exact"), "{out}");
}

#[test]
fn a_csharp_typed_receiver_reaches_its_type_s_method() {
  let r = Repo::new();
  r.write("Boxx.cs", "namespace Lib { public class Boxx { public int Size() { return 0; } public int Weigh() { return 0; } } }\n");
  r.write(
    "Other.cs",
    "namespace Lib { public class Other { public int Size() { return 1; } } }\n",
  );
  r.write(
    "User.cs",
    "using Lib;\nusing System.Collections.Generic;\n\
     namespace App { public class User {\n  private Other o;\n\
     int OnList(List<int> xs) { return xs.Weigh(); }\n\
     int OnParam(Boxx p) { return p.Size(); }\n\
     int OnNew() { var b = new Boxx(); return b.Size(); }\n\
     int OnField() { return o.Size(); }\n} }\n",
  );
  let out = callees(&r, "OnList");
  assert!(!out.contains("::Weigh"), "{out}");
  let out = callees(&r, "OnParam");
  assert_eq!(edge(&out, "Boxx::Size"), Some("Exact"), "{out}");
  let out = callees(&r, "OnNew");
  assert_eq!(edge(&out, "Boxx::Size"), Some("Exact"), "{out}");
  let out = callees(&r, "OnField");
  assert_eq!(edge(&out, "Other::Size"), Some("Exact"), "{out}");
}

// ---------- C++, Go, PHP, Ruby ----------

#[test]
fn a_cpp_typed_receiver_reaches_its_type_s_method() {
  let r = Repo::new();
  r.write(
    "boxx.hpp",
    "struct Boxx { int size() { return 0; } int weigh() { return 0; } };\n",
  );
  r.write("other.hpp", "struct Other { int size() { return 1; } };\n");
  r.write(
    "user.cpp",
    "#include \"boxx.hpp\"\n#include \"other.hpp\"\n#include <vector>\n\
     struct User {\n  Other o;\n\
     int on_vector(std::vector<int> xs) { return xs.weigh(); }\n\
     int on_ptr(Boxx* p) { return p->size(); }\n\
     int on_local() { Other l; return l.size(); }\n\
     int on_field() { return o.size(); }\n};\n",
  );
  let out = callees(&r, "on_vector");
  assert!(!out.contains("::weigh"), "{out}");
  let out = callees(&r, "on_ptr");
  assert_eq!(edge(&out, "Boxx::size"), Some("Exact"), "{out}");
  let out = callees(&r, "on_local");
  assert_eq!(edge(&out, "Other::size"), Some("Exact"), "{out}");
  let out = callees(&r, "on_field");
  assert_eq!(edge(&out, "Other::size"), Some("Exact"), "{out}");
}

#[test]
fn a_go_typed_receiver_reaches_its_type_s_method() {
  let r = Repo::new();
  r.write("go.mod", "module example.com/fx\n\ngo 1.21\n");
  r.write(
    "box/box.go",
    "package box\n\ntype Boxx struct{}\n\nfunc (b *Boxx) Size() int { return 0 }\n\nfunc (b *Boxx) Weigh() int { return 0 }\n\n\
     type Other struct{}\n\nfunc (o *Other) Size() int { return 1 }\n",
  );
  r.write(
    "user.go",
    "package main\n\nimport (\n\t\"bytes\"\n\t\"example.com/fx/box\"\n)\n\n\
     func OnBuffer(buf *bytes.Buffer) int { return buf.Weigh() }\n\n\
     func OnParam(p *box.Boxx) int { return p.Size() }\n\n\
     func OnLiteral() int { o := &box.Other{}; return o.Size() }\n\n\
     func OnVar() int { var b box.Boxx; return b.Size() }\n",
  );
  let out = callees(&r, "OnBuffer");
  assert!(!out.contains("::Weigh"), "{out}");
  let out = callees(&r, "OnParam");
  assert_eq!(edge(&out, "Boxx::Size"), Some("Exact"), "{out}");
  let out = callees(&r, "OnLiteral");
  assert_eq!(edge(&out, "Other::Size"), Some("Exact"), "{out}");
  let out = callees(&r, "OnVar");
  assert_eq!(edge(&out, "Boxx::Size"), Some("Exact"), "{out}");
}

#[test]
fn a_php_typed_receiver_reaches_its_type_s_method() {
  let r = Repo::new();
  r.write(
    "Boxx.php",
    "<?php\nnamespace App;\nclass Boxx { public function size() { return 0; } public function weigh() { return 0; } }\n",
  );
  r.write(
    "Other.php",
    "<?php\nnamespace App;\nclass Other { public function size() { return 1; } }\n",
  );
  r.write(
    "User.php",
    "<?php\nnamespace App;\nuse App\\Boxx;\nuse App\\Other;\nuse Psr\\Http\\Message\\ServerRequestInterface;\n\
     class User {\n  private Other $o;\n\
     function onRequest(ServerRequestInterface $r) { return $r->weigh(); }\n\
     function onParam(Boxx $p) { return $p->size(); }\n\
     function onNew() { $b = new Boxx(); return $b->size(); }\n\
     function onField() { return $this->o->size(); }\n}\n",
  );
  let out = callees(&r, "onRequest");
  assert!(!out.contains("::weigh"), "{out}");
  let out = callees(&r, "onParam");
  assert_eq!(edge(&out, "Boxx::size"), Some("Exact"), "{out}");
  let out = callees(&r, "onNew");
  assert_eq!(edge(&out, "Boxx::size"), Some("Exact"), "{out}");
  let out = callees(&r, "onField");
  assert_eq!(edge(&out, "Other::size"), Some("Exact"), "{out}");
}

#[test]
fn a_ruby_constructed_receiver_reaches_its_type_s_method() {
  let r = Repo::new();
  r.write(
    "boxx.rb",
    "class Boxx\n  def size(n); 0; end\n  def weigh(n); 0; end\nend\n",
  );
  r.write("other.rb", "class Other\n  def size(n); 1; end\nend\n");
  r.write(
    "user.rb",
    "require_relative \"boxx\"\nrequire_relative \"other\"\n\
     class User\n  def on_new\n    o = Other.new\n    o.size(1)\n  end\n\n\
     def on_lib\n    v = ActiveSupport::MessageVerifier.new(\"k\")\n    v.weigh(1)\n  end\nend\n",
  );
  let out = callees(&r, "on_new");
  assert_eq!(edge(&out, "other.rb::Other::size"), Some("Exact"), "{out}");
  let out = callees(&r, "on_lib");
  assert!(!out.contains("::weigh"), "{out}");
}

// ---------- Guards: what the receiver's type does not rule out ----------

#[test]
fn a_kotlin_extension_function_on_the_receiver_s_type_keeps_its_call() {
  let r = Repo::new();
  r.write(
    "src/com/acme/fixture/Fixture.kt",
    "package com.acme.fixture\nimport org.mockserver.client.MockServerClient\n\
     object Fixture { const val ID = 1 }\n\
     fun MockServerClient.setupExpectation(): Int { return 0 }\n",
  );
  r.write(
    "src/com/acme/app/Card.kt",
    "package com.acme.app\nimport com.acme.fixture.Fixture\nimport com.acme.fixture.setupExpectation\n\
     import org.mockserver.client.MockServerClient\n\
     class CardTest(private val client: MockServerClient) {\n  fun run(): Int { return client.setupExpectation() + Fixture.ID }\n}\n",
  );
  let out = callees(&r, "run");
  assert!(
    out.contains("Fixture.kt::com.acme.fixture::setupExpectation"),
    "{out}"
  );
}

#[test]
fn a_php_method_this_inherits_keeps_its_call() {
  // PHP records no base classes, so `$this` may inherit what its class
  // does not declare: the call keeps its candidates.
  let r = Repo::new();
  r.write(
    "src/Base.php",
    "<?php\nnamespace App;\nclass Base { public function title() { return 1; } }\n",
  );
  r.write(
    "src/Child.php",
    "<?php\nnamespace App;\nuse App\\Base;\nclass Child extends Base { public function run() { return $this->title(); } }\n",
  );
  let out = callees(&r, "run");
  assert!(out.contains("src/Base.php::"), "{out}");
}

#[test]
fn a_cpp_type_the_project_may_declare_unseen_is_of_unknown_type() {
  // `json` is an alias the call graph does not see; only a type written in
  // `std::` is known to be outside the project.
  let r = Repo::new();
  r.write("thing.hpp", "struct Thing { int dump() { return 0; } };\n");
  r.write(
    "user.cpp",
    "#include \"thing.hpp\"\nusing json = Thing;\nint use_alias(const json & j) { return j.dump(); }\n",
  );
  let out = callees(&r, "use_alias");
  assert!(out.contains("thing.hpp::Thing::dump"), "{out}");
}

#[test]
fn a_python_class_declared_in_the_function_is_of_unknown_type() {
  // The call graph does not hold a class written inside a test, so its
  // instance is of unknown type and keeps the inherited method.
  let r = Repo::new();
  r.write(
    "app.py",
    "class Flask:\n    def test_client(self):\n        return 0\n",
  );
  r.write(
    "test_app.py",
    "from app import Flask\n\n\ndef test_sub():\n    class MyFlask(Flask):\n        pass\n\n    app = MyFlask()\n    return app.test_client()\n",
  );
  let out = callees(&r, "test_sub");
  assert!(out.contains("app.py::Flask::test_client"), "{out}");
}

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

#[test]
fn a_go_type_of_another_package_reaches_no_project_method() {
  let r = Repo::new();
  r.write("go.mod", "module example.com/fx\n\ngo 1.21\n");
  r.write(
    "buf/buf.go",
    "package buf\n\ntype Buffer struct{}\n\nfunc (b *Buffer) Len() int { return 0 }\n",
  );
  r.write(
    "user.go",
    "package main\n\nimport (\n\t\"bytes\"\n\t\"example.com/fx/buf\"\n)\n\n\
     func OnStd(b *bytes.Buffer) int { return b.Len() }\n\n\
     func OnProject(b *buf.Buffer) int { return b.Len() }\n",
  );
  let out = callees(&r, "OnStd");
  assert!(!out.contains("Buffer::Len"), "{out}");
  let out = callees(&r, "OnProject");
  assert_eq!(
    edge(&out, "buf/buf.go::buf::Buffer::Len"),
    Some("Exact"),
    "{out}"
  );
}

#[test]
fn a_java_type_imported_from_the_jdk_reaches_no_project_method() {
  let r = Repo::new();
  r.write(
    "model/Date.java",
    "package model;\npublic class Date { public int getTime() { return 0; } }\n",
  );
  r.write(
    "app/Use.java",
    "package app;\nimport java.util.Date;\npublic class Use { int jdk(Date d) { return d.getTime(); } }\n",
  );
  r.write(
    "app/Use2.java",
    "package app;\nimport model.Date;\npublic class Use2 { int project(Date d) { return d.getTime(); } }\n",
  );
  let out = callees(&r, "jdk");
  assert!(!out.contains("Date::getTime"), "{out}");
  let out = callees(&r, "project");
  assert_eq!(
    edge(&out, "model/Date.java::model::Date::getTime"),
    Some("Exact"),
    "{out}"
  );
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

  let r = Repo::new();
  r.write(
    "A.kt",
    "package demo.a\n\nclass Config {\n    fun load() {}\n}\n",
  );
  r.write(
    "User.kt",
    "package demo.user\n\nimport demo.a.Config as Cfg\n\nfun f(c: Cfg) {\n    c.load()\n}\n",
  );
  let out = callees(&r, "f");
  assert_eq!(edge(&out, "Config::load"), Some("Exact"), "{out}");

  let r = Repo::new();
  r.write(
    "A.php",
    "<?php\nnamespace Demo\\A;\n\nclass Config {\n    public function load() {}\n}\n",
  );
  r.write(
    "User.php",
    "<?php\nnamespace Demo\\User;\n\nuse Demo\\A\\Config as Cfg;\n\nfunction f(Cfg $c) {\n    $c->load();\n}\n",
  );
  // The dep graph lists an unresolved PHP import as external, which a
  // project class can be: the call keeps its candidate.
  let out = callers(&r, "Config.load");
  assert!(out.contains("User.php::f"), "{out}");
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
fn a_project_trait_or_extension_on_a_foreign_type_keeps_its_call() {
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

  // A C# extension method, on a builtin type and on a project type.
  let r = Repo::new();
  r.write(
    "Ext.cs",
    "namespace Demo {\n  public static class StringExt {\n\
     public static int WordCount(this string s) { return 0; }\n\
     public static int Twice(this Widget w) { return 0; }\n  }\n\
     public class Widget {\n    public int Size() { return 1; }\n  }\n\
     public class User {\n    public int Go(string s, Widget w) {\n\
     return s.WordCount() + w.Twice() + w.Size();\n    }\n  }\n}\n",
  );
  let out = callees(&r, "Go");
  assert!(out.contains("StringExt::WordCount"), "{out}");
  assert!(out.contains("StringExt::Twice"), "{out}");
  assert_eq!(edge(&out, "Widget::Size"), Some("Exact"), "{out}");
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
  let out = callers(&r, "C.serialize");
  assert!(!out.contains("src/a.rs"), "{out}");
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
  let out = callees(&r, "unnamed_trait");
  assert_eq!(
    edge(&out, "src/lib.rs::Shape::area"),
    Some("Inferred"),
    "{out}"
  );
  assert!(!out.contains("src/other.rs::Other::area"), "{out}");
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

// ---------- A Go type switch binds its variable anew ----------

#[test]
fn a_go_type_switch_variable_takes_its_case_s_type() {
  let r = Repo::new();
  r.write("go.mod", "module example.com/x\n\ngo 1.21\n");
  r.write(
    "m.go",
    "package x\n\ntype Boxx struct{}\n\nfunc (b Boxx) Run() {}\n\ntype Other struct{}\n\nfunc (o Other) Run() {}\n\n\
     func One(item Boxx, o interface{}) {\n\tswitch item := o.(type) {\n\tcase Other:\n\t\titem.Run()\n\t}\n}\n\n\
     func Two(item Boxx, o interface{}) {\n\tswitch item := o.(type) {\n\tcase Other, Boxx:\n\t\titem.Run()\n\t}\n}\n\n\
     func Dflt(item Boxx, o interface{}) {\n\tswitch item := o.(type) {\n\tdefault:\n\t\titem.Run()\n\t}\n}\n\n\
     func After(item Boxx, o interface{}) {\n\tswitch item := o.(type) {\n\tcase Other:\n\t\titem.Run()\n\t}\n\titem.Run()\n}\n",
  );
  let out = callees(&r, "One");
  assert_eq!(edge(&out, "m.go::x::Other::Run"), Some("Exact"), "{out}");
  assert!(!out.contains("Boxx::Run"), "{out}");
  for f in ["Two", "Dflt"] {
    let out = callees(&r, f);
    assert!(!out.contains("(Exact)"), "{f}: {out}");
  }
  let out = callees(&r, "After");
  assert_eq!(edge(&out, "m.go::x::Boxx::Run"), Some("Exact"), "{out}");
  assert_eq!(edge(&out, "m.go::x::Other::Run"), Some("Exact"), "{out}");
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

  // A Java `Exception` may be a project exception, and an `Object` any
  // project class.
  let r = Repo::new();
  r.write(
    "M.java",
    "class AppError extends Exception { String describe() { return \"e\"; } }\n\
     class Thing { public String toString() { return \"t\"; } }\n\
     class U {\n  String f(Exception e) { return e.describe(); }\n  String g(Object o) { return o.toString(); }\n}\n",
  );
  let out = callers(&r, "AppError.describe");
  assert!(out.contains("M.java::U::f"), "{out}");
  let out = callers(&r, "Thing.toString");
  assert!(out.contains("M.java::U::g"), "{out}");

  // A Go `error` may be any project type with an `Error` method.
  let r = Repo::new();
  r.write("go.mod", "module example.com/x\n\ngo 1.21\n");
  r.write(
    "m.go",
    "package x\n\ntype MyErr struct{}\n\nfunc (e MyErr) Error() string { return \"\" }\n\n\
     func Show(err error) string { return err.Error() }\n",
  );
  let out = callers(&r, "MyErr.Error");
  assert!(out.contains("m.go::x::Show"), "{out}");
}
