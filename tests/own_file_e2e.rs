//! A call without a receiver, or on `self`, reaches what the scopes around it have, from the
//! inside out, and not the last definition of its name in the file (#380).

mod common;

use common::{stderr, stdout, Repo};

fn callees(r: &Repo, name: &str, rebuild: bool) -> Vec<String> {
  let mut args = vec!["callees", name, "."];
  args.extend(rebuild.then_some("--rebuild"));
  let out = r.run(&args);
  assert!(out.status.success(), "{name}: {}", stderr(&out));
  let text = stdout(&out);
  let rows = text.lines().skip(1).filter(|l| !l.is_empty());
  let words = rows.map(|l| l.split_whitespace().skip(1).collect::<Vec<_>>().join(" "));
  words.collect()
}

/// A file, and what the one call in its `go` reaches.
type Case = (&'static str, &'static str, &'static str);

const SCOPES: &[Case] = &[
  (
    "cart.rs",
    "pub struct Cart;\n\
     impl Cart { pub fn go(&self) -> u8 { load() } }\n\
     fn load() -> u8 { 1 }\n\
     #[cfg(test)]\nmod tests { fn load() -> u8 { 2 } }\n",
    "cart.rs::load (Exact)",
  ),
  (
    "tested.rs",
    "fn load() -> u8 { 1 }\n\
     mod tests { fn load() -> u8 { 2 } struct T; impl T { fn go(&self) { load(); } } }\n\
     mod other { fn load() -> u8 { 3 } }\n",
    "tested.rs::tests::load (Exact)",
  ),
  (
    "own.rs",
    "mod a { pub fn load() {} pub struct A; impl A { fn load(&self) {} fn go(&self) { self::load(); } } }\n\
     mod b { pub fn load() {} }\n",
    "own.rs::a::load (Exact)",
  ),
  (
    "Outer.java",
    "class Outer {\n  static void load() {}\n  static class Inner { void go() { load(); } }\n}\n\
     class Other { static void load() {} }\n",
    "Outer.java::Outer::load (Exact)",
  ),
  (
    "Shop.cs",
    "class Shop { static void Load() {} class Inner { void Go() { Load(); } } }\n\
     class Zoo { static void Load() {} }\n",
    "Shop.cs::Shop::Load (Exact)",
  ),
  (
    "shop.cpp",
    "namespace a { int load() { return 1; } struct Cart { int go() { return load(); } }; }\n\
     namespace b { int load() { return 2; } }\n",
    "shop.cpp::a::load (Exact)",
  ),
  (
    "Shop.scala",
    "package p\nobject A { def load() = 1; class B { def go() = load() } }\nobject Z { def load() = 2 }\n",
    "Shop.scala::p::A::load (Exact)",
  ),
  (
    "Shop.kt",
    "package p\nclass A {\n  fun go() = load()\n  companion object {\n    fun load() = 1\n  }\n}\n\
     class Z { fun load() = 2 }\n",
    "Shop.kt::p::A::Companion::load (Exact)",
  ),
  (
    "shop.php",
    "<?php\nnamespace A { function load() {} class Cart { function go() { load(); } } }\n\
     namespace B { function load() {} }\n",
    "shop.php::A::load (Exact)",
  ),
  (
    "shop.rb",
    "def load; end\nclass Cart\n  def go; load(); end\nend\nclass Zoo\n  def load; end\nend\n",
    "shop.rb::load (Exact)",
  ),
];

/// The type `Base` has the method, and `Zoo` further down has nothing to do with the call.
const BASES: &[Case] = &[
  (
    "own.ts",
    "class Base { load() {} }\nclass Mid extends Base {}\n\
     class Cart extends Mid { go() { this.load(); } }\nclass Zoo { load() {} }\n",
    "own.ts::Base::load (Exact)",
  ),
  (
    "own.js",
    "class Base { load() {} }\nclass Mid extends Base {}\n\
     class Cart extends Mid { go() { this.load(); } }\nclass Zoo { load() {} }\n",
    "own.js::Base::load (Exact)",
  ),
  (
    "cls.py",
    "class Base:\n    def load(cls): pass\nclass Cart(Base):\n    @classmethod\n    \
     def go(cls): cls.load()\nclass Zoo:\n    def load(self): pass\n",
    "cls.py::Base::load (Exact)",
  ),
  (
    "own_type.rs",
    "trait Base { fn load() {} }\nstruct Cart;\nimpl Base for Cart {}\n\
     impl Cart { fn go() { Self::load(); } }\nstruct Zoo;\nimpl Zoo { fn load() {} }\n",
    "own_type.rs::Base::load (Exact)",
  ),
  (
    "own.py",
    "class Base:\n    def load(self): pass\nclass Cart(Base):\n    def go(self): self.load()\n\
     class Zoo:\n    def load(self): pass\n",
    "own.py::Base::load (Exact)",
  ),
  (
    "Own.java",
    "class Base { void load() {} }\nclass Cart extends Base { void go() { load(); } }\n\
     class Zoo { void load() {} }\n",
    "Own.java::Base::load (Exact)",
  ),
  (
    "This.java",
    "class Base<T> { void load() {} }\n\
     class Cart extends Base<String> implements Runnable { void go() { this.load(); } }\n\
     class Zoo { void load() {} }\n",
    "This.java::Base::load (Exact)",
  ),
  (
    "Own.cs",
    "class Base { public void Load() {} }\nclass Cart : Base { void Go() { Load(); } }\n\
     class Zoo { void Load() {} }\n",
    "Own.cs::Base::Load (Exact)",
  ),
  (
    "own.cpp",
    "struct Base { void load() {} };\nstruct Cart : Base { void go() { this->load(); } };\n\
     struct Zoo { void load() {} };\n",
    "own.cpp::Base::load (Exact)",
  ),
  (
    "Own.kt",
    "package p\nopen class Base { fun load() = 1 }\nclass Cart : Base() { fun go() = load() }\n\
     class Zoo { fun load() = 2 }\n",
    "Own.kt::p::Base::load (Exact)",
  ),
  (
    "Own.scala",
    "package p\ntrait Base { def load() = 1 }\ntrait Late { def load() = 2 }\n\
     class Cart extends Base with Late { def go() = load() }\nclass Zoo { def load() = 3 }\n",
    "Own.scala::p::Late::load (Exact)",
  ),
  (
    "own.rb",
    "class Base\n  def load; end\nend\nclass Cart < Base\n  def go; self.load; end\nend\n\
     class Zoo\n  def load; end\nend\n",
    "own.rb::Base::load (Exact)",
  ),
  (
    "own.php",
    "<?php\nclass Base { function load() {} }\n\
     class Cart extends Base { function go() { $this->load(); } }\n\
     class Zoo { function load() {} }\n",
    "own.php::Base::load (Exact)",
  ),
];

#[test]
fn a_call_reaches_what_is_in_scope() {
  for (file, text, want) in SCOPES.iter().chain(BASES) {
    let r = Repo::new();
    r.write(file, text);
    let caller = if file.ends_with(".cs") { "Go" } else { "go" };
    assert_eq!(callees(&r, caller, false), [*want], "{file}");
  }
}

/// Two bases that share one: what one of them overrides comes before what both have, and in
/// Python also before what the other one has behind it.
#[test]
fn an_override_comes_before_what_it_overrides() {
  for (file, text, want) in [
    (
      "D.scala",
      "trait A { def load() = 1 }\ntrait B extends A { override def load() = 2 }\n\
       trait C extends A\nclass D extends B with C { def go() = load() }\n",
      "D.scala::B::load (Exact)",
    ),
    (
      "D.scala",
      "trait A { def load() = 1 }\nclass B extends A { override def load() = 2 }\n\
       sealed trait C extends A { override def load() = 3 }\n\
       class D extends B with C { def go() = load() }\n",
      "D.scala::C::load (Exact)",
    ),
    (
      "D.java",
      "interface A { default void load() {} }\ninterface B extends A {}\n\
       interface C extends A { default void load() {} }\n\
       class D implements B, C { void go() { load(); } }\n",
      "D.java::C::load (Exact)",
    ),
    (
      "d.py",
      "class X: pass\n\n\nclass Y:\n    def load(self): pass\n\n\nclass A(X, Y): pass\n\n\n\
       class B(X):\n    def load(self): pass\n\n\nclass D(A, B):\n    def go(self): self.load()\n",
      "d.py::B::load (Exact)",
    ),
    (
      "D.kt",
      "interface A { fun load() {} }\nopen class B { fun load() {} }\n\
       class D : A, B() { fun go() { load() } }\n",
      "D.kt::B::load (Exact)",
    ),
  ] {
    let r = Repo::new();
    r.write(file, text);
    assert_eq!(callees(&r, "go", false), [want], "{file}");
  }
}

/// A base in the file is the one, whatever base of its name another file has.
#[test]
fn a_base_in_the_file_is_no_other_file_s() {
  for (ext, text) in [
    (
      "py",
      "class Base:\n    def load(self): pass\n\n\nclass Cart(Base):\n    \
       def go(self): self.load()\n",
    ),
    (
      "ts",
      "class Base { load() {} }\nclass Cart extends Base { go() { this.load(); } }\n",
    ),
  ] {
    let r = Repo::new();
    r.write(&format!("cart.{ext}"), text);
    r.write(&format!("shop.{ext}"), text);
    let want = format!("cart.{ext}::Base::load (Exact)");
    let go = format!("cart.{ext}::Cart::go");
    assert_eq!(callees(&r, &go, false), [want], "{ext}");
  }
}

/// The method of an interface is no sure one where a class of another file can have it.
#[test]
fn a_class_in_another_file_comes_before_an_interface() {
  let r = Repo::new();
  let text = "interface Loads { default void load() {} }\n\
              class Cart extends Base implements Loads { void go() { load(); } }\n";
  r.write("Cart.java", text);
  r.write("Base.java", "class Base { void load() {} }\n");
  let found = callees(&r, "go", false);
  assert!(!found[0].ends_with("(Exact)"), "{found:?}");
  r.write("Cart.java", &text.replace("extends Base ", ""));
  assert_eq!(callees(&r, "go", false), ["Cart.java::Loads::load (Exact)"]);
}

/// A function that a class has, and whose code stands outside of it, sees the class first.
#[test]
fn a_function_sees_the_class_it_belongs_to() {
  for (file, text, go, want) in [
    (
      "cart_test.cc",
      "class CartTest : public Test { public: void Put(int k) {} };\n\
       class ShopTest : public Test { public: void Put(int k) {} };\n\
       TEST_F(CartTest, Adds) { Put(1); this->Put(2); }\nTEST_F(ShopTest, Adds) { Put(1); }\n",
      "TEST_F",
      &["CartTest::Put", "CartTest::Put", "ShopTest::Put"][..],
    ),
    (
      "title_test.cc",
      "void Count() {}\nclass CartTest : public Test {};\nclass Cart { void Count() {} };\n\
       TEST_F(CartTest, Cart) { Count(); }\n",
      "TEST_F",
      &["Count"],
    ),
    (
      "cord.cc",
      "namespace {\nstruct Cord {\n  int size() { return 1; }\n  int twice();\n  \
       struct Rep { int size() { return 2; } int both(); };\n};\n}\n\
       int Cord::twice() { return size() * 2; }\n",
      "twice",
      &["?::Cord::size"],
    ),
    (
      "rep.cc",
      "struct Cord {\n  int size() { return 1; }\n  \
       struct Rep { int size() { return 2; } template <class T> int* both(); };\n};\n\
       template <class T> int* Cord::Rep::both() { return size(); }\n",
      "both",
      &["Cord::Rep::size"],
    ),
    (
      "load.cc",
      "struct Cart { void load(); void go(); };\nvoid Cart::load() {}\n\
       void Cart::go() { this->load(); }\n",
      "go",
      &["load"],
    ),
    (
      "env.cc",
      "void deep() {}\nnamespace n {\nclass Box {\n public:\n  void Open();\n};\n\
       class Env {\n public:\n  void Open();\n  void Close() { deep(); }\n  void Out();\n\
         void Gone();\n};\nvoid Env::Open() { deep(); }\nvoid Box::Gone() {}\n\
       void Env::Out() { Open(); Close(); this->Open(); Gone(); }\n}\n",
      "n::Out",
      &["n::Env::Close", "n::Env::Gone", "n::Open", "n::Open"],
    ),
    (
      "Headers.kt",
      "class Headers { fun append(k: String) {} }\nclass Other { fun append(k: String) {} }\n\
       fun Headers.add() { append(\"a\"); this.append(\"b\"); twice(); this.twice() }\n\
       fun Headers.twice() {}\n",
      "add",
      &["Headers::append", "Headers::append", "twice", "twice"],
    ),
  ] {
    let r = Repo::new();
    r.write(file, text);
    let want: Vec<String> = want
      .iter()
      .map(|w| format!("{file}::{w} (Exact)"))
      .collect();
    assert_eq!(callees(&r, &format!("{file}::{go}"), false), want, "{file}");
  }
}

/// A class of the base's name in another scope is not the base.
#[test]
fn a_base_is_one_in_scope() {
  for (base, want) in [
    ("Base", "[unresolved] load (Ambiguous)"),
    ("Fixtures.Base", "Cart.java::Fixtures::Base::load (Exact)"),
    ("Other<String>.Base", "Cart.java::Other::Base::load (Exact)"),
  ] {
    let r = Repo::new();
    let text = format!(
      "class Cart extends {base} {{ void go() {{ load(); }} }}\n\
       class Fixtures {{ static class Base {{ void load() {{}} }} }}\n\
       class Other<T> {{ class Base {{ void load() {{}} }} }}\n"
    );
    r.write("Cart.java", &text);
    assert_eq!(callees(&r, "go", false), [want], "{base}");
  }
}

/// What stands in the type arguments of a base is no end of them.
#[test]
fn a_base_has_type_arguments() {
  let r = Repo::new();
  r.write(
    "shop.cpp",
    "struct Base { int load() { return 1; } };\n\
     template <bool B> struct Outer { struct Base { int load() { return 2; } }; };\n\
     struct Cart : Outer<(3 > 2)>::Base { int go() { return load(); } };\n",
  );
  let want = "shop.cpp::Outer::Base::load (Exact)";
  assert_eq!(callees(&r, "go", false), [want]);
}

/// A class below the caller's can have the method too, and then the call is no sure one.
#[test]
fn a_method_that_a_subclass_overrides_is_no_sure_one() {
  let (base, cart) = (
    "export class Base { load() {} }\n",
    "export class Cart extends Base { go() { this.load(); } }\n",
  );
  let script = (
    format!("{base}{cart}"),
    "export class Sub extends Cart { load() {} }\n",
    "import { Cart } from './cart';\n",
  );
  let python = (
    "class Base:\n    def load(self): pass\n\n\nclass Cart(Base):\n    \
     def go(self): self.load()\n\n\n"
      .to_string(),
    "class Sub(Cart):\n    def load(self): pass\n",
    "from cart import Cart\n\n\n",
  );
  for (ext, (cart, sub, import)) in [("ts", &script), ("js", &script), ("py", &python)] {
    let (file, other) = (format!("cart.{ext}"), format!("sub.{ext}"));
    let found = |confidence| [format!("{file}::Base::load ({confidence})")];
    let r = Repo::new();
    r.write(&file, cart);
    r.write(&other, "");
    assert_eq!(callees(&r, "go", false), found("Exact"), "{ext}");
    for (text, want) in [
      (format!("{import}{sub}"), "Inferred"),
      (String::new(), "Exact"),
      (format!("{import}{sub}"), "Inferred"),
      (format!("{import}{}", sub.replace("load", "open")), "Exact"),
    ] {
      r.write(&other, &text);
      assert_eq!(callees(&r, "go", false), found(want), "{ext}: {text}");
      assert_eq!(callees(&r, "go", true), found(want), "{ext}: {text}");
    }
    // A test's class changes nothing for other code, nor does one of another language.
    r.write(&other, &format!("{import}{}", sub.replace("load", "open")));
    r.write(&format!("shop.{ext}"), cart);
    r.write(&format!("tests/test_sub.{ext}"), &format!("{import}{sub}"));
    r.write("Sub.java", "class Sub { void load() {} }\n");
    for rebuild in [false, true] {
      let found = callees(&r, &format!("{file}::Cart::go"), rebuild);
      assert_eq!(found, [format!("{file}::Base::load (Exact)")], "{ext}");
    }
    for file in [&format!("shop.{ext}"), &format!("tests/test_sub.{ext}")] {
      r.write(file, "");
    }
    // In one file it can be either.
    r.write(&file, &format!("{cart}{sub}"));
    let open = "[unresolved] load (Ambiguous)";
    assert_eq!(callees(&r, "go", false), [open], "{ext}");
  }
}

/// The same for `cls`, where the class below has had its method before.
#[test]
fn a_class_method_that_a_subclass_overrides_is_no_sure_one() {
  let r = Repo::new();
  let cart = "class Base:\n    @classmethod\n    def load(cls): pass\n\n\n\
     class Cart(Base):\n    @classmethod\n    def go(cls): cls.load()\n";
  r.write("cart.py", cart);
  r.write("shop.py", &cart.replace("Cart", "Shop"));
  let sub = |base| {
    format!(
      "from cart import Cart\n\n\nclass Sub{base}:\n    @classmethod\n    def load(cls): pass\n"
    )
  };
  for (base, want) in [
    ("", "cart.py::Base::load (Exact)"),
    ("(Cart)", "cart.py::Base::load (Inferred)"),
    ("", "cart.py::Base::load (Exact)"),
  ] {
    r.write("sub.py", &sub(base));
    for rebuild in [false, true] {
      assert_eq!(callees(&r, "Cart.go", rebuild), [want], "{base} {rebuild}");
    }
  }
}

/// `new Item()` reaches the constructor of the `Item` in scope, whatever `Item` another file
/// or another class has.
#[test]
fn a_constructor_is_the_one_in_scope() {
  for (file, item, text, want) in [
    (
      "Cart.java",
      "class Item { Item() {} }",
      "class Cart { void go() { new Item(); } }\nclass Item { Item() {} }\n",
      "Item::Item",
    ),
    (
      "Cart.cs",
      "class Item { Item() {} }",
      "class Cart { void go() { new Item(); } class Item { Item() {} } }\n\
       class Zoo { class Item { Item() {} } }\n",
      "Cart::Item::Item",
    ),
    (
      "cart.cpp",
      "struct Item { Item(int n) {} };",
      "namespace a { struct Item { Item(int n) {} }; void go() { Item(1); } }\n\
       namespace b { struct Item { Item(int n) {} }; }\n",
      "a::Item::Item",
    ),
    // No constructor.
    (
      "start.cpp",
      "namespace hash { int hash() { return 0; } }",
      "namespace hash { int hash() { return 1; } }\nint hash() { return 2; }\n\
       int go() { return hash(); }\n",
      "hash",
    ),
  ] {
    let r = Repo::new();
    r.write(&format!("other/{}", file.replace("art", "ab")), item);
    r.write(file, text);
    let want = format!("{file}::{want} (Exact)");
    assert_eq!(callees(&r, "go", false), [want], "{file}");
  }
}

/// A base under the name that an import gives it.
#[test]
fn a_renamed_base_has_its_methods() {
  for (file, base, text) in [
    (
      "base.ts",
      "export class Base { load() {} }\n",
      "import { Base as Parent } from './base';\n\
       export class Cart extends Parent { go() { this.load(); } }\n",
    ),
    (
      "base.js",
      "export class Base { load() {} }\n",
      "import { Base as Parent } from './base';\n\
       export class Cart extends Parent { go() { this.load(); } }\n",
    ),
    (
      "base.py",
      "class Base:\n    def load(self): pass\n",
      "from base import Base as Parent\n\n\nclass Cart(Parent):\n    \
       def go(self): self.load()\n",
    ),
  ] {
    let r = Repo::new();
    r.write(file, base);
    r.write(&file.replace("base", "cart"), text);
    let want = format!("{file}::Base::load (Exact)");
    assert_eq!(callees(&r, "go", false), [want], "{file}");
  }
}

/// A plain function is none of an object's, and neither is an import or the one method of
/// the name that some other class has.
#[test]
fn a_call_on_self_reaches_what_the_object_has() {
  let open = "[unresolved] load (Ambiguous)";
  for (files, want) in [
    (
      &[(
        "app.ts",
        "class Cart { load() {} }\nfunction load() {}\nfunction go(this: Cart) { this.load(); }\n",
      )][..],
      "app.ts::Cart::load (Exact)",
    ),
    (
      &[(
        "app.py",
        "class Cart:\n    def go(self): self.load()\n\n\nclass Zoo:\n    def load(self): pass\n",
      )],
      open,
    ),
    (
      &[(
        "app.ts",
        "class Cart { go() { this.load(); } }\nclass Zoo { load() {} }\n",
      )],
      open,
    ),
    (
      &[
        ("src/util.rs", "pub fn load() {}\n"),
        (
          "src/lib.rs",
          "mod util;\nuse util::load;\npub struct Cart;\nimpl Cart { fn go() { Self::load(); } }\n",
        ),
      ],
      open,
    ),
  ] {
    let r = Repo::new();
    for (file, text) in files {
      r.write(file, text);
    }
    assert_eq!(callees(&r, "go", false), [want], "{files:?}");
  }
}

/// `::Base` is the one in no namespace.
#[test]
fn a_rooted_base_is_the_outermost() {
  for (base, want) in [("::Base", "Base"), ("Base", "a::Base")] {
    let r = Repo::new();
    let text = format!(
      "struct Base {{ void load() {{}} }};\nnamespace a {{\nstruct Base {{ void load() {{}} }};\n\
       struct Cart : public {base} {{ void go() {{ load(); }} }};\n}}\n"
    );
    r.write("cart.cpp", &text);
    let want = format!("cart.cpp::{want}::load (Exact)");
    assert_eq!(callees(&r, "go", false), [want], "{base}");
  }
}

/// A file with two functions of a name, and the call in no scope of either.
#[test]
fn a_call_in_no_scope_of_several_stays_open() {
  let r = Repo::new();
  let text = "<?php\nnamespace A { function load() {} load(); }\nnamespace B { function load() {} load(); }\n";
  r.write("shop.php", text);
  let found = callees(&r, "shop.php::<module>", false);
  assert_eq!(
    found,
    [
      "[unresolved] load (Ambiguous)",
      "[unresolved] load (Ambiguous)"
    ]
  );
  // The only one can come through a `use`.
  r.write("other.rs", "pub fn load() {}\n");
  r.write(
    "lib.rs",
    "mod a { pub fn load() {} }\nuse a::*;\nfn go() { load(); }\n",
  );
  assert_eq!(
    callees(&r, "lib.rs::go", false),
    ["lib.rs::a::load (Exact)"]
  );
}

/// `self.load()` is no function that the file imports (#167).
#[test]
fn a_call_on_self_is_no_import() {
  let r = Repo::new();
  r.write("helpers.py", "def load(x):\n    return x\n");
  let text = "from ext import Base\nfrom helpers import load\n\n\nclass Cart(Base):\n    def go(self):\n        return self.load(1)\n\n    def other(self):\n        return load(1)\n";
  r.write("cart.py", text);
  let found = callees(&r, "Cart.go", false);
  assert!(
    !found.iter().any(|row| row.ends_with("(Exact)")),
    "{found:?}"
  );
  assert_eq!(
    callees(&r, "Cart.other", false),
    ["helpers.py::load (Exact)"]
  );
}

/// A bare call in PHP is one of a function, whatever its class has (#167).
#[test]
fn a_bare_call_in_php_reaches_no_method() {
  let r = Repo::new();
  let classes = "<?php\nclass Base { function load() {} }\nclass Cart extends Base {\n  \
                 function go() { load(); }\n  function all() { self::load(); static::load(); }\n  \
                 function keep() { return keep(); }\n}\n";
  r.write("cart.php", &format!("{classes}function load() {{}}\n"));
  r.write("helpers.php", "<?php\nfunction keep() {}\n");
  for (caller, want) in [
    ("Cart.go", &["cart.php::load (Exact)"][..]),
    ("Cart.all", &["cart.php::Base::load (Exact)"; 2]),
    ("Cart.keep", &["helpers.php::keep (Exact)"]),
  ] {
    assert_eq!(callees(&r, caller, false), want, "{caller}");
  }
  r.write("cart.php", classes);
  assert_eq!(
    callees(&r, "Cart.go", false),
    ["[unresolved] load (Ambiguous)"]
  );
}

/// What a class has from a base in another file is found by its name, which other files can
/// take as well. The update sees that.
#[test]
fn an_update_finds_what_a_full_build_finds() {
  let other = |name: &str, language: &str| match language {
    "java" => format!("class {name} {{ void load() {{}} }}\n"),
    "py" => format!("class {name}:\n    def load(self): pass\n"),
    _ => format!("export class {name} {{ load() {{}} }}\n"),
  };
  for (file, text) in [
    (
      "Cart.java",
      "class Cart extends Base { void go() { load(); } }\nclass Zoo { void load() {} }\n",
    ),
    (
      "cart.py",
      "from base import Base\n\n\nclass Cart(Base):\n    def go(self): self.load()\n\n\n\
       class Zoo:\n    def load(self): pass\n",
    ),
    (
      "cart.ts",
      "import { Base } from './base';\nclass Cart extends Base { go() { this.load(); } }\n\
       class Zoo { load() {} }\n",
    ),
  ] {
    let language = file.rsplit('.').next().unwrap();
    let base = match language {
      "java" => "Base.java".to_string(),
      _ => format!("base.{language}"),
    };
    let bear = base.replace("ase", "ear");
    let r = Repo::new();
    r.write(file, text);
    callees(&r, "go", true);
    for (path, text) in [
      (base.as_str(), other("Base", language)),
      (bear.as_str(), other("Bear", language)),
      (base.as_str(), other("Basis", language)),
      (base.as_str(), other("Base", language)),
    ] {
      r.write(path, &text);
      let updated = callees(&r, "go", false);
      assert_eq!(updated, callees(&r, "go", true), "{file}, {path}: {text}");
    }
  }
}

/// The name that `self::alias()` has through a `use` is none of this file's `real`.
#[test]
fn an_update_reads_no_imported_name_in_the_file() {
  let r = Repo::new();
  for (file, text) in [
    ("real.rs", "pub fn real() {}\n"),
    ("other.rs", "pub use crate::real::real;\n"),
    (
      "lib.rs",
      "mod real;\nmod other;\nmod inner { pub fn real() {} }\nuse other::real as alias;\n\
       fn go() { self::alias(); }\n",
    ),
  ] {
    r.write(file, text);
  }
  let built = callees(&r, "go", true);
  for text in ["pub fn extra() {}\n", "pub fn more() {}\n"] {
    r.write("extra.rs", text);
    assert_eq!(callees(&r, "go", false), built, "{text}");
  }
}

/// A class calls a method that it leaves to the classes below it.
#[test]
fn a_method_on_self_can_be_one_of_a_subclass() {
  for (file, text) in [
    (
      "app.ts",
      "abstract class Base { abstract load(): void; go() { this.load(); } }\n\
       class Cart extends Base { load() {} }\nclass Zoo { load() {} }\n",
    ),
    (
      "app.py",
      "class Base:\n    def go(self): self.load()\n\n\nclass Cart(Base):\n    \
       def load(self): pass\n\n\nclass Zoo:\n    def load(self): pass\n",
    ),
  ] {
    let r = Repo::new();
    r.write(file, text);
    let want = format!("{file}::Cart::load (Exact)");
    assert_eq!(callees(&r, "go", false), [want], "{file}");
    // And `Zoo` becomes one of them.
    let text = text.replace("class Zoo {", "class Zoo extends Base {");
    r.write(file, &text.replace("class Zoo:", "class Zoo(Base):"));
    let want = "[unresolved] load (Ambiguous)";
    assert_eq!(callees(&r, "go", false), [want], "{file}");
  }
}

/// It can be one of a class that stands before it in the order of a class below both.
#[test]
fn a_method_on_self_can_be_one_of_a_mixin() {
  let r = Repo::new();
  r.write(
    "app.py",
    "class Base:\n    def go(self): self.load()\n\n\nclass Mixin:\n    \
     def load(self): pass\n\n\nclass Both(Mixin, Base): pass\n\n\nclass Cart(Base):\n    \
     def load(self): pass\n",
  );
  assert_eq!(callees(&r, "go", false), ["[unresolved] load (Ambiguous)"]);
  let callers = stdout(&r.run(&["callers", "Mixin.load", "."]));
  assert!(callers.contains("app.py::Base::go"), "{callers}");
}

/// `this` of an extension is the object of its class, also where another file has the class.
#[test]
fn a_call_on_this_in_an_extension_is_no_plain_function() {
  let r = Repo::new();
  r.write("Headers.kt", "class Headers { fun size() = 1 }\n");
  r.write(
    "Add.kt",
    "fun Headers.add() { this.load(); load() }\nfun load() {}\n",
  );
  let found = callees(&r, "add", false);
  let want = ["Add.kt::load (Exact)", "[unresolved] load (Ambiguous)"];
  assert_eq!(found.len(), 2, "{found:?}");
  assert!(
    want.iter().all(|w| found.contains(&w.to_string())),
    "{found:?}"
  );
}

/// Pass B's match by the name alone, in the caller's own file, is one that another file can
/// change without a function of the name.
#[test]
fn an_update_looks_again_at_a_match_by_name() {
  for (own, other, text) in [
    (
      (
        "Cart.kt",
        "package p\nclass Cart { fun go() = Tax() }\nclass Zoo { fun Tax() = 1 }\n",
      ),
      "Tax.kt",
      ["package q\n", "package p\nclass Tax\n"],
    ),
    (
      (
        "cart.php",
        "<?php\nclass Cart { function go() { $this->load(); } }\n",
      ),
      "other.php",
      [
        "<?php\nclass A { function load() {} }\n",
        "<?php\nnamespace A { function load() {} }\n",
      ],
    ),
  ] {
    let r = Repo::new();
    r.write(own.0, own.1);
    for text in text {
      r.write(other, text);
      let updated = callees(&r, "go", false);
      assert_eq!(updated, callees(&r, "go", true), "{other}: {text}");
    }
  }
}
