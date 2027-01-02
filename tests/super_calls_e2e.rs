//! A call on `super` reaches the method of a class that the caller's extends, and never the
//! caller's own class (#168).

mod common;

use common::{stderr, stdout, Repo};

fn callees(r: &Repo, name: &str, rebuild: bool) -> Vec<String> {
  let mut args = vec!["callees", name, "."];
  args.extend(rebuild.then_some("--rebuild"));
  let out = r.run(&args);
  assert!(out.status.success(), "{name}: {}", stderr(&out));
  let text = stdout(&out).replace('\\', "/");
  let rows = text.lines().skip(1).filter(|l| !l.is_empty());
  let words = rows.map(|l| l.split_whitespace().skip(1).collect::<Vec<_>>().join(" "));
  words.filter(|row| !row.contains("] super ")).collect()
}

/// A base with `load` and `open`, and a class that overrides both and calls the base's.
const LANGUAGES: &[(&str, &str, &str)] = &[
  (
    "ts",
    "export class Base { load() {} open() {} }\n",
    "import { Base } from './base';\n\
     export class Cart extends Base { load() { super.load(); } open() { super.load(); } }\n",
  ),
  (
    "js",
    "export class Base { load() {} open() {} }\n",
    "import { Base } from './base';\n\
     export class Cart extends Base { load() { super.load(); } open() { super.load(); } }\n",
  ),
  (
    "py",
    "class Base:\n    def load(self): pass\n\n    def open(self): pass\n",
    "from base import Base\n\n\nclass Cart(Base):\n    def load(self): super().load()\n\n    \
     def open(self): super(Cart, self).load()\n",
  ),
  (
    "java",
    "class Base { void load() {} void open() {} }\n",
    "class Cart extends Base {\n  void load() { super.load(); }\n  void open() { super.load(); }\n}\n",
  ),
  (
    "kt",
    "package p\nopen class Base {\n  open fun load() {}\n  open fun open() {}\n}\n",
    "package p\nclass Cart : Base() {\n  override fun load() { super.load() }\n  \
     override fun open() { super.load() }\n}\n",
  ),
  (
    "scala",
    "package p\nclass Base {\n  def load() = 1\n  def open() = 1\n}\n",
    "package p\nclass Cart extends Base {\n  override def load() = super.load()\n  \
     override def open() = super.load()\n}\n",
  ),
  (
    "cs",
    "class Base { public virtual void load() {} public virtual void open() {} }\n",
    "class Cart : Base {\n  public override void load() { base.load(); }\n  \
     public override void open() { base.load(); }\n}\n",
  ),
  (
    "php",
    "<?php\nclass Base { function load() {} function open() {} }\n",
    "<?php\nclass Cart extends Base {\n  function load() { parent::load(); }\n  \
     function open() { PARENT::load(); }\n}\n",
  ),
];

#[test]
fn a_call_on_super_is_one_of_the_bases_method() {
  for (ext, base, cart) in LANGUAGES {
    let (base_file, cart_file) = (format!("base.{ext}"), format!("cart.{ext}"));
    let r = Repo::new();
    r.write(&base_file, base);
    r.write(&cart_file, cart);
    let package = if matches!(*ext, "kt" | "scala") {
      "p::"
    } else {
      ""
    };
    let want = format!("{base_file}::{package}Base::load (Exact)");
    for method in ["Cart.load", "Cart.open"] {
      assert_eq!(callees(&r, method, true), [want.as_str()], "{ext} {method}");
    }
    // In one file.
    let r = Repo::new();
    let cart = cart.replace("<?php\n", "").replace("package p\n", "");
    let cart = cart.lines().filter(|l| !l.contains("import "));
    let text = format!("{base}{}\n", cart.collect::<Vec<_>>().join("\n"));
    r.write(&base_file, &text);
    for method in ["Cart.load", "Cart.open"] {
      assert_eq!(callees(&r, method, true), [want.as_str()], "{ext} {method}");
    }
  }
}

/// The base comes from outside of the project, so no `load` in it is meant, also not the one
/// of another class with such a base.
#[test]
fn a_method_of_an_outside_base_is_none_of_the_project() {
  for (ext, _, cart) in LANGUAGES {
    let r = Repo::new();
    r.write(&format!("cart.{ext}"), cart);
    for with_another in [false, true] {
      if with_another {
        r.write(&format!("shop.{ext}"), &cart.replace("Cart", "Shop"));
      }
      for method in ["Cart.load", "Cart.open"] {
        let found = callees(&r, method, true);
        assert_eq!(found, ["[unresolved] load (Ambiguous)"], "{ext} {method}");
      }
    }
  }
}

/// A class can have a method from a trait, and the graph has no edge for that.
#[test]
fn a_method_of_the_base_can_be_one_of_a_trait_in_php() {
  let r = Repo::new();
  r.write("saves.php", "<?php\ntrait Saves { function load() {} }\n");
  r.write("base.php", "<?php\nclass Base { use Saves; }\n");
  r.write(
    "cart.php",
    "<?php\nclass Cart extends Base { function go() { parent::load(); } }\n\
     class Zoo { function load() {} }\n",
  );
  assert_eq!(callees(&r, "go", false), ["[unresolved] load (Ambiguous)"]);
  for (method, is_listed) in [("Saves.load", true), ("Zoo.load", false)] {
    let out = stdout(&r.run(&["callers", method, "."]));
    assert_eq!(out.contains("cart.php:2"), is_listed, "{out}");
  }
  // Nor is it sure in one file.
  let r = Repo::new();
  r.write(
    "cart.php",
    "<?php\ntrait Saves { function load() {} }\nclass Base {}\n\
     class Cart extends Base { function go() { parent::load(); } }\n",
  );
  assert_eq!(callees(&r, "go", false), ["[unresolved] load (Ambiguous)"]);
}

/// Python comes to the base of the first base before the second one, and Scala to the last
/// trait first. An interface has no method to call.
#[test]
fn a_call_on_super_follows_the_order_of_the_bases() {
  let open = "[unresolved] load (Ambiguous)";
  for (file, types, text, want, apart) in [
    (
      "cart.py",
      "class X:\n    def load(self): pass\n\n\nclass A(X): pass\n\n\n\
       class B:\n    def load(self): pass\n",
      "from types_ import A, B\n\n\nclass Cart(A, B):\n    def go(self): super().load()\n",
      "types_.py::X::load (Exact)",
      open,
    ),
    (
      "Cart.scala",
      "package p\ntrait Base { def load() = 1 }\ntrait LateBase { def load() = 2 }\n\
       trait Late extends LateBase\n",
      "package p\nclass Cart extends Base with Late { def go() = super.load() }\n",
      "types_.scala::p::LateBase::load (Exact)",
      open,
    ),
    (
      "cart.ts",
      "export class Top { load() {} }\nexport class Mid extends Top {}\n\
       export interface Runner { load(): void; }\n",
      "import { Mid, Runner } from './types_';\n\
       export class Cart extends Mid implements Runner { go() { super.load(); } load() {} }\n",
      "types_.ts::Top::load (Exact)",
      "types_.ts::Top::load (Exact)",
    ),
  ] {
    let (_, ext) = file.split_once('.').unwrap();
    let r = Repo::new();
    r.write(&format!("types_.{ext}"), types);
    r.write(file, text);
    assert_eq!(callees(&r, "go", false), [apart], "{file}");
    // In one file.
    let r = Repo::new();
    let text = text.replace("package p\n", "");
    let text: Vec<&str> = text.lines().filter(|l| !l.contains("import ")).collect();
    r.write(
      &format!("types_.{ext}"),
      &(types.to_string() + &text.join("\n")),
    );
    assert_eq!(callees(&r, "go", false), [want], "{file}");
  }
}

/// A base of the base in another file, which can have the method before the next one.
#[test]
fn a_base_of_another_file_can_come_first() {
  let r = Repo::new();
  let text = "from other import Other\n\n\nclass Mid(Other): pass\n\n\n\
              class Root:\n    def load(self): pass\n\n\n\
              class Cart(Mid, Root):\n    def go(self): super().load()\n";
  r.write("cart.py", text);
  r.write("other.py", "class Other: pass\n");
  let root = "cart.py::Root::load (Inferred)";
  assert_eq!(callees(&r, "go", false), [root]);
  r.write("other.py", "class Other:\n    def load(self): pass\n");
  let open = "[unresolved] load (Ambiguous)";
  assert_eq!(callees(&r, "go", false), [open]);
  assert_eq!(callees(&r, "go", true), [open]);
}

/// A base under the name that an import gives it. The graph has no import edges for PHP, so
/// there the call is listed only.
#[test]
fn a_renamed_base_has_the_method() {
  for (base, text, cart) in [
    (
      "base.ts",
      "export class Base { load() {} }\n",
      "import { Base as Parent } from './base';\n\
       export class Cart extends Parent { load() { super.load(); } }\n",
    ),
    (
      "base.py",
      "class Base:\n    def load(self): pass\n",
      "from base import Base as Parent\n\n\nclass Cart(Parent):\n    \
       def load(self): super().load()\n",
    ),
    (
      "base.php",
      "<?php\nnamespace App;\nclass Base { function load() {} }\n",
      "<?php\nuse App\\Base as Parent_;\n\
       class Cart extends Parent_ { function load() { parent::load(); } }\n",
    ),
  ] {
    let r = Repo::new();
    r.write(base, text);
    let file = base.replace("base", "cart");
    r.write(&file, cart);
    let out = stdout(&r.run(&["callers", "Base.load", "."]));
    let row = out.lines().find(|l| l.starts_with(&format!("{file}:")));
    let row = row.unwrap_or_else(|| panic!("{base}: {out}"));
    assert_eq!(row.ends_with("(Inferred)"), !file.ends_with("php"), "{out}");
  }
}

/// `super` of another class, of its result, or a plain name.
#[test]
fn other_calls_with_super_are_not_on_the_base() {
  for (file, text, want) in [
    (
      "chain.py",
      "class Base:\n    def client(self): pass\n\n    def load(self): pass\n\n\n\
       class Cart(Base):\n    def go(self): super().client().load()\n",
      "chain.py::Base::load (Inferred)",
    ),
    (
      "skip.py",
      "class Top:\n    def load(self): pass\n\n\nclass Mid(Top):\n    \
       def load(self): pass\n\n\nclass Cart(Mid):\n    \
       def go(self): super(Mid, self).load()\n",
      "[unresolved] load (Ambiguous)",
    ),
    (
      "shop.cpp",
      "struct Base { void load() {} };\nstruct Other { void load() {} };\n\
       struct Cart : Base { void go(Other* super) { super->load(); } };\n",
      "[unresolved] load (Ambiguous)",
    ),
    (
      "shop.rb",
      "class Base\n  def load\n  end\nend\n\nclass Cart < Base\n  def go\n    \
       super.load\n  end\nend\n",
      "shop.rb::Base::load (Inferred)",
    ),
  ] {
    let r = Repo::new();
    r.write(file, text);
    let found = callees(&r, "go", false);
    let found: Vec<_> = found.iter().filter(|row| row.contains("load")).collect();
    assert_eq!(found, [want], "{file}");
  }
}

/// Nor does a method call itself by a call on another object, as a wrapper does, unless the
/// type of that object is its own. Another class with the method is listed, and not taken.
#[test]
fn a_call_on_another_object_is_not_the_caller() {
  let open = "[unresolved] settle (Ambiguous)";
  for (file, text, other) in [
    (
      "Log.java",
      "class Log { Sink sink; void settle() { sink.settle(); } }\n",
      "class Zoo { void settle() {} }\n",
    ),
    (
      "log.py",
      "class Log:\n    def settle(self): self.sink.settle()\n",
      "\n\nclass Zoo:\n    def settle(self): pass\n",
    ),
    (
      "log.ts",
      "class Log { settle() { this.sink.settle(); } }\n",
      "class Zoo { settle() {} }\n",
    ),
    (
      "log.js",
      "class Log { settle() { this.sink.settle(); } }\n",
      "class Zoo { settle() {} }\n",
    ),
    (
      "log.go",
      "package p\n\ntype Log struct{ sink Sink }\n\nfunc (l *Log) settle() { l.sink.settle() }\n",
      "type Zoo struct{}\n\nfunc (z *Zoo) settle() {}\n",
    ),
    (
      "log.rs",
      "pub struct Log<T> { sink: T }\nimpl<T> Log<T> { pub fn settle(&self) { self.sink.settle() } }\n",
      "pub struct Zoo;\nimpl Zoo { pub fn settle(&self) {} }\n",
    ),
  ] {
    let package = if file.ends_with(".go") { "p::" } else { "" };
    let settle = format!("{file}::{package}Log::settle");
    let apart = file.replace("og.", "oo.");
    for (zoo, first, second) in [
      (file, String::new(), format!("{text}{other}")),
      (&apart, text.to_string(), other.replace("type Zoo", "package p\n\ntype Zoo")),
    ] {
      let r = Repo::new();
      r.write(file, text);
      assert_eq!(callees(&r, &settle, false), [open], "{file}");
      if !first.is_empty() {
        r.write(file, &first);
      }
      r.write(zoo, &second);
      for rebuild in [false, true] {
        assert_eq!(callees(&r, &settle, rebuild), [open], "{file} {zoo}");
        let callers = stdout(&r.run(&["callers", "Zoo.settle", "."]));
        let row = format!("in {settle} recv=");
        assert!(callers.contains(&row), "{file} {zoo}: {callers}");
      }
    }
  }
  // A function has no class that could be the type of `sink`.
  for (file, text) in [
    ("log.cpp", "void settle(Sink* sink) { sink->settle(); }\n"),
    ("Log.kt", "fun settle(sink: Any) { sink.settle() }\n"),
    ("log.scala", "def settle(sink: Any) = sink.settle()\n"),
    ("log.py", "def settle(sink): sink.settle()\n"),
  ] {
    let r = Repo::new();
    r.write(file, text);
    assert_eq!(callees(&r, "settle", false), [open], "{file}");
  }
  // With a type from outside of the project it is none of the project's.
  let r = Repo::new();
  r.write(
    "log.ts",
    "import { Sink } from 'net';\nclass Log { sink: Sink; settle() { this.sink.settle(); } }\n\
     class Zoo { settle() {} }\n",
  );
  assert_eq!(callees(&r, "Log.settle", false), [open]);
  for class in ["Log", "Zoo"] {
    let callers = stdout(&r.run(&["callers", &format!("{class}.settle"), "."]));
    assert!(!callers.contains("log.ts:"), "{class}: {callers}");
  }
  let r = Repo::new();
  let log =
    "class Log { next: Log; settle() { this.next.settle(); } }\nclass Zoo { settle() {} }\n";
  r.write("log.ts", log);
  let own = "log.ts::Log::settle (Exact)";
  assert_eq!(callees(&r, "log.ts::Log::settle", false), [own]);
  // Of its own class or one below it.
  r.write(
    "log.ts",
    &format!("{log}class Sub extends Log {{ settle() {{}} }}\n"),
  );
  assert_eq!(callees(&r, "log.ts::Log::settle", false), [open]);
  for class in ["Log", "Sub"] {
    let callers = stdout(&r.run(&["callers", &format!("{class}.settle"), "."]));
    assert!(callers.contains("log.ts:1 "), "{class}: {callers}");
  }
}

/// An interface's method has a body to call in Java and Kotlin, and a class comes before it.
#[test]
fn a_call_on_super_can_reach_an_interface() {
  let java = [
    (
      "Greets.java",
      "interface Greets { default void load() {} }\n",
    ),
    ("Base.java", "class Base implements Greets {}\n"),
    (
      "Cart.java",
      "class Cart extends Base { void go() { super.load(); } }\n",
    ),
  ];
  let kotlin = [
    (
      "a/Base.kt",
      "package a\ninterface Base { fun load() = 1 }\n",
    ),
    (
      "b/Cart.kt",
      "package b\ninterface Base { fun load() = 2 }\n\
       class Cart : Base { fun go() = super.load() }\n",
    ),
    ("c.kt", "package c\n"),
  ];
  for (files, want) in [
    (java, "Greets.java::Greets::load (Exact)"),
    (kotlin, "b/Cart.kt::b::Base::load (Exact)"),
  ] {
    let r = Repo::new();
    for (file, text) in files {
      r.write(file, text);
    }
    assert_eq!(callees(&r, "go", false), [want]);
  }
  // Behind a class, also where it is written first.
  let cart = "class Cart : Greets, Base() { fun go() { super.load() } }\n";
  let (greets, base) = (
    "interface Greets { fun load() }\n",
    "open class Base { open fun load() {} }\n",
  );
  for (own, other, want) in [
    (
      format!("{greets}{base}{cart}"),
      "",
      "Cart.kt::Base::load (Exact)",
    ),
    (cart.to_string(), base, "Other.kt::Base::load (Exact)"),
    // One from outside of the project can have the method.
    (
      format!("{greets}{cart}"),
      "",
      "[unresolved] load (Ambiguous)",
    ),
    (cart.to_string(), greets, "[unresolved] load (Ambiguous)"),
    (
      "class Cart : Mid(), Greets { fun go() { super.load() } }\nopen class Mid : Base()\n"
        .to_string(),
      greets,
      "[unresolved] load (Ambiguous)",
    ),
  ] {
    let r = Repo::new();
    r.write("Cart.kt", &own);
    r.write("Other.kt", other);
    assert_eq!(callees(&r, "go", false), [want], "{own}{other}");
  }
}

/// The method of an outside base is none of the caller's class, which `callers` does not list
/// either. It can be the one behind a name that the graph cannot follow.
#[test]
fn callers_lists_no_call_on_super_for_the_caller_s_class() {
  let r = Repo::new();
  r.write(
    "cart.py",
    "import nn\n\n\nclass Cart(nn.Module):\n    def load(self): super().load()\n\n\n\
     class Shop(nn.Module):\n    def load(self): super().load()\n",
  );
  let callers = stdout(&r.run(&["callers", "Cart.load", "."]));
  assert!(callers.contains("Shop::load"), "{callers}");
  assert!(!callers.contains("Cart::load recv"), "{callers}");
  let json = stdout(&r.run(&["callers", "Cart.load", ".", "--json", "--compact"]));
  assert!(
    json.contains(r#""candidates":["cart.py::Cart::load"]"#),
    "{json}"
  );

  let r = Repo::new();
  for (file, text) in [
    ("real.ts", "export class Real { load() {} }\n"),
    ("barrel.ts", "export { Real as Parent } from './real';\n"),
    ("other.ts", "export class Parent { load() {} }\n"),
    (
      "cart.ts",
      "import { Parent } from './barrel';\n\
       export class Cart extends Parent { load() { super.load(); } }\n",
    ),
  ] {
    r.write(file, text);
  }
  let found = callees(&r, "Cart.load", false);
  assert_eq!(found, ["[unresolved] load (Ambiguous)"]);
  let callers = stdout(&r.run(&["callers", "Real.load", "."]));
  assert!(callers.contains("cart.ts:2"), "{callers}");
}

/// The base, its method and a class between them come and go in other files.
#[test]
fn an_update_finds_what_a_full_build_finds() {
  let r = Repo::new();
  let all = [
    ("Base.java", "class Base { void load() {} }\n"),
    (
      "Cart.java",
      "class Cart extends Mid { void load() { super.load(); } }\n",
    ),
    ("Mid.java", "class Mid extends Base {}\n"),
    ("Other.java", "class Other { void load() {} }\n"),
  ];
  for (file, text) in all {
    r.write(file, text);
  }
  assert_eq!(
    callees(&r, "Cart.load", false),
    ["Base.java::Base::load (Exact)"]
  );
  for (file, text) in [
    ("Mid.java", "class Mid extends Other {}\n"),
    ("Mid.java", "class Mid extends Base { void load() {} }\n"),
    ("Base.java", "class Base { }\n"),
    ("Mid.java", "class Mid { }\n"),
    all[2],
    all[0],
  ] {
    r.write(file, text);
    let updated = callees(&r, "Cart.load", false);
    assert_eq!(updated, callees(&r, "Cart.load", true), "{file}: {text}");
  }
}
