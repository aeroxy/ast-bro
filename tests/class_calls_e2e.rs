//! Python, Kotlin and Scala build a class by a plain call, `Tax(2)`, and Rust
//! a tuple struct. Only an import of the class gave such a call a target, so a
//! class built in the file that declares it had no callers (#324), and a
//! Kotlin or Scala class none anywhere (#285). A wrong target is worse than
//! none, so each language's test also holds the calls that build no such
//! class: a parameter of its name, an enum variant, a function that shares it.

mod common;

use common::{stderr, stdout, Repo};

fn ok(r: &Repo, args: &[&str]) -> String {
  let out = r.run(args);
  assert!(out.status.success(), "{args:?}: stderr: {}", stderr(&out));
  stdout(&out)
}

/// `name confidence` of each callee of `source`, in order.
fn callees(r: &Repo, source: &str) -> Vec<String> {
  let doc: serde_json::Value =
    serde_json::from_str(&ok(r, &["callees", source, "--json", "."])).unwrap();
  doc["matches"]
    .as_array()
    .unwrap()
    .iter()
    .map(|m| {
      format!(
        "{} {}",
        m["target"].as_str().unwrap(),
        m["confidence"].as_str().unwrap()
      )
    })
    .collect()
}

const OPEN: &str = "[unresolved] Tax Ambiguous";

fn python() -> Repo {
  let r = Repo::new();
  r.write(
    "m.py",
    "class Tax:\n    def __init__(self, rate):\n        self.rate = rate\n\n\
     \x20   @classmethod\n    def free(cls):\n        return cls(0)\n\n\
     \x20   @staticmethod\n    def of(cls):\n        return cls(0)\n\n\
     \x20   @classmethod\n    def other(cls):\n        cls = object\n        return cls(0)\n\n\n\
     def make():\n    return Tax(2)\n\n\ndef outer():\n    return make()\n\n\n\
     def given(Tax):\n    return Tax(2)\n\n\n\
     def held():\n    Tax = object\n    return Tax(2)\n\n\n\
     def brought():\n    from elsewhere import Tax\n    return Tax(2)\n\n\n\
     class Box:\n    class Inner:\n        pass\n\n    def go(self):\n        return Inner()\n",
  );
  r
}

#[test]
fn a_python_class_built_in_its_own_file_has_callers() {
  let r = python();
  assert_eq!(callees(&r, "make"), ["m.py::Tax Exact"]);
  assert_eq!(callees(&r, "Tax.free"), ["m.py::Tax Exact"]);

  let out = ok(&r, &["callers", "Tax", "."]);
  assert!(out.starts_with("# 2 caller(s) for 'Tax':\n"), "{out}");
  assert!(out.contains("## 2 construction(s) of class Tax:"), "{out}");
  assert!(out.contains("in m.py::make  (Exact)"), "{out}");
  assert!(out.contains("in m.py::Tax::free  (Exact)"), "{out}");

  // The other commands that start from a class see them too.
  let out = ok(&r, &["impact", "Tax", "."]);
  assert!(!out.contains("⊕ function Tax"), "{out}");
  assert!(out.contains("→ function make"), "{out}");
  assert!(out.contains("→ function outer  (m.py) depth=2"), "{out}");
  let out = ok(&r, &["trace", "outer", "Tax", "."]);
  assert!(out.contains("(2 hops)"), "{out}");
}

#[test]
fn a_python_name_the_function_binds_is_no_class_of_the_file() {
  let r = python();
  for source in ["given", "held", "brought"] {
    assert_eq!(callees(&r, source), [OPEN], "{source}");
  }
  for source in ["Tax.of", "Tax.other"] {
    assert_eq!(
      callees(&r, source),
      ["[unresolved] cls Ambiguous"],
      "{source}"
    );
  }
  // A class in the body of another is no name its methods see.
  assert_eq!(callees(&r, "Box.go"), ["[unresolved] Inner Ambiguous"]);
}

#[test]
fn a_python_class_is_followed_through_re_exports() {
  // `forms.Tax` and `models.Tax` share a name, and each package only passes
  // its own on. The import says which one a call builds.
  let r = Repo::new();
  let class = "class Tax:\n    pass\n";
  r.write("models/__init__.py", "from .fields import *\n");
  r.write(
    "models/fields.py",
    "from .low import Tax\nfrom .low import Low as High\n",
  );
  r.write(
    "models/low.py",
    &format!("{class}\n\nclass Low:\n    pass\n"),
  );
  r.write("forms/__init__.py", "from forms.fields import Tax\n");
  r.write("forms/fields.py", class);
  r.write(
    "app.py",
    "import forms\nimport models as m\nfrom models import Tax, High\nfrom vendor import Levy\n\n\n\
     def run():\n    Tax()\n    High()\n    forms.Tax()\n    m.Tax()\n    Levy()\n",
  );
  r.write(
    "star.py",
    "from forms import *\n\nthing = object()\n\n\ndef star():\n    return Tax()\n\n\n\
     def given(Tax):\n    return Tax()\n\n\ndef member():\n    return thing.Tax()\n",
  );
  assert_eq!(
    callees(&r, "run"),
    [
      "models/low.py::Tax Exact",
      "models/low.py::Low Exact",
      "forms/fields.py::Tax Exact",
      "models/low.py::Tax Exact",
      "[unresolved] Levy Ambiguous",
    ]
  );
  assert_eq!(callees(&r, "star"), ["forms/fields.py::Tax Exact"]);
  for source in ["star.py:given", "star.py:member"] {
    assert_eq!(callees(&r, source), [OPEN], "{source}");
  }
  // A module's own function comes before what it only passes on.
  r.write(
    "made/__init__.py",
    "from forms import *\n\n\ndef Tax():\n    return 1\n",
  );
  r.write(
    "maker.py",
    "from made import *\n\n\ndef maker():\n    return Tax()\n",
  );
  assert_eq!(callees(&r, "maker"), ["made/__init__.py::Tax Exact"]);
}

#[test]
fn a_star_import_from_outside_may_bring_in_the_name() {
  // Python keeps the last binding. What `vendor` holds nobody knows here.
  let r = Repo::new();
  r.write("forms.py", "class Tax:\n    pass\n");
  let body = "\n\ndef run():\n    return Tax()\n";
  r.write(
    "after.py",
    &format!("from forms import *\nfrom vendor import *\n{body}"),
  );
  r.write(
    "before.py",
    &format!("from vendor import *\nfrom forms import *\n{body}"),
  );
  assert_eq!(callees(&r, "after.py:run"), [OPEN]);
  assert_eq!(callees(&r, "before.py:run"), ["forms.py::Tax Exact"]);
}

#[test]
fn star_imports_are_followed_in_a_circle_and_in_a_row() {
  let r = Repo::new();
  let run = "\n\ndef run():\n    return Tax()\n";
  r.write("ring/__init__.py", "from .a import *\nfrom .b import *\n");
  r.write("ring/a.py", "from .b import *\nfrom . import *\n");
  r.write("ring/b.py", "from .a import *\n");
  r.write("none.py", &format!("from ring import *\n{run}"));
  let mut all = String::new();
  for i in 0..60 {
    r.write(&format!("row/m{i}.py"), &format!("class C{i}:\n    pass\n"));
    all.push_str(&format!("from .m{i} import *\n"));
  }
  r.write("row/m0.py", "class Tax:\n    pass\n");
  r.write("row/__init__.py", &all);
  r.write("row_user.py", &format!("from row import *\n{run}"));
  assert_eq!(callees(&r, "none.py:run"), [OPEN]);
  assert_eq!(callees(&r, "row_user.py:run"), ["row/m0.py::Tax Exact"]);
}

#[test]
fn a_pattern_builds_nothing() {
  let r = rust(&[(
    "src/lib.rs",
    "pub struct Tax(pub i32);\npub struct Conf { pub on: bool }\n\
     pub fn read(t: Tax, c: Conf) { let Tax(x) = t; if let Conf { on: true } = c {} match c { Conf { on } => {} } }\n",
  )]);
  r.write(
    "m.py",
    "class Tax:\n    pass\n\n\ndef taken(x):\n    match x:\n        case Tax():\n            pass\n",
  );
  r.write(
    "S.scala",
    "package s\n\ncase class Tax(rate: Int)\n\nobject Use {\n\
     \x20 def taken(t: Any) = t match { case Tax(r) => r }\n}\n",
  );
  r.write(
    "K.kt",
    "package k\n\nclass Tax(val rate: Int)\n\nenum class Kind(val x: Int) { Tax(1), Rate(2) }\n",
  );
  for file in ["src/lib.rs", "m.py", "S.scala", "K.kt"] {
    let out = ok(&r, &["callers", &format!("{file}:Tax"), "."]);
    assert!(out.starts_with("# 0 caller(s)"), "{file}: {out}");
    assert!(!out.contains("possible"), "{file}: {out}");
  }
  let out = ok(&r, &["callers", "Conf", "."]);
  assert!(out.starts_with("# 0 caller(s)"), "{out}");
}

#[test]
fn a_python_member_named_like_an_import_is_not_the_class() {
  let r = Repo::new();
  r.write("pkg/__init__.py", "from .impl import Tax\n");
  r.write("pkg/impl.py", "class Tax:\n    pass\n");
  r.write(
    "app.py",
    "from pkg import Tax\n\n\nclass Shop:\n    Tax = dict\n\n    def go(self):\n        return self.Tax()\n",
  );
  assert_eq!(callees(&r, "Shop.go"), [OPEN]);
}

#[test]
fn calls_that_may_build_a_class_are_listed_apart() {
  let r = python();
  r.write(
    "other.py",
    "from vendor import Tax\n\n\ndef theirs():\n    return Tax(1)\n",
  );
  // `brought` may build it. `theirs` cannot: its import names another package's.
  // `given` and `held` call a value of their own.
  let out = ok(&r, &["callers", "Tax", "."]);
  assert!(
    out.contains("## 1 unresolved call site(s) naming 'Tax'"),
    "{out}"
  );
  assert!(out.contains("in m.py::brought"), "{out}");
  // Also for a class nothing is known to build.
  r.write("lone.py", "class Lone:\n    pass\n");
  r.write(
    "use.py",
    "def lazy():\n    from lone import Lone\n    return Lone()\n",
  );
  let out = ok(&r, &["callers", "Lone", "."]);
  assert!(out.starts_with("# 0 caller(s) for 'Lone':\n"), "{out}");
  assert!(out.contains("use.py:3"), "{out}");
}

#[test]
fn a_possible_caller_of_many_classes_is_counted_not_listed() {
  let r = Repo::new();
  for i in 0..5 {
    r.write(&format!("m{i}.py"), "class Meta:\n    pass\n");
  }
  r.write(
    "use.py",
    "def lazy():\n    from m1 import Meta\n    return Meta()\n",
  );
  let out = ok(&r, &["callers", "m0.py:Meta", "."]);
  assert!(out.contains("declared by 5 symbols"), "{out}");
  assert!(!out.contains("use.py:3"), "{out}");
}

#[test]
fn an_unresolved_construction_is_listed_once() {
  // A TS `new Foo()` in the class's own file is a construction by name, and
  // was one more possible caller too.
  let r = Repo::new();
  r.write(
    "m.ts",
    "export class Foo {}\nexport function here() { return new Foo(); }\n",
  );
  r.write(
    "app.ts",
    "import { Foo } from './m';\nexport function make() { return new Foo(); }\n",
  );
  let out = ok(&r, &["callers", "Foo", "."]);
  assert!(out.starts_with("# 2 caller(s) for 'Foo':\n"), "{out}");
  assert_eq!(out.matches("m.ts::here").count(), 1, "{out}");
}

#[test]
fn a_limit_keeps_the_constructions_before_their_callers() {
  let r = Repo::new();
  r.write(
    "m.py",
    "class Tax:\n    pass\n\n\ndef b_one():\n    return Tax()\n\n\ndef b_two():\n    return Tax()\n\n\n\
     def a_far():\n    return b_one()\n\n\ndef a_near():\n    return b_two()\n",
  );
  let out = ok(&r, &["callers", "Tax", "--depth", "2", "--limit", "2", "."]);
  assert!(out.starts_with("# 4 caller(s) for 'Tax'"), "{out}");
  for direct in ["m.py::b_one", "m.py::b_two"] {
    assert!(out.contains(direct), "{out}");
  }
  assert!(!out.contains("depth=2"), "{out}");
}

fn rust(files: &[(&str, &str)]) -> Repo {
  let r = Repo::new();
  r.write(
    "Cargo.toml",
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  for (path, body) in files {
    r.write(path, body);
  }
  r
}

#[test]
fn a_rust_type_built_in_its_own_file_has_callers() {
  let r = rust(&[(
    "src/lib.rs",
    "pub mod other;\npub struct Tax(pub i32);\npub struct Conf { pub on: bool }\n\
     impl Tax { pub fn new() -> Self { Self(1) } }\n\
     impl Conf { pub const OFF: Self = Self { on: false }; pub fn on() -> Self { Self { on: true } } }\n\
     pub fn make() -> Vec<Tax> { vec![Tax(2)] }\n\
     mod tests { use super::*; fn t() { Tax(3); Conf { on: true }; } }\n",
  ), (
    // A type of the same name elsewhere is built by its own file's calls.
    "src/other.rs",
    "pub struct Conf { pub off: bool }\npub fn off() -> Conf { Conf { off: true } }\n",
  )]);
  assert_eq!(callees(&r, "Tax.new"), ["src/lib.rs::Tax Exact"]);
  assert_eq!(callees(&r, "Conf.on"), ["src/lib.rs::Conf Exact"]);
  assert_eq!(callees(&r, "Conf.OFF"), ["src/lib.rs::Conf Exact"]);
  assert!(callees(&r, "make").contains(&"src/lib.rs::Tax Exact".to_string()));
  assert_eq!(
    callees(&r, "t"),
    ["src/lib.rs::Conf Exact", "src/lib.rs::Tax Exact"]
  );
  let out = ok(&r, &["callers", "src/lib.rs:Conf", "."]);
  assert!(out.starts_with("# 3 caller(s)"), "{out}");
  assert!(!out.contains("other.rs"), "{out}");
}

#[test]
fn a_rust_name_that_is_no_struct_of_the_scope_builds_none() {
  let r = rust(&[
    (
      "src/lib.rs",
      "pub mod a;\npub struct Tax(pub i32);\npub struct Rec { pub x: i32 }\n\
       pub enum Kind { Tax(i32), Rec(Rec) }\n\
       macro_rules! Tax { () => {} }\n\
       pub fn variant() { Kind::Tax(1); }\n\
       pub fn globbed() { use Kind::*; Tax(1); }\n\
       pub fn own() { struct Tax(u8); Tax(1); }\n\
       pub fn mac() { Tax!(); }\n\
       mod inner { use crate::a::Tax; fn from_a() { Tax(1); } }\n",
    ),
    (
      "src/a.rs",
      "pub struct Tax(pub u8);\npub struct Conf { pub on: bool }\n\
       pub mod low { pub struct Low(pub u8); }\n",
    ),
    // `Rec(1)` is the variant: a struct with named fields is no function.
    (
      "src/c.rs",
      "use crate::a::*;\nuse crate::d::Kind::*;\npub struct Rec { pub x: i32 }\n\
       pub fn own_rec() { Rec(1); }\npub fn far_conf() { Conf(1); }\n",
    ),
    (
      "src/d.rs",
      "pub enum Kind { Rec(i32), Conf(i32), Tax(i32) }\n",
    ),
    (
      "src/e.rs",
      "pub use crate::a::low::Low;\npub use crate::a::Tax as Levy;\npub struct Near(pub u8);\n",
    ),
    (
      "src/f.rs",
      "use crate::e::{Levy, Low, Near};\npub fn low() { Low(1); }\npub fn nigh() { Near(1); }\n\
       pub fn levy() { Levy(1); }\n",
    ),
    // What the file's globs bring in is not in scope in its inline modules.
    (
      "src/g.rs",
      "use crate::a::*;\npub fn glob_mac() { Tax!(); }\n\
       mod inner { use crate::d::Kind::*; fn by_variant() { Tax(1); } }\n",
    ),
    (
      "src/b.rs",
      "pub struct Tax(pub u16);\n\
       mod one { use super::Tax; fn near() { Tax(1); } }\n\
       mod two { use super::super::Tax; fn past() { Tax(1); } }\n",
    ),
  ]);
  assert_eq!(callees(&r, "near"), ["src/b.rs::Tax Exact"]);
  assert_eq!(callees(&r, "past"), [OPEN]);
  assert_eq!(callees(&r, "own_rec"), ["[unresolved] Rec Ambiguous"]);
  assert_eq!(callees(&r, "far_conf"), ["[unresolved] Conf Ambiguous"]);
  assert_eq!(callees(&r, "by_variant"), [OPEN]);
  // A type of an inline module is no item at the top of its file.
  assert_eq!(callees(&r, "low"), ["[unresolved] Low Ambiguous"]);
  assert_eq!(callees(&r, "levy"), ["src/a.rs::Tax Exact"]);
  assert_eq!(callees(&r, "nigh"), ["src/e.rs::Near Exact"]);
  for source in ["variant", "globbed", "own", "mac", "from_a", "glob_mac"] {
    let found = callees(&r, source);
    assert!(
      found.iter().all(|c| !c.contains(".rs::Tax")),
      "{source}: {found:?}"
    );
  }
  // A macro builds nothing, so it is no possible caller either.
  let out = ok(&r, &["callers", "src/lib.rs:Tax", "."]);
  assert!(!out.contains("::mac") && !out.contains("glob_mac"), "{out}");
}

#[test]
fn a_rust_struct_is_followed_through_re_exports() {
  let r = rust(&[
    (
      "src/lib.rs",
      "pub mod a;\npub mod b;\npub mod c;\npub use a::Tax;\n",
    ),
    ("src/a.rs", "pub struct Tax(pub i32);\n"),
    (
      "src/b.rs",
      "use crate::Tax;\npub fn named() { Tax(1); crate::Tax(2); self::Tax(3); }\n\
       impl Tax { pub fn two() -> Self { Self(2) } }\n",
    ),
    (
      "src/c.rs",
      "use crate::a::*;\npub fn globbed() { Tax(1); }\n",
    ),
  ]);
  let tax = "src/a.rs::Tax Exact";
  assert_eq!(callees(&r, "named"), [tax, tax, tax]);
  assert_eq!(callees(&r, "two"), [tax]);
  assert_eq!(callees(&r, "globbed"), [tax]);
}

#[test]
fn a_kotlin_class_has_callers() {
  let r = Repo::new();
  r.write(
    "p/Tax.kt",
    "package shop.p\n\nclass Tax(val rate: Int)\ndata class Rate(val x: Int) {\n  class Inner\n\
     \x20 companion object {\n    fun of() = Rate(1)\n  }\n}\n\
     abstract class Abs(x: Int)\nsealed class Shut(x: Int)\ninterface Face\npublic object Single\n",
  );
  r.write(
    "p/Near.kt",
    "package shop.p\n\nfun near() = Tax(1)\nclass Box {\n  class Deep\n  fun go() {\n\
     \x20   Deep()\n    Rate.Inner()\n    Abs(1)\n    Shut(1)\n    Face()\n    Single()\n  }\n}\n",
  );
  r.write(
    "q/Far.kt",
    "package shop.q\n\nimport shop.p.Tax\n\nfun named(): Tax = Tax(1)\n",
  );
  r.write(
    "r/Star.kt",
    "package shop.r\n\nimport shop.p.*\n\nfun star() = Tax(1)\n",
  );
  // Another library's, and a name nothing brings in.
  r.write(
    "s/Out.kt",
    "package shop.s\n\nimport kotlin.text.Tax\n\nfun out() = Tax(1)\n",
  );
  r.write("t/None.kt", "package shop.t\n\nfun none() = Tax(1)\n");

  let tax = "p/Tax.kt::shop.p::Tax Exact";
  for source in ["near", "named", "star"] {
    assert_eq!(callees(&r, source), [tax], "{source}");
  }
  for source in ["out", "none"] {
    assert_eq!(callees(&r, source), [OPEN], "{source}");
  }
  assert_eq!(callees(&r, "of"), ["p/Tax.kt::shop.p::Rate Exact"]);
  assert_eq!(
    callees(&r, "Box.go"),
    [
      "p/Near.kt::shop.p::Box::Deep Exact",
      "p/Tax.kt::shop.p::Rate::Inner Exact",
      "[unresolved] Abs Ambiguous",
      "[unresolved] Shut Ambiguous",
      "[unresolved] Face Ambiguous",
      "[unresolved] Single Ambiguous",
    ]
  );
  let out = ok(&r, &["callers", "Tax", "."]);
  assert!(out.contains("## 3 construction(s) of class Tax:"), "{out}");
  // `None.kt` may build it. `Out.kt` says whose `Tax` it means.
  assert!(
    out.contains("in t/None.kt::shop.t::none") && !out.contains("Out.kt"),
    "{out}"
  );
}

#[test]
fn a_kotlin_function_takes_the_call_from_a_class_of_its_name() {
  // `fun Job()` beside `interface Job`, and beside a class of the name.
  let r = Repo::new();
  r.write(
    "a/Job.kt",
    "package a\n\ninterface Job\nfun Job(): Job = object : Job {}\n",
  );
  r.write("a/Tax.kt", "package a\n\nclass Tax(val rate: Int)\n");
  r.write(
    "a/Fun.kt",
    "package a\n\nfun Tax(rate: String) = rate.length\n",
  );
  r.write(
    "a/Use.kt",
    "package a\n\nfun use() {\n  Job()\n  Tax(1)\n}\n",
  );
  // Star imports are one scope, whichever brings the function in.
  r.write("b/Tax.kt", "package b\n\nclass Levy\n");
  r.write("c/Fun.kt", "package c\n\nfun Levy(f: () -> Unit) = f()\n");
  r.write(
    "d/Use.kt",
    "package d\n\nimport b.*\nimport c.*\n\nfun stars() = Levy { }\n",
  );
  assert_eq!(
    callees(&r, "use"),
    ["a/Job.kt::a::Job Exact", "a/Fun.kt::a::Tax Exact"]
  );
  assert_eq!(callees(&r, "stars"), ["c/Fun.kt::c::Levy Exact"]);
  // The call is the function's, and no construction of the interface.
  let out = ok(&r, &["callers", "a.Job", "."]);
  assert!(out.contains("## 1 caller(s) of a/Job.kt::a::Job:"), "{out}");
  assert!(!out.contains("construction(s) of"), "{out}");
}

#[test]
fn a_kotlin_name_means_the_nearest_class() {
  let r = Repo::new();
  // Two files of a package may each have a private class of one name.
  for file in ["one", "two"] {
    r.write(
      &format!("p/{file}.kt"),
      &format!("package p\n\nprivate class Item\n\nfun {file}() = Item()\n"),
    );
  }
  // No `package` line, and a Python class of the same whole name.
  r.write(
    "Main.kt",
    "class Levy\n\nfun main() {\n  Levy()\n  Tax()\n}\n",
  );
  r.write("m.py", "class Tax:\n    pass\n");
  // `Duty` is `q.Tax` in this file, not `q.Duty`.
  r.write("q/All.kt", "package q\n\nclass Tax\nclass Duty\n");
  r.write(
    "s/As.kt",
    "package s\n\nimport q.Tax as Duty\n\nfun renamed() = Duty()\n",
  );
  // The package comes before a star import, and an import before both.
  r.write("near/Tax.kt", "package near\n\nclass Tax\n");
  r.write(
    "near/Use.kt",
    "package near\n\nimport q.*\n\nfun nearest() = Tax()\n",
  );
  r.write(
    "near/Out.kt",
    "package near\n\nimport kotlin.text.Tax\n\nfun outside() = Tax()\n",
  );
  assert_eq!(callees(&r, "nearest"), ["near/Tax.kt::near::Tax Exact"]);
  assert_eq!(callees(&r, "outside"), [OPEN]);
  assert_eq!(callees(&r, "one"), ["p/one.kt::p::Item Exact"]);
  assert_eq!(callees(&r, "two"), ["p/two.kt::p::Item Exact"]);
  assert_eq!(callees(&r, "Main.kt:main"), ["Main.kt::Levy Exact", OPEN]);
  assert_eq!(callees(&r, "renamed"), ["[unresolved] Duty Ambiguous"]);
}

#[test]
fn a_kotlin_or_scala_name_the_function_binds_is_no_class_in_scope() {
  // ktor has a test with a `data class TestCase` of its own, beside a star
  // import that brings another one in.
  let r = Repo::new();
  let kt = [
    ("class_", "() {\n  data class Tax(val x: Int)\n  Tax(1)\n}"),
    ("fun_", "() {\n  fun Tax(x: Int) = x\n  Tax(1)\n}"),
    ("val_", "() {\n  val Tax = ::make\n  Tax(1)\n}"),
    ("param", "(Tax: (Int) -> Int) = Tax(1)"),
    ("lambda", "(xs: List<F>) = xs.map { Tax -> Tax(1) }"),
    ("anon", "() = fun(Tax: F) = Tax(1)"),
  ];
  let sc = [
    (
      "s_class",
      "() = {\n    case class Tax(x: Int)\n    Tax(1)\n  }",
    ),
    ("s_def", "() = {\n    def Tax(x: Int) = x\n    Tax(1)\n  }"),
    ("s_val", "() = {\n    val Tax = make _\n    Tax(1)\n  }"),
    ("s_param", "(a: Int)(Tax: Int => Int) = Tax(1)"),
    ("s_lambda", "(xs: List[F]) = xs.map(Tax => Tax(1))"),
    ("s_lambda2", "(xs: List[F]) = xs.map { (i, Tax) => Tax(1) }"),
  ];
  let fun = |(name, body): &(&str, &str)| format!("fun {name}{body}\n\n");
  let def = |(name, body): &(&str, &str)| format!("  def {name}{body}\n\n");
  let (kt_all, sc_all): (String, String) =
    (kt.iter().map(fun).collect(), sc.iter().map(def).collect());
  r.write("p/Tax.kt", "package p\n\nclass Tax(val rate: Int)\n");
  r.write(
    "p/Own.kt",
    &format!("package p\n\nfun plain(rate: Int) {{\n  val tax = Tax(rate)\n}}\n\n{kt_all}"),
  );
  r.write("q/Tax.scala", "package q\n\ncase class Tax(rate: Int)\n");
  r.write(
    "q/Own.scala",
    &format!(
      "package q\n\nobject Own {{\n  def s_plain(rate: Int) = {{\n    val tax = Tax(rate)\n  }}\n\n{sc_all}}}\n"
    ),
  );
  for (source, _) in kt.iter().chain(&sc) {
    let found = callees(&r, source);
    assert!(
      found.contains(&OPEN.to_string()) && !found.iter().any(|c| c.ends_with("::Tax Exact")),
      "{source}: {found:?}"
    );
  }
  assert_eq!(callees(&r, "plain"), ["p/Tax.kt::p::Tax Exact"]);
  assert_eq!(callees(&r, "s_plain"), ["q/Tax.scala::q::Tax Exact"]);
}

#[test]
fn a_kotlin_class_declared_once_per_platform_keeps_every_candidate() {
  let r = Repo::new();
  r.write(
    "common/Tax.kt",
    "package p\n\nexpect class Tax(rate: Int)\n",
  );
  r.write("jvm/Tax.kt", "package p\n\nactual class Tax(rate: Int)\n");
  r.write("common/Use.kt", "package p\n\nfun use() = Tax(1)\n");
  assert_eq!(callees(&r, "use"), [OPEN]);
  for file in ["common/Tax.kt", "jvm/Tax.kt"] {
    let out = ok(&r, &["callers", &format!("{file}:Tax"), "."]);
    assert!(out.starts_with("# 0 caller(s)"), "{out}");
    assert!(out.contains("in common/Use.kt::p::use"), "{out}");
  }
}

#[test]
fn kotlin_builds_java_classes() {
  // A Java class without a constructor of its own has nothing else to call.
  let r = Repo::new();
  r.write("J.java", "package p;\npublic class J { }\n");
  r.write(
    "K.java",
    "package p;\npublic class K { public K(int x) { } }\n",
  );
  r.write("Use.kt", "package p\n\nfun use() {\n  J()\n  K(1)\n}\n");
  assert_eq!(
    callees(&r, "use"),
    ["J.java::p::J Exact", "K.java::p::K::K Exact"]
  );
}

#[test]
fn a_scala_class_has_callers() {
  let r = Repo::new();
  r.write(
    "Shop.scala",
    "/*\n * License\n */\n\npackage shop\n\ncase class Tax(rate: Int)\nclass Plain(x: Int)\n\
     object Plain { def apply(x: Int): Plain = new Plain(x) }\n\
     trait Tr\nobject Tr { def apply(): Tr = new Tr {} }\n\
     object Store {\n  case class Item(n: Int)\n  def make() = {\n    Item(1)\n    Tax(2)\n    Plain(3)\n    Tr()\n  }\n}\n",
  );
  r.write(
    "Use.scala",
    "package shop\npackage inner\n\nimport Store.Item\n\nobject Use { def use() = {\n  Item(2)\n  Tax(3)\n} }\n",
  );
  r.write(
    "Far.scala",
    "package far\n\nimport shop.{Tax, Plain => P}\nimport shop.Store._\n\n\
     object Far { def far() = {\n  Tax(1)\n  Item(2)\n  P(3)\n} }\n",
  );
  r.write(
    "None.scala",
    "package none\n\nobject No { def no() = Tax(1) }\n",
  );
  r.write(
    "Out.scala",
    "package out\n\nimport scala.util.Tax\n\nobject Out { def out() = Tax(1) }\n",
  );
  let (item, tax) = (
    "Shop.scala::shop::Store::Item Exact",
    "Shop.scala::shop::Tax Exact",
  );
  assert_eq!(
    callees(&r, "make"),
    [
      item,
      tax,
      "Shop.scala::shop::Plain Exact",
      "[unresolved] Tr Ambiguous"
    ]
  );
  assert_eq!(callees(&r, "use"), [item, tax]);
  assert_eq!(callees(&r, "far"), [tax, item, "[unresolved] P Ambiguous"]);
  assert_eq!(callees(&r, "no"), [OPEN]);
  assert_eq!(callees(&r, "out"), [OPEN]);
  let out = ok(&r, &["callers", "Tax", "."]);
  assert!(
    out.contains("None.scala:3") && !out.contains("Out.scala"),
    "{out}"
  );
}

#[test]
fn a_scala_star_import_comes_before_the_package_s_other_files() {
  let r = Repo::new();
  let all = "case class Tax(x: Int)\ncase class Levy(x: Int)\n";
  r.write(
    "near/All.scala",
    &format!("package near\n\n{all}case class Duty(x: Int)\n"),
  );
  r.write("far/All.scala", &format!("package far\n\n{all}"));
  r.write(
    "near/Use.scala",
    "package near\n\nimport far._\n\ncase class Levy(x: Int)\n\n\
     object Use { def use() = { Tax(1); Levy(1); Duty(1) } }\n",
  );
  assert_eq!(
    callees(&r, "use"),
    [
      // `far` may hold a `Duty` that this graph doesn't see.
      "near/All.scala::near::Duty Inferred",
      "near/Use.scala::near::Levy Exact",
      "far/All.scala::far::Tax Exact",
    ]
  );
}

#[test]
fn a_scala_class_and_its_companion_see_no_type_of_each_other() {
  // cats' `class Ior` builds Scala's own `Left`, not the one `object Ior`
  // declares. An import brings that one in.
  let r = Repo::new();
  r.write(
    "Ior.scala",
    "package data\n\nsealed abstract class Ior {\n  case class Mine(a: Int)\n  def outside = Left(1)\n\
     \x20 def inside = Mine(1)\n}\n\nobject Ior {\n  case class Left(a: Int)\n  def own = Left(1)\n\
     \x20 def no = Mine(1)\n}\n",
  );
  r.write(
    "Free.scala",
    "package data\n\nimport data.Free._\n\nclass Free {\n  def brought = Pure(1)\n}\n\n\
     object Free {\n  case class Pure(a: Int)\n}\n",
  );
  r.write(
    "Rev.scala",
    "package data\n\nobject Rev {\n  case class Left(a: Int)\n}\n\nclass Rev {\n  def rev = Left(1)\n}\n",
  );
  let left = "Ior.scala::data::Ior::Left Exact";
  for source in ["outside", "rev"] {
    assert_eq!(callees(&r, source), ["[unresolved] Left Ambiguous"]);
  }
  assert_eq!(callees(&r, "inside"), ["Ior.scala::data::Ior::Mine Exact"]);
  assert_eq!(callees(&r, "own"), [left]);
  assert_eq!(callees(&r, "no"), ["[unresolved] Mine Ambiguous"]);
  assert_eq!(
    callees(&r, "brought"),
    ["Free.scala::data::Free::Pure Exact"]
  );
}

/// Another file does not see it, so it stands before no class.
#[test]
fn a_private_kotlin_name_hides_the_class_in_its_own_file_only() {
  for (tax, own) in [
    ("fun Tax(rate: Int) = rate", "p/Own.kt::p::Tax Exact"),
    ("val Tax: (Int) -> Int = { it }", OPEN),
  ] {
    let r = Repo::new();
    r.write("q/Tax.kt", "package q\n\nclass Tax(val rate: Int)\n");
    let head = "package p\n\nimport q.*\n\n";
    r.write(
      "p/Own.kt",
      &format!("{head}private {tax}\n\nfun own() = Tax(1)\n"),
    );
    r.write("p/Use.kt", &format!("{head}fun use() = Tax(1)\n"));
    assert_eq!(callees(&r, "own"), [own], "{tax}");
    assert_eq!(callees(&r, "use"), ["q/Tax.kt::q::Tax Exact"], "{tax}");
  }
}

/// `q.Tax()` starts at the package, whatever Java class has a constructor of the name.
#[test]
fn a_java_constructor_hides_no_kotlin_class_of_another_package() {
  for access in ["public", "private"] {
    let r = Repo::new();
    let tax = format!("package p;\n\npublic class Tax {{\n  {access} Tax() {{}}\n}}\n");
    r.write("p/Tax.java", &tax);
    r.write("q/Tax.kt", "package q\n\nclass Tax\n");
    r.write("Use.kt", "package r\n\nfun use() = q.Tax()\n");
    assert_eq!(
      callees(&r, "use"),
      ["q/Tax.kt::q::Tax Inferred"],
      "{access}"
    );
  }
}

/// A struct and a value can share a name in Rust, and a literal builds the struct.
#[test]
fn no_value_hides_the_struct_of_a_rust_literal() {
  let r = Repo::new();
  r.write("src/model.rs", "pub struct point { pub x: i32 }\n");
  r.write(
    "src/lib.rs",
    "pub mod model;\nuse crate::model::point;\n\n\
     pub fn make(point: i32) -> point {\n  point { x: point }\n}\n",
  );
  assert_eq!(callees(&r, "make"), ["src/model.rs::point Exact"]);
}

/// Python hands the class to each of these, unless one is a `@staticmethod`.
#[test]
fn a_static_python_hook_is_not_given_its_class() {
  for (hook, want) in [
    ("def __class_getitem__(cls, item):", "m.py::Tax Exact"),
    (
      "@builtins.staticmethod\n    def __class_getitem__(cls):",
      "[unresolved] cls Ambiguous",
    ),
    ("@staticmethod\n    def __new__(cls):", "m.py::Tax Exact"),
  ] {
    let r = Repo::new();
    r.write(
      "m.py",
      &format!("class Tax:\n    {hook}\n        return cls()\n"),
    );
    let name = if hook.contains("__new__") {
      "Tax.__new__"
    } else {
      "Tax.__class_getitem__"
    };
    assert_eq!(callees(&r, name), [want], "{hook}");
  }
}

/// The self type of a trait can name a type that the trait itself has.
#[test]
fn a_scala_self_type_can_lead_back_to_its_trait() {
  let r = Repo::new();
  r.write(
    "a.scala",
    "package p\n\ntrait A {\n  self: A#B =>\n  class B extends C\n  class Tax(n: Int)\n  \
     def make = Tax(1)\n  def other = Rate(1)\n}\n\nclass C {\n  class Rate(n: Int)\n}\n\n\
     sealed case class Open(n: Int)\nsealed abstract class Shut(n: Int)\n\n\
     object Use {\n  def open = Open(1)\n  def shut = Shut(1)\n}\n",
  );
  assert_eq!(callees(&r, "A.make"), ["a.scala::p::A::Tax Exact"]);
  assert_eq!(callees(&r, "A.other"), ["a.scala::p::C::Rate Exact"]);
  assert_eq!(callees(&r, "Use.open"), ["a.scala::p::Open Exact"]);
  assert_eq!(callees(&r, "Use.shut"), ["[unresolved] Shut Ambiguous"]);

  // The answer for one trait does not depend on which one is asked for first.
  let f = "  def f = Tax(1)\n";
  let b = "  trait B extends X { def g = Tax(1) }\n";
  let found = [[f, b], [b, f]].map(|[first, second]| {
    let r = Repo::new();
    let head = "package p\n\ntrait Base { trait X { case class Tax(n: Int) } }\n\n\
                trait A {\n  self: A#B with Base =>\n";
    r.write("a.scala", &[head, first, second, "}\n"].concat());
    callees(&r, "A.f")
  });
  assert_eq!(found[0], found[1]);
}

/// In a method with a `self`, `self::Tax(1)` still is the one of the module.
#[test]
fn self_in_a_path_is_the_module_and_no_value() {
  let r = Repo::new();
  r.write(
    "Cargo.toml",
    "[package]\nname = \"shop\"\nversion = \"0.1.0\"\n",
  );
  r.write(
    "src/lib.rs",
    "pub mod a;\npub mod b;\npub mod model;\nuse crate::a::start as new;\nuse crate::b::helper;\n\
     use crate::model::Tax;\n\npub struct Own(pub i32);\npub struct Host;\n\nimpl Host {\n  \
     pub fn imported(&self) {\n    self::Tax(1);\n  }\n  pub fn own(&self) {\n    self::Own(1);\n  }\n  \
     pub fn function(&self) {\n    self::new();\n    self::helper();\n  }\n}\n",
  );
  r.write("src/model.rs", "pub struct Tax(pub i32);\n");
  r.write("src/a.rs", "pub fn start() {}\n");
  r.write("src/b.rs", "pub fn start() {}\npub fn helper() {}\n");
  assert_eq!(callees(&r, "Host.imported"), ["src/model.rs::Tax Exact"]);
  assert_eq!(callees(&r, "Host.own"), ["src/lib.rs::Own Exact"]);
  assert_eq!(
    callees(&r, "Host.function"),
    ["src/a.rs::start Exact", "src/b.rs::helper Exact"]
  );
}

/// What a module gives to the class's name is not the class when it is an object of it.
#[test]
fn a_python_name_that_is_an_object_builds_nothing() {
  let r = Repo::new();
  let class = "class Tax:\n    def __call__(self, n):\n        return n\n\n\n";
  let used = "\n\n\ndef use():\n    return Tax(2)\n";
  for (file, statement, target) in [
    ("single.py", "Tax = Tax()", OPEN),
    ("made.py", "Tax = Tax.make()", OPEN),
    ("typed.py", "Tax = Tax[int]()", OPEN),
    ("late.py", "Tax = lambda n, old=Tax: n", OPEN),
    (
      "other.py",
      "if __name__ != \"__main__\":\n    Tax = print",
      OPEN,
    ),
    ("wrapped.py", "Tax = wrap(Tax)", "wrapped.py::Tax Exact"),
    ("again.py", "Tax = wrap(1)(Tax)", "again.py::Tax Exact"),
    (
      "main.py",
      "if __name__ == \"__main__\":\n    Tax = print",
      "main.py::Tax Exact",
    ),
  ] {
    r.write(file, &format!("{class}{statement}{used}"));
    assert_eq!(callees(&r, &format!("{file}:use")), [target], "{statement}");
  }
  // The last import of a line counts.
  r.write("a.py", "class Rate:\n    pass\n");
  r.write("b.py", "class Rate:\n    pass\n");
  r.write(
    "line.py",
    "from a import Rate; from b import Rate\n\n\ndef both():\n    return Rate()\n",
  );
  assert_eq!(callees(&r, "both"), ["b.py::Rate Exact"]);
  // `cls` is the class where a `classmethod` says so, and not where another one does.
  r.write(
    "cls.py",
    "class Duty:\n    @classmethod\n    def build(cls):\n        return cls()\n\n    \
     @traced_classmethod\n    def trace(cls):\n        return cls()\n",
  );
  assert_eq!(callees(&r, "Duty.build"), ["cls.py::Duty Exact"]);
  let traced = "[unresolved] traced_classmethod Ambiguous";
  assert_eq!(
    callees(&r, "Duty.trace"),
    [traced, "[unresolved] cls Ambiguous"]
  );
}
