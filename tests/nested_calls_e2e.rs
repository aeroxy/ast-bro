//! A function or a class inside a body is no declaration of its own, so what it
//! calls the declaration around it calls (#330). What it binds is its own: names
//! on its lines, and the `this` of a class.

mod common;

use common::{stderr, stdout, Repo};

/// The `matches` of `command symbol`, each as `show` has it.
fn matches(r: &Repo, command: &str, symbol: &str, show: &[&str]) -> Vec<String> {
  let out = r.run(&[command, symbol, "--json", "."]);
  assert!(out.status.success(), "{symbol}: {}", stderr(&out));
  let doc: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
  let all = doc["matches"].as_array().unwrap();
  all
    .iter()
    .map(|m| {
      let parts = show.iter().map(|k| m[*k].as_str().unwrap());
      parts.collect::<Vec<_>>().join(" ")
    })
    .collect()
}

fn callees(r: &Repo, source: &str) -> Vec<String> {
  matches(r, "callees", source, &["target", "confidence"])
}

fn repo(files: &[(&str, &str)]) -> Repo {
  let r = Repo::new();
  for (path, text) in files {
    r.write(path, text);
  }
  r
}

#[test]
fn an_inner_function_s_call_is_one_of_the_function_around_it() {
  for (file, text, callers) in [
    (
      "a.py",
      "def helper(x):\n    return x\n\n\n\
       def deco(f):\n    def wrapper(*args):\n        return f(helper(args))\n    return wrapper\n\n\n\
       def sort(v):\n    return sorted(v, key=lambda x: helper(x))\n",
      &["deco", "sort"][..],
    ),
    (
      "a.php",
      "<?php\nfunction helper($x) { return $x; }\n\
       function closure($v) { return array_map(function ($x) { return helper($x); }, $v); }\n\
       function arrow($v) { return array_map(fn($x) => helper($x), $v); }\n",
      &["arrow", "closure"],
    ),
    (
      "a.js",
      "function helper(x) { return x; }\n\
       function outer() {\n  function inner() { return helper(1); }\n  return inner();\n}\n\
       function api() { return { get() { return helper(1); } }; }\n",
      &["api", "outer"],
    ),
    (
      "a.rs",
      "pub fn helper(x: i32) -> i32 { x }\n\
       pub fn outer() -> i32 {\n    fn inner() -> i32 { helper(1) }\n    inner()\n}\n",
      &["outer"],
    ),
    (
      "A.java",
      "class A {\n  static int helper(int x) { return x; }\n\
       \x20 void outer() { run(new Runnable() { public void run() { helper(1); } }); }\n}\n",
      &["A::outer"],
    ),
    (
      "K.kt",
      "fun helper(x: Int) = x\n\
       fun outer() { run(object : Runnable { override fun run() { helper(1) } }) }\n\
       fun local() { fun inner() = helper(1); inner() }\n",
      &["local", "outer"],
    ),
    (
      "S.scala",
      "object S {\n  def helper(x: Int) = x\n\
       \x20 def outer() = { def inner() = helper(1); inner() }\n\
       \x20 def made() = new Runnable { def run() = helper(1) }\n}\n",
      &["S::made", "S::outer"],
    ),
    (
      "a.cpp",
      "int helper(int x) { return x; }\n\
       void outer() {\n  struct L { void go() { helper(1); } };\n  L().go();\n}\n",
      &["outer"],
    ),
    (
      "a.rb",
      "def helper(x)\n  x\nend\n\ndef outer\n  def inner(x)\n    helper(x)\n  end\nend\n",
      &["outer"],
    ),
  ] {
    let r = repo(&[(file, text)]);
    let want: Vec<String> = callers.iter().map(|c| format!("{file}::{c}")).collect();
    let mut got = matches(&r, "callers", "helper", &["source"]);
    got.sort();
    assert_eq!(got, want, "{file}");
  }
}

/// Each local class has a method `own`, and a base with `log`. The class around
/// has `own` and `step`. A call of the local class's own method is none of the
/// enclosing one's, and one on its `this` is a guess by name where the type is
/// not known.
#[test]
fn this_in_a_local_class_is_another_object() {
  for (file, text, want) in [
    (
      "A.java",
      "class Base { void log() {} }\nclass Host {\n  void step() {}\n  void own() {}\n  void outer() {\n\
       \x20   new Base() {\n      void go() { this.own(); own(); this.step(); this.log(); step(); }\n\
       \x20     void own() {}\n    };\n  }\n}\n",
      &[
        "[unresolved] Base Ambiguous",
        "A.java::Base::log Inferred",
        "A.java::Host::step Exact",
        "A.java::Host::step Inferred",
      ][..],
    ),
    (
      "K.kt",
      "open class Base { fun log() {} }\nclass Host {\n  fun step() {}\n  fun own() {}\n  fun outer() {\n\
       \x20   object : Base() {\n      fun go() { this.own(); own(); this.step(); this.log(); step() }\n\
       \x20     fun own() {}\n    }\n\
       \x20   fun String.ext() { this.step() }\n  }\n}\n",
      &[
        "K.kt::Base::log Inferred",
        "K.kt::Host::step Exact",
        "K.kt::Host::step Inferred",
        "K.kt::Host::step Inferred",
      ],
    ),
    (
      "S.scala",
      "class Base { def log() = 1 }\nclass Host {\n  def step() = 1\n  def own() = 1\n  def outer() = {\n\
       \x20   class L extends Base {\n      def go() = { this.own(); own(); this.step(); this.log(); step() }\n\
       \x20     def own() = 1\n    }\n  }\n}\n",
      &[
        "S.scala::Base::log Inferred",
        "S.scala::Host::step Exact",
        "S.scala::Host::step Inferred",
      ],
    ),
    (
      "a.cpp",
      "struct Base { void log() {} };\nstruct Host {\n  static void step() {}\n  void own() {}\n  void outer() {\n\
       \x20   struct L : Base {\n      void go() { this->own(); own(); this->step(); this->log(); step(); }\n\
       \x20     void own();\n    };\n  }\n};\n",
      &[
        "a.cpp::Base::log Inferred",
        "a.cpp::Host::step Exact",
        "a.cpp::Host::step Inferred",
      ],
    ),
    (
      "a.php",
      "<?php\nclass Base { function log() {} }\nclass Host {\n  function step() {}\n  function own() {}\n\
       \x20 function outer() {\n    return new class extends Base {\n\
       \x20     function go() { $this->own(); self::own(); $this->step(); parent::log(); }\n\
       \x20     function own() {}\n    };\n  }\n}\n",
      &["a.php::Base::log Inferred", "a.php::Host::step Inferred"],
    ),
    (
      "a.rb",
      "class Host\n  def step(x)\n  end\n\n  def own(x)\n  end\n\n  def outer\n    def inner\n      step(1)\n    end\n\
       \x20   Class.new do\n      def go\n        own(1)\n        self.own(1)\n        step(1)\n      end\n\n\
       \x20     def own(x)\n      end\n    end\n  end\nend\n",
      &[
        "a.rb::Host::step Exact",
        "[unresolved] Class Ambiguous",
        "a.rb::Host::step Inferred",
      ],
    ),
    (
      "a.rs",
      "pub struct Host;\nimpl Host {\n    pub fn step(&self) {}\n    pub fn own(&self) {}\n\
       \x20   pub fn outer(&self) {\n        struct L;\n        impl L {\n            fn new() -> Self { L }\n\
       \x20           fn go(&self) { Self::new(); self.own(); self.step(); }\n\
       \x20           fn own(&self) {}\n        }\n\
       \x20       impl Host { fn more(&self) { self.step(); } }\n    }\n}\n",
      &["a.rs::Host::step Inferred", "a.rs::Host::step Exact"],
    ),
    (
      "a.ts",
      "class Base { log() {} }\nclass Host {\n  step() {}\n  own() {}\n  outer() {\n\
       \x20   class L extends Base {\n      f = () => this.log();\n\
       \x20     go() { this.own(); this.step(); this.f(); }\n      own() {}\n    }\n\
       \x20   const o = { go() { this.own(); this.step(); }, own: () => 1, as: () => this.own() };\n\
       \x20   xs.each(function () { this.step(); });\n  }\n}\n",
      &[
        "a.ts::Base::log Exact",
        "[unresolved] step Ambiguous",
        "a.ts::Host::own Exact",
        "[unresolved] step Ambiguous",
        "[unresolved] each Ambiguous",
        "[unresolved] step Ambiguous",
      ],
    ),
    (
      "a.py",
      "class Base:\n    def log(self):\n        pass\n\n\nclass Host:\n    def __init__(self):\n        self.base = Base()\n\n\
       \x20   def step(self):\n        pass\n\n    def own(self):\n        pass\n\n    def outer(self):\n\
       \x20       class L(Base):\n            def go(self):\n                self.own()\n                self.step()\n\
       \x20               self.log()\n                self.base.log()\n\n\
       \x20           def own(self):\n                pass\n\n\
       \x20           @classmethod\n            def make(cls):\n                return cls()\n\n\
       \x20       def wrapper(self):\n            self.step()\n\n\
       \x20       def closure():\n            self.step()\n            self.base.log()\n",
      &[
        "[unresolved] step Ambiguous",
        "a.py::Base::log Exact",
        "a.py::Base::log Inferred",
        "[unresolved] cls Ambiguous",
        "a.py::Host::step Inferred",
        "a.py::Host::step Exact",
        "a.py::Base::log Exact",
      ],
    ),
  ] {
    let r = repo(&[(file, text)]);
    assert_eq!(callees(&r, "Host.outer"), want, "{file}");
  }
}

/// `super` in a local class is what that one extends, and not the base of the class around.
#[test]
fn super_in_a_local_class_is_its_own_base() {
  for (file, text) in [
    (
      "a.ts",
      "class Outer { log() {} }\nclass Base { log() {} }\nclass Host extends Outer {\n  outer() {\n\
       \x20   return class L extends Base { go() { super.log(); } };\n  }\n}\n",
    ),
    (
      "a.py",
      "class Outer:\n    def log(self): pass\n\n\nclass Base:\n    def log(self): pass\n\n\n\
       class Host(Outer):\n    def outer(self):\n        class L(Base):\n\
       \x20           def go(self): super().log()\n",
    ),
  ] {
    let r = repo(&[(file, text)]);
    let found = callees(&r, "Host.outer");
    assert!(
      found.contains(&format!("{file}::Base::log Exact")),
      "{file}: {found:?}"
    );
    assert!(!found.iter().any(|row| row.contains("Outer")), "{found:?}");
  }
}

/// A name that an inner function binds hides another inside of it, and nowhere
/// else.
#[test]
fn a_name_of_an_inner_function_is_bound_there_only() {
  for (file, text) in [
    (
      "m.py",
      "class Tax:\n    pass\n\n\ndef outer():\n    def given(Tax):\n        return Tax(1)\n\n    return Tax(2)\n",
    ),
    (
      "K.kt",
      "class Tax(val x: Int)\nfun outer() {\n  fun given(Tax: (Int) -> Int) {\n    Tax(1)\n  }\n  Tax(2)\n}\n",
    ),
    (
      "S.scala",
      "case class Tax(x: Int)\nobject S {\n  def outer() = {\n    def held(Tax: Int => Int) =\n      Tax(1)\n    Tax(2)\n  }\n}\n",
    ),
    (
      "a.rs",
      "pub struct Tax(i32);\npub fn outer() {\n    fn given() {\n        struct Tax(i32);\n        Tax(1);\n    }\n    Tax(2);\n}\n",
    ),
  ] {
    let r = repo(&[(file, text)]);
    let built = ["[unresolved] Tax Ambiguous".to_string(), format!("{file}::Tax Exact")];
    assert_eq!(callees(&r, "outer"), built, "{file}");
  }
}

/// What the syntax says about a name's type holds in the function that binds it.
#[test]
fn a_receiver_has_the_type_of_the_nearest_function() {
  for (file, text) in [
    (
      "m.py",
      "class Base:\n    def log(self):\n        pass\n\n\nclass Other:\n    def log(self):\n        pass\n\n\n\
       def outer(x: Base):\n    def inner(x: Other):\n        x.log()\n\n    def closure():\n        x.log()\n",
    ),
    (
      "a.ts",
      "class Base { log() {} }\nclass Other { log() {} }\nfunction outer(x: Base) {\n\
       \x20 function inner(x: Other) {\n    x.log();\n  }\n  function closure() {\n    x.log();\n  }\n}\n",
    ),
  ] {
    let r = repo(&[(file, text)]);
    let called = ["Other", "Base"].map(|c| format!("{file}::{c}::log Exact"));
    assert_eq!(callees(&r, "outer"), called, "{file}");
  }
}

/// Of two functions in each other, both with an `x`, the inner one's counts in it, and the
/// outer one's on the lines around it.
#[test]
fn a_receiver_has_the_type_of_the_innermost_function() {
  let ts = "\
class A { save() {} }
class B { save() {} }
function outer() {
  each(() => {
    const x = new A();
    const object = {
      go() {
        const x = new B();
        x.save();
      },
    };
    x.save();
  });
}
";
  let py = "\
class A:
    def save(self): pass


class B:
    def save(self): pass


def outer(v):
    def middle(x: A):
        def inner(x: B):
            x.save()
        x.save()
";
  for (file, text) in [("a.ts", ts), ("a.js", ts), ("a.py", py)] {
    let r = repo(&[(file, text)]);
    let found = callees(&r, &format!("{file}::outer"));
    let saves = found.iter().filter(|row| row.contains("save"));
    let want = ["B", "A"].map(|class| format!("{file}::{class}::save Exact"));
    assert_eq!(
      saves.collect::<Vec<_>>(),
      want.iter().collect::<Vec<_>>(),
      "{file}"
    );
  }
}

/// Also where the inner one starts and ends on the lines of the outer one.
#[test]
fn a_closure_on_the_lines_of_its_function_hides_a_parameter() {
  let text =
    "class A { save() {} }\nfunction outer(x: A) { return xs.map(x => {\n  x.save();\n}); }\n";
  let found = callees(&repo(&[("a.ts", text)]), "outer");
  let is_exact = |row: &String| row.ends_with("save Exact");
  assert!(!found.iter().any(is_exact), "{found:?}");
}

/// Whatever else a star import around both brings in.
#[test]
fn a_parameter_of_an_inner_function_is_what_it_calls() {
  let text = "package p\ndef run() = 1\nobject Box {\n  import far._\n  def go() = {\n    \
              def helper(run: () => Int) = run()\n    helper(() => 2)\n  }\n}\n";
  let found = rows(text, "a.scala", "go", &["run"]);
  assert_eq!(found, ["[unresolved] run Ambiguous"]);
}

/// The rows of `callees <source>` that are about one of `names`.
fn rows(text: &str, file: &str, source: &str, names: &[&str]) -> Vec<String> {
  let found = callees(&repo(&[(file, text)]), source);
  let is_one = |row: &String| names.iter().any(|n| row.contains(n));
  found.into_iter().filter(is_one).collect()
}

/// A plain function has a `this` of its own in a local class too, and everywhere the one
/// around it if it is given that.
#[test]
fn this_of_a_plain_function() {
  let text = "\
class Base { log() {} }
class Svc { send() {} }
class Host {
  save() {}
  outer() {
    class L extends Base {
      svc: Svc;
      go() {
        this.svc.send();
        function inner() { this.log(); this.svc.send(); }
        const o = { run() { this.log(); } };
        xs.each(function () { this.log(); });
      }
    }
  }
  bound() {
    run(function () { this.save(); }.bind(this));
    xs.forEach(function () { this.save(); }, this);
    (function () { this.save(); }).call(this);
    run(function () { this.save(); }.bind(other));
    setTimeout(function () { this.save(); }, 0, this);
    on(this, function () { this.save(); });
  }
}
";
  let open = "[unresolved] log Ambiguous";
  assert_eq!(rows(text, "a.ts", "Host.outer", &["log"]), [open; 3]);
  let sends = rows(text, "a.ts", "Host.outer", &["send"]);
  let is_exact = sends.iter().map(|row| row.ends_with("Exact"));
  assert_eq!(is_exact.collect::<Vec<_>>(), [true, false], "{sends:?}");
  let (own, open) = ("a.ts::Host::save Exact", "[unresolved] save Ambiguous");
  assert_eq!(
    rows(text, "a.ts", "Host.bound", &["save"]),
    [own, own, own, open, open, open]
  );
}

#[test]
fn self_with_a_type_and_cls_are_the_local_class() {
  let text = "\
class Host:
    def step(self): pass

    def own(self): pass

    @classmethod
    def outer(cls):
        class L:
            @classmethod
            def make(cls):
                return cls()

    def typed(self):
        class L:
            def go(self: 'L'):
                self.own()
                self.step()

            def own(self): pass
";
  let open = "[unresolved] cls Ambiguous";
  assert_eq!(rows(text, "a.py", "Host.outer", &["cls", "Host"]), [open]);
  let step = "a.py::Host::step Inferred";
  assert_eq!(rows(text, "a.py", "Host.typed", &["Host"]), [step]);
}

/// `Self` is the local type, and a local function is none that the graph has.
#[test]
fn what_a_rust_body_declares_hides_the_module_s() {
  let text = "\
pub struct L(pub i32);
pub fn helper() {}
pub fn outer() {
    struct L(i32);
    impl L {
        fn make() -> Self { Self(1) }
    }
    fn helper() {}
    fn again() { helper(); again(); }
    helper();
}
pub fn other() { helper(); }
";
  let open = "[unresolved] L Ambiguous";
  assert_eq!(rows(text, "a.rs", "outer", &[""]), [open]);
  let helper = "a.rs::helper Exact";
  assert_eq!(rows(text, "a.rs", "other", &[""]), [helper]);
}

/// A `def` in the block of `describe` makes no class of the block, and a class in it is one.
#[test]
fn a_ruby_block_with_a_method_is_no_class() {
  let text = "\
class Users
  def create_user(o)
  end
end

describe \"x\" do
  def helper(x)
  end

  it \"a\" do
    create_user(name: 1)
    helper(1)
  end

  class Local
    def go
      create_user(1)
      own(1)
    end

    def own(x)
    end
  end
end
";
  let found = rows(text, "a.rb", "a.rb::<module>", &["_user", "helper", "own"]);
  let user = "a.rb::Users::create_user";
  let want = [format!("{user} Exact"), format!("{user} Inferred")];
  assert_eq!(found, want);
}
