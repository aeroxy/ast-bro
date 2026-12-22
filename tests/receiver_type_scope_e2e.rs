//! A receiver has a type only where the syntax states it, in the scope
//! where the code runs (#277, "The rule: declared types only"). A name
//! bound again in an inner scope, a field written again under another
//! spelling, and `self`/`this` where they are not the instance give no
//! type, so the call keeps its candidates instead of an `Exact` to the
//! wrong method.

mod common;

use common::{stderr, stdout, Repo};

/// The callee row of `out` at `site` that names `name`.
fn row_with<'a>(out: &'a str, site: &str, name: &str) -> &'a str {
  let prefix = format!("{site} ");
  out
    .lines()
    .find(|l| l.starts_with(&prefix) && l.contains(name))
    .unwrap_or_else(|| panic!("no row naming {name} at {site}:\n{out}"))
}

const CARGO: &str = "[package]\nname = \"x\"\nversion = \"0.1.0\"\n";

fn callees(r: &Repo, symbol: &str) -> String {
  let out = r.run(&["callees", symbol, "."]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  // Windows prints `src\lib.rs:5`; the rows are looked up as `src/lib.rs:5`.
  stdout(&out).replace('\\', "/")
}

/// The callee row of `out` at `site` (`a.ts:9`).
fn row<'a>(out: &'a str, site: &str) -> &'a str {
  let prefix = format!("{site} ");
  out
    .lines()
    .find(|l| l.starts_with(&prefix))
    .unwrap_or_else(|| panic!("no row at {site}:\n{out}"))
}

// ---------- A name bound twice in one scope has no type ----------

#[test]
fn a_var_in_a_callback_does_not_leak_past_the_callback() {
  // `var x` in a callback binds `x` in that callback: after it, `x` is
  // the module's, in an arrow, a function expression and in TypeScript.
  let r = Repo::new();
  r.write(
    "a.js",
    "class A { work() {} }\n\
     class B { work() {} }\n\
     const x = new B();\n\
     const items = [1];\n\
     function go() {\n\
     \x20 items.forEach(() => { var x = new A(); });\n\
     \x20 x.work();\n\
     }\n\
     function go2() {\n\
     \x20 items.forEach(function () { var x = new A(); });\n\
     \x20 x.work();\n\
     }\n",
  );
  for (f, site) in [("go", "a.js:7"), ("go2", "a.js:11")] {
    let out = callees(&r, f);
    assert!(!row(&out, site).contains("A::work"), "{f}: {out}");
  }
  let r = Repo::new();
  r.write(
    "b.ts",
    "class A { work(): void {} }\n\
     class B { work(): void {} }\n\
     const x: B = new B();\n\
     const items: number[] = [1];\n\
     function go3(): void {\n\
     \x20 items.forEach(() => { var x: A = new A(); });\n\
     \x20 x.work();\n\
     }\n",
  );
  let out = callees(&r, "go3");
  assert!(!row(&out, "b.ts:7").contains("A::work"), "{out}");
}

#[test]
fn a_typescript_block_local_binding_does_not_leak_past_its_block() {
  let r = Repo::new();
  r.write(
    "a.ts",
    "export class A { work(): void {} }\n\
     export class B { work(): void {} }\n\
     const x = new B();\n\
     export function go(flag: boolean) {\n\
     \x20 if (flag) {\n\
     \x20   const x = new A();\n\
     \x20   x.work();\n\
     \x20 }\n\
     \x20 x.work();\n\
     }\n",
  );
  r.write(
    "b.ts",
    "import { A, B } from \"./a\";\n\
     export function go2(x: B, flag: boolean) {\n\
     \x20 if (flag) {\n\
     \x20   const x = new A();\n\
     \x20   x.work();\n\
     \x20 }\n\
     \x20 x.work();\n\
     }\n\
     export function go3(flag: boolean) {\n\
     \x20 if (flag) {\n\
     \x20   const y = new A();\n\
     \x20   y.work();\n\
     \x20 }\n\
     }\n",
  );
  let out = callees(&r, "go");
  assert!(!row(&out, "a.ts:9").contains("A::work"), "{out}");
  assert!(!row(&out, "a.ts:9").contains("(Exact)"), "{out}");
  let out = callees(&r, "go2");
  assert!(!row(&out, "b.ts:7").contains("A::work"), "{out}");
  // A block-local binding no outer scope has keeps its type.
  let out = callees(&r, "go3");
  assert!(
    row(&out, "b.ts:12").contains("a.ts::A::work  (Exact)"),
    "{out}"
  );
}

#[test]
fn a_field_written_by_a_logical_assignment_or_a_destructuring_has_no_type() {
  // `this.f &&= new B()` may leave a `B` in `f`, and `[this.f] = …` any
  // value: `this.f.work()` then is no call to `A.work` alone.
  let r = Repo::new();
  r.write(
    "a.ts",
    "class A {\n  work() {}\n}\nclass B {\n  work() {}\n}\n\
     export class Holder {\n  f: A = new A();\n\
     \x20 m1() {\n    this.f &&= new B();\n    this.f.work();\n  }\n\
     \x20 go() {\n    this.f.work();\n  }\n}\n\
     export class Holder2 {\n  f: A = new A();\n\
     \x20 m2() {\n    [this.f] = [new B()];\n  }\n\
     \x20 go() {\n    this.f.work();\n  }\n}\n\
     export class Holder3 {\n  f: A = new A();\n\
     \x20 m3(o: { f: B }) {\n    ({ f: this.f } = o);\n  }\n\
     \x20 go() {\n    this.f.work();\n  }\n}\n",
  );
  for (class, site) in [
    ("Holder.m1", "a.ts:11"),
    ("Holder.go", "a.ts:14"),
    ("Holder2.go", "a.ts:23"),
    ("Holder3.go", "a.ts:32"),
  ] {
    let out = callees(&r, class);
    assert!(!row(&out, site).contains("(Exact)"), "{class}: {out}");
  }
}

#[test]
fn a_field_written_through_a_subscript_on_this_has_no_type() {
  let r = Repo::new();
  r.write(
    "a.js",
    "export class B { work() {} }\n\
     export class C { work() {} }\n\
     export class Host {\n\
     \x20 f = new B();\n\
     \x20 reset() { this['f'] = new C(); }\n\
     \x20 go() { this.f.work(); }\n\
     }\n",
  );
  r.write(
    "b.ts",
    "export class B2 { work(): void {} }\n\
     export class C2 { work(): void {} }\n\
     export class Host2 {\n\
     \x20 f = new B2();\n\
     \x20 reset(): void { (this as any)[\"f\"] = new C2(); }\n\
     \x20 go(): void { this.f.work(); }\n\
     }\n",
  );
  r.write(
    "c.ts",
    "export class B3 { work(): void {} }\n\
     export class Host3 {\n\
     \x20 f = new B3();\n\
     \x20 g = new B3();\n\
     \x20 reset(k: string): void { this[k] = null; }\n\
     \x20 go(): void { this.g.work(); }\n\
     }\n",
  );
  let out = callees(&r, "Host.go");
  assert!(!row(&out, "a.js:6").contains("(Exact)"), "{out}");
  let out = callees(&r, "Host2.go");
  assert!(!row(&out, "b.ts:6").contains("(Exact)"), "{out}");
  // A key the syntax does not name may be any field.
  let out = callees(&r, "Host3.go");
  assert!(!row(&out, "c.ts:6").contains("(Exact)"), "{out}");
}

#[test]
fn a_field_written_through_an_escaped_string_key_has_no_type() {
  // `'\x66'` is the key `f`: a string key with an escape is one the
  // syntax does not name, so it may write any field.
  let r = Repo::new();
  r.write(
    "a.ts",
    "export class Wrong { work(): void {} }\n\
     export class Right { work(): void {} }\n\
     export class Host {\n\
     \x20 f = new Wrong();\n\
     \x20 reset(): void { this['\\x66'] = new Right(); }\n\
     \x20 go(): void { this.f.work(); }\n\
     }\n",
  );
  let out = callees(&r, "Host.go");
  assert!(!row(&out, "a.ts:6").contains("(Exact)"), "{out}");
}

#[test]
fn a_field_write_where_the_method_binds_the_class_name_has_no_type() {
  // `reset(Client)` binds `Client` again: `new Client()` there constructs
  // whatever the argument holds, so the write gives the field no type,
  // in TypeScript and in JavaScript, also through a local of the name.
  let r = Repo::new();
  r.write(
    "a.ts",
    "export class Client { work(): void {} }\n\
     export class Other { work(): void {} }\n\
     export class Holder {\n\
     \x20 field = new Client();\n\
     \x20 reset(Client: new () => Client | Other): void { this.field = new Client(); }\n\
     \x20 go(): void { this.field.work(); }\n\
     }\n",
  );
  r.write(
    "b.js",
    "class A { work() {} }\n\
     class B { work() {} }\n\
     class Holder {\n\
     \x20 f = new A();\n\
     \x20 reset(A) { this.f = new A(); }\n\
     \x20 go() { this.f.work(); }\n\
     }\n\
     class Local {\n\
     \x20 g = new A();\n\
     \x20 reset() { const A = pick(); this.g = new A(); }\n\
     \x20 go() { this.g.work(); }\n\
     }\n\
     function pick() { return B; }\n",
  );
  let out = callees(&r, "a.ts:Holder.go");
  assert!(!row(&out, "a.ts:6").contains("(Exact)"), "{out}");
  let out = callees(&r, "b.js:Holder.go");
  assert!(!row(&out, "b.js:6").contains("(Exact)"), "{out}");
  let out = callees(&r, "b.js:Local.go");
  assert!(!row(&out, "b.js:11").contains("(Exact)"), "{out}");
}

#[test]
fn a_field_a_for_of_or_for_in_head_writes_has_no_type() {
  // `for (this.f of xs)` writes each element to the field, also through a
  // destructuring (`for ([this.f] of xs)`) and from another method.
  let r = Repo::new();
  r.write(
    "a.js",
    "class A { work() {} }\n\
     class B { work() {} }\n\
     class Of {\n\
     \x20 f = new A();\n\
     \x20 go() {\n\
     \x20   for (this.f of [new B()]) {}\n\
     \x20   this.f.work();\n\
     \x20 }\n\
     }\n\
     class Destr {\n\
     \x20 f = new A();\n\
     \x20 go() {\n\
     \x20   for ([this.f] of [[new B()]]) {}\n\
     \x20   this.f.work();\n\
     \x20 }\n\
     }\n\
     class In {\n\
     \x20 f = new A();\n\
     \x20 set() {\n\
     \x20   for (this.f in { k: 1 }) {}\n\
     \x20 }\n\
     \x20 go() { this.f.work(); }\n\
     }\n",
  );
  for (f, site) in [
    ("Of.go", "a.js:7"),
    ("Destr.go", "a.js:14"),
    ("In.go", "a.js:22"),
  ] {
    let out = callees(&r, f);
    assert!(!row(&out, site).contains("(Exact)"), "{f}: {out}");
  }
}

#[test]
fn a_rust_name_bound_inside_a_macro_argument_has_no_outer_type() {
  // `{ let x = Bar {}; x.run() }` inside `println!` binds `x` again:
  // the parameter `x: Foo` gives that call no type.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub struct Foo;\npub struct Bar;\n\
     impl Foo {\n    pub fn run(&self) -> u8 {\n        1\n    }\n}\n\
     impl Bar {\n    pub fn run(&self) -> u8 {\n        2\n    }\n}\n\
     pub fn go(x: Foo) {\n    println!(\"{}\", {\n        let x = Bar {};\n        x.run()\n    });\n}\n\
     pub fn kept(x: Foo) {\n    println!(\"{}\", x.run());\n}\n",
  );
  let out = callees(&r, "go");
  assert!(!row(&out, "src/lib.rs:16").contains("(Exact)"), "{out}");
  let out = callees(&r, "kept");
  assert!(
    row_with(&out, "src/lib.rs:20", "run").contains("src/lib.rs::Foo::run  (Exact)"),
    "{out}"
  );
}

#[test]
fn a_python_class_attribute_assigned_without_its_annotation_has_no_type() {
  let r = Repo::new();
  r.write(
    "m.py",
    "class Wrong:\n    def work(self): pass\n\
     class Right:\n    def work(self): pass\n\
     class Holder:\n    field: Right\n    field = Wrong()\n    def go(self):\n        self.field.work()\n\
     class Kept:\n    field: Right\n    def go(self):\n        self.field.work()\n",
  );
  let out = callees(&r, "Holder.go");
  assert!(!row(&out, "m.py:9").contains("(Exact)"), "{out}");
  let out = callees(&r, "Kept.go");
  assert!(
    row(&out, "m.py:13").contains("m.py::Right::work  (Exact)"),
    "{out}"
  );
}

#[test]
fn a_python_field_written_through_a_destructuring_has_no_type() {
  // `self.field, unused = (Right(), None)` writes the annotated field with
  // a value of no known type.
  let r = Repo::new();
  r.write(
    "m.py",
    "class Wrong:\n    def work(self): pass\n\
     class Right:\n    def work(self): pass\n\
     class Holder:\n    field: Wrong\n\
     \x20   def __init__(self):\n        self.field, unused = (Right(), None)\n\
     \x20   def go(self):\n        self.field.work()\n\
     class Listed:\n    field: Wrong\n\
     \x20   def __init__(self):\n        [self.field] = [Right()]\n\
     \x20   def go(self):\n        self.field.work()\n",
  );
  let out = callees(&r, "Holder.go");
  assert!(!row(&out, "m.py:10").contains("(Exact)"), "{out}");
  let out = callees(&r, "Listed.go");
  assert!(!row(&out, "m.py:16").contains("(Exact)"), "{out}");
}

#[test]
fn a_python_field_written_by_a_loop_a_with_or_an_augmented_assignment_has_no_type() {
  let r = Repo::new();
  r.write(
    "m.py",
    "class Wrong:\n    def work(self): pass\n\
     class Looped:\n    field: Wrong\n\
     \x20   def __init__(self, xs):\n        for self.field, y in xs:\n            pass\n\
     \x20   def go(self):\n        self.field.work()\n\
     class Opened:\n    field: Wrong\n\
     \x20   def __init__(self, f):\n        with f() as self.field:\n            pass\n\
     \x20   def go(self):\n        self.field.work()\n\
     class Added:\n    field: Wrong\n\
     \x20   def __init__(self):\n        self.field += 1\n\
     \x20   def go(self):\n        self.field.work()\n",
  );
  let out = callees(&r, "Looped.go");
  assert!(!row(&out, "m.py:9").contains("(Exact)"), "{out}");
  let out = callees(&r, "Opened.go");
  assert!(!row(&out, "m.py:16").contains("(Exact)"), "{out}");
  let out = callees(&r, "Added.go");
  assert!(!row(&out, "m.py:22").contains("(Exact)"), "{out}");
}

#[test]
fn a_python_class_name_bound_again_in_the_function_gives_no_type() {
  let r = Repo::new();
  r.write(
    "m.py",
    "class Make:\n    def work(self): pass\n\
     class Real:\n    def work(self): pass\n\
     def factory() -> Real:\n    return Real()\n\
     def go():\n    Make = factory\n    x = Make()\n    x.work()\n\
     def go2(Make):\n    x = Make()\n    x.work()\n\
     def go3():\n    def Make():\n        return Real()\n    x = Make()\n    x.work()\n\
     def kept():\n    x = Make()\n    x.work()\n",
  );
  let out = callees(&r, "go");
  assert!(!row(&out, "m.py:10").contains("(Exact)"), "{out}");
  let out = callees(&r, "go2");
  assert!(!row(&out, "m.py:13").contains("(Exact)"), "{out}");
  let out = callees(&r, "go3");
  assert!(!row(&out, "m.py:18").contains("(Exact)"), "{out}");
  let out = callees(&r, "kept");
  assert!(
    row(&out, "m.py:21").contains("m.py::Make::work  (Exact)"),
    "{out}"
  );
}

#[test]
fn a_python_class_name_the_assigning_method_binds_again_types_no_field() {
  // `self.field = Client()` in a method with a parameter `Client`: the
  // call may construct anything, so the field has no type there.
  let r = Repo::new();
  r.write(
    "m.py",
    "class Client:\n    def work(self): pass\n\
     class Other:\n    def work(self): pass\n\
     class Holder:\n    def __init__(self, Client):\n        self.field = Client()\n\
     \x20   def go(self):\n        self.field.work()\n\
     class Local:\n    def __init__(self):\n        Client = Other\n        self.field = Client()\n\
     \x20   def go(self):\n        self.field.work()\n\
     class Kept:\n    def __init__(self):\n        self.field = Client()\n\
     \x20   def go(self):\n        self.field.work()\n\
     class Inner:\n    def __init__(self, Client):\n        def setup():\n            self.field = Client()\n\
     \x20       setup()\n\
     \x20   def go(self):\n        self.field.work()\n",
  );
  let out = callees(&r, "Holder.go");
  assert!(!row(&out, "m.py:9").contains("(Exact)"), "{out}");
  let out = callees(&r, "Local.go");
  assert!(!row(&out, "m.py:15").contains("(Exact)"), "{out}");
  let out = callees(&r, "Kept.go");
  assert!(
    row(&out, "m.py:20").contains("m.py::Client::work  (Exact)"),
    "{out}"
  );
  // A function inside the method: the method's parameter is still bound.
  let out = callees(&r, "Inner.go");
  assert!(!row(&out, "m.py:27").contains("(Exact)"), "{out}");
}

#[test]
fn a_python_local_class_or_function_binds_its_name_again() {
  // A parameter `x: A` and a local `class x(B)`, `def x()` or decorated
  // definition of that name: `x` may be either, so it has no type.
  let r = Repo::new();
  r.write(
    "m.py",
    "class A:\n    @staticmethod\n    def work(): pass\n\
     class B:\n    @staticmethod\n    def work(): pass\n\
     def d(f): return f\n\
     def cls(x: A):\n    class x(B):\n        pass\n    x.work()\n\
     def fn(x: A):\n    def x():\n        pass\n    x.work()\n\
     def deco(x: A):\n    @d\n    class x(B):\n        pass\n    x.work()\n\
     def decofn(x: A):\n    @d\n    def x():\n        pass\n    x.work()\n\
     def kept(x: A):\n    x.work()\n",
  );
  for (f, site) in [
    ("cls", "m.py:11"),
    ("fn", "m.py:15"),
    ("deco", "m.py:20"),
    ("decofn", "m.py:25"),
  ] {
    let out = callees(&r, f);
    assert!(!row(&out, site).contains("(Exact)"), "{f}: {out}");
  }
  let out = callees(&r, "kept");
  assert!(
    row(&out, "m.py:27").contains("m.py::A::work  (Exact)"),
    "{out}"
  );
  // TypeScript: a local `class x` or `function x`.
  r.write(
    "a.ts",
    "export class A { work(): void {} }\nexport class B { work(): void {} }\n\
     export function tcls(x: A) {\n  class x extends B {}\n  x.work();\n}\n\
     export function tfn(x: A) {\n  function x() {}\n  x.work();\n}\n",
  );
  for (f, site) in [("tcls", "a.ts:5"), ("tfn", "a.ts:9")] {
    let out = callees(&r, f);
    assert!(!row(&out, site).contains("(Exact)"), "{f}: {out}");
  }
}

#[test]
fn a_python_local_import_binds_its_name_again() {
  // A parameter `x: Foo` and an import in the body that binds `x`: `x`
  // may be the module or the imported name, so it has no type.
  let r = Repo::new();
  r.write(
    "m.py",
    "class Foo:\n    def work(self): pass\n\
     class Bar:\n    def work(self): pass\n\
     def alias(x: Foo):\n    from other import thing as x\n    x.work()\n\
     def named(x: Foo):\n    from other import x\n    x.work()\n\
     def module(x: Foo):\n    import x\n    x.work()\n\
     def dotted(x: Foo):\n    import x.y\n    x.work()\n\
     def renamed(x: Foo):\n    import a.b as x\n    x.work()\n\
     def kept(x: Foo):\n    import other\n    x.work()\n",
  );
  for (f, site) in [
    ("alias", "m.py:7"),
    ("named", "m.py:10"),
    ("module", "m.py:13"),
    ("dotted", "m.py:16"),
    ("renamed", "m.py:19"),
  ] {
    let out = callees(&r, f);
    assert!(!row(&out, site).contains("(Exact)"), "{f}: {out}");
  }
  let out = callees(&r, "kept");
  assert!(
    row(&out, "m.py:22").contains("m.py::Foo::work  (Exact)"),
    "{out}"
  );
}

#[test]
fn a_python_self_bound_again_gives_its_fields_no_type() {
  // After `self = …`, of any value, `self` may be another object, and
  // `self.field` has no type.
  let r = Repo::new();
  r.write(
    "m.py",
    "class A:\n    def work(self): pass\n\
     class B:\n    def work(self): pass\n\
     class Holder:\n    field: A\n\
     \x20   def other(self, o):\n        self = o\n        self.field.work()\n\
     \x20   def same(self):\n        self = Holder()\n        self.field.work()\n\
     \x20   def loop(self, xs):\n        for self in xs:\n            self.field.work()\n\
     \x20   def kept(self):\n        self.field.work()\n",
  );
  for (f, site) in [
    ("Holder.other", "m.py:9"),
    ("Holder.same", "m.py:12"),
    ("Holder.loop", "m.py:15"),
  ] {
    let out = callees(&r, f);
    assert!(!row(&out, site).contains("(Exact)"), "{f}: {out}");
  }
  let out = callees(&r, "Holder.kept");
  assert!(
    row(&out, "m.py:17").contains("m.py::A::work  (Exact)"),
    "{out}"
  );
}

#[test]
fn a_python_name_bound_again_by_a_starred_or_nested_target_has_no_type() {
  // Each name of a target binds again, also behind a `*` or inside
  // parentheses or nested brackets.
  let r = Repo::new();
  r.write(
    "m.py",
    "class Foo:\n    def run(self): pass\nclass Bar:\n    def run(self): pass\n\
     def splat(items):\n    x = Foo()\n    first, *x = items\n    x.run()\n\
     def paren(items):\n    y = Foo()\n    (y) = items\n    y.run()\n\
     def withtuple(f):\n    b = Foo()\n    c = Foo()\n    with f() as (a, [b, *c]):\n        b.run()\n        c.run()\n\
     def nested(items):\n    z = Foo()\n    a, (q, [z, w]) = items\n    z.run()\n\
     def kept():\n    k = Foo()\n    k.run()\n",
  );
  for (f, sites) in [
    ("splat", &["m.py:8"][..]),
    ("paren", &["m.py:12"]),
    ("withtuple", &["m.py:17", "m.py:18"]),
    ("nested", &["m.py:22"]),
  ] {
    let out = callees(&r, f);
    for site in sites {
      assert!(!row_with(&out, site, "run").contains("(Exact)"), "{out}");
    }
  }
  let out = callees(&r, "kept");
  assert!(
    row_with(&out, "m.py:25", "run").contains("m.py::Foo::run  (Exact)"),
    "{out}"
  );
}

#[test]
fn a_python_case_capture_binds_the_name_again() {
  // A `case` pattern binds each capture: a plain name, a starred name in
  // a sequence, a `**` name in a mapping, a keyword's value and an `as`
  // name. A class's name and a dotted value (`Color.RED`) bind none.
  let r = Repo::new();
  r.write(
    "m.py",
    "class Foo:\n    def run(self): pass\nclass Bar:\n    def run(self): pass\n\
     def seq(items):\n    rest = Foo()\n    match items:\n        case [first, *rest]:\n            rest.run()\n\
     def mapping(items):\n    extra = Foo()\n    match items:\n        case {\"k\": v, **extra}:\n            extra.run()\n\
     def plain(items):\n    p = Foo()\n    match items:\n        case [p, q]:\n            p.run()\n\
     def keyword(items):\n    a = Foo()\n    match items:\n        case Bar(y=a):\n            a.run()\n\
     def alias(items):\n    w = Foo()\n    match items:\n        case Bar() as w:\n            w.run()\n\
     def value(items):\n    k = Foo()\n    match items:\n        case Bar(y=Foo.X):\n            k.run()\n",
  );
  for (f, site) in [
    ("seq", "m.py:9"),
    ("mapping", "m.py:14"),
    ("plain", "m.py:19"),
    ("keyword", "m.py:24"),
    ("alias", "m.py:29"),
  ] {
    let out = callees(&r, f);
    assert!(!row_with(&out, site, "run").contains("(Exact)"), "{out}");
  }
  let out = callees(&r, "value");
  assert!(
    row_with(&out, "m.py:34", "run").contains("m.py::Foo::run  (Exact)"),
    "{out}"
  );
}

#[test]
fn a_typescript_class_name_bound_again_in_the_function_gives_no_type() {
  let r = Repo::new();
  r.write(
    "b.ts",
    "export class Make { work(): void {} }\n\
     export function go(factory: any) {\n\
     \x20 const Make = factory;\n\
     \x20 const x = new Make();\n\
     \x20 x.work();\n\
     }\n\
     export function go2(Make: any) {\n\
     \x20 const x = new Make();\n\
     \x20 x.work();\n\
     }\n\
     export function go3() {\n\
     \x20 function Make() {}\n\
     \x20 const x = new Make();\n\
     \x20 x.work();\n\
     }\n\
     export function kept() {\n\
     \x20 const x = new Make();\n\
     \x20 x.work();\n\
     }\n",
  );
  let out = callees(&r, "go");
  assert!(!row(&out, "b.ts:5").contains("(Exact)"), "{out}");
  let out = callees(&r, "go2");
  assert!(!row(&out, "b.ts:9").contains("(Exact)"), "{out}");
  let out = callees(&r, "go3");
  assert!(!row(&out, "b.ts:14").contains("(Exact)"), "{out}");
  let out = callees(&r, "kept");
  assert!(
    row(&out, "b.ts:18").contains("b.ts::Make::work  (Exact)"),
    "{out}"
  );
}

#[test]
fn a_callback_parameter_named_like_a_class_constructs_no_known_type() {
  // A callback's parameter `Make` binds the name again in the callback:
  // `new Make()` there constructs whatever the array holds.
  let src = "export class Make { info() {} }\n\
     export class Real { info() {} }\n\
     export function cbParam(classes) {\n\
     \x20 classes.forEach(Make => {\n\
     \x20   const x = new Make();\n\
     \x20   x.info();\n\
     \x20 });\n\
     }\n\
     export function cbParamParen(classes) {\n\
     \x20 classes.forEach((Make) => {\n\
     \x20   const x = new Make();\n\
     \x20   x.info();\n\
     \x20 });\n\
     }\n\
     export function cbFn(classes) {\n\
     \x20 classes.forEach(function (Make) {\n\
     \x20   const x = new Make();\n\
     \x20   x.info();\n\
     \x20 });\n\
     }\n\
     export function kept() {\n\
     \x20 const x = new Make();\n\
     \x20 x.info();\n\
     }\n";
  for file in ["a.ts", "a.js"] {
    let r = Repo::new();
    r.write(file, src);
    for (f, line) in [("cbParam", 6), ("cbParamParen", 12), ("cbFn", 18)] {
      let out = callees(&r, f);
      assert!(
        !row(&out, &format!("{file}:{line}")).contains("(Exact)"),
        "{out}"
      );
    }
    let out = callees(&r, "kept");
    assert!(
      row(&out, &format!("{file}:23")).contains(&format!("{file}::Make::info  (Exact)")),
      "{out}"
    );
  }
}

// ---------- `self`, `this` and generics where they are not the type ----------

#[test]
fn a_python_static_method_has_no_implicit_self() {
  let r = Repo::new();
  r.write(
    "m.py",
    "class Wrong:\n    def work(self): pass\n\
     class Right:\n    def work(self): pass\n\
     class Other:\n    field: Right\n\
     class Holder:\n    field: Wrong\n\
     \x20   @staticmethod\n    def go(self: Other):\n        self.field.work()\n\
     \x20   @staticmethod\n    def go2(self):\n        self.field.work()\n\
     \x20   def kept(self):\n        self.field.work()\n",
  );
  let out = callees(&r, "Holder.go");
  assert!(!row(&out, "m.py:11").contains("Wrong::work"), "{out}");
  let out = callees(&r, "Holder.go2");
  assert!(!row(&out, "m.py:14").contains("(Exact)"), "{out}");
  let out = callees(&r, "Holder.kept");
  assert!(
    row(&out, "m.py:16").contains("m.py::Wrong::work  (Exact)"),
    "{out}"
  );
}

#[test]
fn a_typescript_plain_function_in_a_method_has_no_this_of_the_class() {
  let r = Repo::new();
  r.write(
    "a.ts",
    "export class Foo { run(): void {} }\n\
     export class Bar { run(): void {} }\n\
     export class Host {\n\
     \x20 field = new Foo();\n\
     \x20 go(): void {\n\
     \x20   (function () { this.field.run(); }).call({ field: new Bar() });\n\
     \x20   [1].forEach(function () { this.field.run(); }, { field: new Bar() });\n\
     \x20   [1].forEach(() => { this.field.run(); });\n\
     \x20 }\n\
     }\n",
  );
  let out = callees(&r, "Host.go");
  assert!(
    !row_with(&out, "a.ts:6", "run").contains("(Exact)"),
    "{out}"
  );
  assert!(
    !row_with(&out, "a.ts:7", "run").contains("(Exact)"),
    "{out}"
  );
  // An arrow keeps the method's `this`.
  assert!(
    row_with(&out, "a.ts:8", "run").contains("a.ts::Foo::run  (Exact)"),
    "{out}"
  );
}

#[test]
fn a_python_parameter_of_a_type_parameter_has_no_type() {
  let r = Repo::new();
  r.write(
    "m.py",
    "class T:\n    def run(self): pass\n\
     class U:\n    def run(self): pass\n\
     def f[T](x: T):\n    x.run()\n\
     class Box[T]:\n    item: T\n    def go(self, y: T):\n        y.run()\n        self.item.run()\n\
     def kept(x: T):\n    x.run()\n",
  );
  let out = callees(&r, "f");
  assert!(!row(&out, "m.py:6").contains("(Exact)"), "{out}");
  let out = callees(&r, "Box.go");
  assert!(!row(&out, "m.py:10").contains("(Exact)"), "{out}");
  assert!(!row(&out, "m.py:11").contains("(Exact)"), "{out}");
  let out = callees(&r, "kept");
  assert!(
    row(&out, "m.py:13").contains("m.py::T::run  (Exact)"),
    "{out}"
  );
}

#[test]
fn a_rust_use_in_an_inline_module_gives_its_names_no_type() {
  // A `use` binds a name in its own module: `Alias` in `mod inner` is the
  // `Right` its own `use` names, not the `Wrong` of the file's `use`,
  // also in a module inside it. The type is not followed: it has none.
  // With no `use` of an inline module binding the name, the file's
  // `use` gives the type, as before.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write("src/lib.rs", "pub mod types;\npub mod user;\n");
  r.write(
    "src/types.rs",
    "pub struct Wrong;\nimpl Wrong {\n    pub fn work(&self) {}\n}\n\
     pub struct Right;\nimpl Right {\n    pub fn work(&self) {}\n}\n",
  );
  r.write(
    "src/user.rs",
    "#[allow(unused_imports)]\nuse crate::types::Wrong as Alias;\n\
     pub mod inner {\n    use crate::types::Right as Alias;\n\
     \x20   pub fn go(x: Alias) {\n        x.work();\n    }\n\
     \x20   pub mod deeper {\n        use super::*;\n\
     \x20       pub fn far(x: Alias) {\n            x.work();\n        }\n    }\n}\n\
     pub fn kept(x: Alias) {\n    x.work();\n}\n",
  );
  for (f, site) in [("go", "src/user.rs:6"), ("far", "src/user.rs:11")] {
    let out = callees(&r, f);
    assert!(!row(&out, site).contains("(Exact)"), "{f}: {out}");
  }
  let out = callees(&r, "kept");
  assert!(
    row(&out, "src/user.rs:16").contains("src/types.rs::Wrong::work  (Exact)"),
    "{out}"
  );
}

#[test]
fn a_rust_use_in_a_function_body_gives_its_names_no_type() {
  // A `use` in the body or a block of it binds a name the type of a `let`
  // may mean: `Path` there is `std::path::Path`, not the project's. So may
  // a glob `use`, for any name.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write("src/lib.rs", "pub mod mine;\npub mod go;\n");
  r.write(
    "src/mine.rs",
    "pub struct Path;\nimpl Path {\n    pub fn is_file(&self) -> bool {\n        true\n    }\n}\n",
  );
  r.write(
    "src/go.rs",
    "use crate::mine::Path;\n\
     pub fn body(p: &std::path::Path) {\n    use std::path::Path;\n    let q: &Path = p;\n    q.is_file();\n}\n\
     pub fn block(p: &std::path::Path) {\n    {\n        use std::path::Path;\n        let q: &Path = p;\n        q.is_file();\n    }\n}\n\
     pub fn group(p: &std::path::Path) {\n    use std::path::{Path as P, PathBuf};\n    let q: &P = p;\n    q.is_file();\n}\n\
     pub fn module(p: &std::path::Path) {\n    use std::path as mine;\n    let q: &mine::Path = p;\n    q.is_file();\n}\n\
     pub fn kept(q: &Path) {\n    q.is_file();\n}\n\
     pub fn glob(p: &std::path::Path) {\n    use std::path::*;\n    let q: &Path = p;\n    q.is_file();\n}\n\
     pub fn nested_glob(p: &std::path::Path) {\n    use std::{fs, path::*};\n    let q: &crate::mine::Path = &crate::mine::Path;\n    let r: &Path = p;\n    q.is_file();\n    r.is_file();\n}\n",
  );
  for (f, site) in [
    ("body", "src/go.rs:5"),
    ("block", "src/go.rs:11"),
    ("group", "src/go.rs:17"),
    ("module", "src/go.rs:22"),
    ("glob", "src/go.rs:30"),
    ("nested_glob", "src/go.rs:37"),
  ] {
    let out = callees(&r, f);
    assert!(!row(&out, site).contains("(Exact)"), "{f}: {out}");
  }
  let out = callees(&r, "kept");
  assert!(
    row(&out, "src/go.rs:25").contains("src/mine.rs::Path::is_file  (Exact)"),
    "{out}"
  );
  // A glob binds no name the adapter knows, but may bind any: a path that
  // starts at `crate` keeps its type.
  let out = callees(&r, "nested_glob");
  assert!(
    row(&out, "src/go.rs:36").contains("src/mine.rs::Path::is_file  (Exact)"),
    "{out}"
  );
}

#[test]
fn a_rust_field_type_comes_only_from_the_impl_s_own_struct() {
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub mod holder;\npub mod imp;\npub mod work;\n",
  );
  r.write(
    "src/work.rs",
    "pub struct Right;\nimpl Right { pub fn work(&self) {} }\npub struct Wrong;\nimpl Wrong { pub fn work(&self) {} }\n",
  );
  r.write(
    "src/holder.rs",
    "use crate::work::Right;\npub struct Holder { pub field: Right }\n",
  );
  r.write(
    "src/imp.rs",
    "use crate::holder::Holder;\nuse crate::work::Wrong;\n\n\
     mod other {\n    use crate::work::Wrong;\n    pub struct Holder { pub field: Wrong }\n}\n\n\
     impl Holder {\n    pub fn go(&self) {\n        self.field.work();\n    }\n}\n\n\
     pub struct Kept { field: Wrong }\n\
     impl Kept {\n    pub fn kept(&self) {\n        self.field.work();\n    }\n}\n",
  );
  let out = callees(&r, "go");
  assert!(!row(&out, "src/imp.rs:11").contains("Wrong::work"), "{out}");
  let out = callees(&r, "kept");
  assert!(
    row(&out, "src/imp.rs:18").contains("src/work.rs::Wrong::work  (Exact)"),
    "{out}"
  );
}

// ---------- An arrow's parameter ----------

/// The callee rows of `out` without their file and line.
fn targets(out: &str) -> Vec<String> {
  out
    .lines()
    .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
    .map(|l| l.split_once(' ').map_or(l, |(_, t)| t).trim().to_string())
    .collect()
}

#[test]
fn an_arrow_s_unparenthesized_parameter_binds_like_a_parenthesized_one() {
  let r = Repo::new();
  r.write(
    "a.ts",
    "export class A { work(): void {} }\n\
     export class B { work(): void {} }\n\
     export const bare = a => { a = new A(); a.work(); };\n\
     export const paren = (a) => { a = new A(); a.work(); };\n",
  );
  let bare = callees(&r, "bare");
  let paren = callees(&r, "paren");
  assert!(
    !row_with(&paren, "a.ts:4", "work").contains("(Exact)"),
    "{paren}"
  );
  assert_eq!(targets(&bare), targets(&paren), "{bare}\n{paren}");
}

// ---------- Deep nesting (#161) ----------

#[test]
fn a_deeply_nested_rust_reference_type_does_not_overflow_the_stack() {
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    &format!(
      "pub struct T;\nimpl T {{ pub fn m(&self) {{}} }}\npub fn f() {{\n    let x: {}T = todo!();\n    x.m();\n}}\n",
      "&".repeat(50_000)
    ),
  );
  let out = callees(&r, "f");
  assert!(
    row_with(&out, "src/lib.rs:5", "m").contains("T::m"),
    "{out}"
  );
}

#[test]
fn a_deeply_nested_python_assignment_target_does_not_overflow_the_stack() {
  let r = Repo::new();
  let depth = 20_000;
  r.write(
    "m.py",
    &format!(
      "class Thing:\n    def m(self): pass\n\n\ndef f(v):\n    {}x{} = v\n    t = Thing()\n    t.m()\n",
      "(".repeat(depth),
      ",)".repeat(depth)
    ),
  );
  let out = callees(&r, "f");
  assert!(
    row_with(&out, "m.py:8", "m").contains("m.py::Thing::m  (Exact)"),
    "{out}"
  );
}

#[test]
fn a_deeply_nested_typescript_annotation_does_not_overflow_the_stack() {
  let r = Repo::new();
  let depth = 20_000;
  r.write(
    "a.ts",
    &format!(
      "export class Thing {{ m(): void {{}} }}\nexport function f(t: {}Thing{}) {{\n  t.m();\n}}\n",
      "(".repeat(depth),
      ")".repeat(depth)
    ),
  );
  let out = callees(&r, "f");
  assert!(
    row_with(&out, "a.ts:3", "m").contains("a.ts::Thing::m  (Exact)"),
    "{out}"
  );
}
