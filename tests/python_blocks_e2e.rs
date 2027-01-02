//! A Python function or class counts wherever a module or a class body declares
//! it: under `if`, `try` or `with` too (#332).

mod common;

use common::{stderr, stdout, Repo};

/// The output of `ast-bro <args>`, which must succeed.
fn ok(r: &Repo, args: &[&str]) -> String {
  let out = r.run(args);
  assert!(out.status.success(), "{args:?}: {}", stderr(&out));
  stdout(&out)
}

#[test]
fn each_branch_declares_its_own() {
  let r = Repo::new();
  r.write(
    "a.py",
    "\
try:
    import fast
except ImportError:
    def run(x):
        return slow(x)
else:
    def run(x):
        return fast.run(x)


def slow(x):
    return x


class Query:
    if True:
        def first(self):
            return slow(1)

        @property
        def last(self):
            return self.first()

    def all(self):
        return []
",
  );
  let map = ok(&r, &["map", "a.py"]);
  assert_eq!(map.matches("def run(x)").count(), 2, "{map}");
  for member in ["    def first(self)", "    @property def last(self)"] {
    assert!(map.contains(member), "{member}: {map}");
  }
  let show = ok(&r, &["show", "a.py", "run"]);
  for body in ["return slow(x)", "return fast.run(x)"] {
    assert!(show.contains(body), "{body}: {show}");
  }
  let callers = ok(&r, &["callers", "slow", "."]);
  for caller in ["a.py::run", "a.py::Query::first"] {
    assert!(callers.contains(caller), "{caller}: {callers}");
  }
  let callers = ok(&r, &["callers", "Query.first", "."]);
  assert!(callers.contains("a.py::Query::last  (Exact)"), "{callers}");
}

#[test]
fn every_block_is_read_but_no_body() {
  let r = Repo::new();
  let source = "\
if a:
    def in_if(): pass
    if b:
        class InNested:
            for x in y:
                def in_class(self): pass
elif c:
    def in_elif(): pass
else:
    def in_else(): pass
try:
    def in_try(): pass
except* OSError:
    def in_group(): pass
finally:
    def in_finally(): pass
try:
    pass
except OSError:
    def in_except(): pass
with a, b as c:
    async def in_with(): pass
for x in y:
    def in_for(): pass
while a:
    def in_while(): pass
match a:
    case 1:
        def in_case(): pass
def outer():
    if a:
        def not_inner(): pass
    return lambda: 1
if a:
    not_a_variable = 1
";
  r.write("b.py", source);
  let map = ok(&r, &["map", "b.py"]);
  let names = source.split_whitespace().filter(|w| w.starts_with("in_"));
  let names: Vec<_> = names.map(|n| n.split('(').next().unwrap()).collect();
  assert_eq!(names.len(), 12);
  for name in names.iter().chain(&["InNested", "outer"]) {
    assert!(map.contains(name), "{name}: {map}");
  }
  assert!(!map.contains("not_"), "{map}");
}

/// What another file gets of a class that the module declares in a block.
#[test]
fn a_class_in_a_block_gives_way() {
  let from_real = "from real import Foo\n";
  let open = "[unresolved] Foo  (Ambiguous)";
  for (module, want) in [
    (
      format!("{from_real}if __name__ == '__main__':\n    class Foo: pass\n"),
      "real.py::Foo  (Exact)",
    ),
    (format!("{from_real}if fast:\n    class Foo: pass\n"), open),
    (
      format!("{from_real}if fast:\n    class Foo: pass\nclass Foo: pass\n"),
      "m.py::Foo  (Exact)",
    ),
    (
      "try:\n    class Foo: pass\nexcept OSError:\n    from real import Foo\n".to_string(),
      open,
    ),
    (
      "if fast:\n    class Foo: pass\nelse:\n    class Foo: pass\n".to_string(),
      "m.py::Foo  (Exact)",
    ),
  ] {
    let r = Repo::new();
    r.write("real.py", "class Foo: pass\n");
    r.write("m.py", &module);
    r.write(
      "app.py",
      "from m import Foo\n\n\ndef build():\n    return Foo()\n",
    );
    let out = ok(&r, &["callees", "build", "."]);
    assert!(out.contains(want), "{want}: {module}: {out}");
  }
}

#[test]
fn a_class_in_a_block_is_sure_only_where_nothing_else_has_the_name() {
  let class = "    class Tax:\n        pass\n";
  let go = "def go():\n    return Tax()\n";
  for (top, target) in [
    (
      format!("if fast:\n{class}else:\n{class}"),
      "app.py::Tax  (Exact)",
    ),
    (
      format!("try:\n    import fast\nexcept ImportError:\n    @final\n{class}"),
      "app.py::Tax  (Exact)",
    ),
    (
      format!("from low import Tax\nif slow:\n{class}"),
      "[unresolved] Tax  (Ambiguous)",
    ),
    (
      format!("try:\n    from fast import Tax\nexcept ImportError:\n{class}"),
      "[unresolved] Tax  (Ambiguous)",
    ),
  ] {
    let r = Repo::new();
    r.write("low.py", "class Tax:\n    pass\n");
    r.write("app.py", &format!("{top}{go}"));
    let callees = ok(&r, &["callees", "go", "."]);
    assert!(
      callees.trim_end().ends_with(target),
      "{target}:\n{top}{callees}"
    );
  }
}
