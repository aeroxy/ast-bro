//! `callers` names every line that calls the target: a second call by the same
//! function, and a function's call of itself (#190).

mod common;

use common::{stderr, stdout, Repo};

fn ok(r: &Repo, args: &[&str]) -> String {
  let out = r.run(args);
  assert!(out.status.success(), "{args:?}: {}", stderr(&out));
  stdout(&out).replace('\\', "/")
}

fn repo() -> Repo {
  let r = Repo::new();
  r.write(
    "Cargo.toml",
    "[package]\nname = \"m\"\nversion = \"0.1.0\"\n",
  );
  r.write(
    "src/lib.rs",
    "\
pub fn compute(x: i32) -> i32 {
    if x > 100 {
        compute(x - 1)
    } else {
        x + 1
    }
}

pub fn process(x: i32) -> i32 {
    let a = compute(x);
    let b = compute(a);
    b
}

pub fn outer(x: i32) -> i32 {
    process(x)
}
",
  );
  r
}

#[test]
fn callers_lists_every_line() {
  let r = repo();
  let out = ok(&r, &["callers", "compute", ".", "--depth", "2"]);
  let rows: Vec<&str> = out.lines().skip(1).collect();
  assert_eq!(
    rows,
    [
      "src/lib.rs:3     depth=1 src/lib.rs::compute  (Exact)",
      "src/lib.rs:10, 11 depth=1 src/lib.rs::process  (Exact)",
      "src/lib.rs:16    depth=2 src/lib.rs::outer  (Exact)",
    ]
  );
  let json = ok(&r, &["callers", "compute", ".", "--json", "--compact"]);
  assert!(json.contains(r#""line":10,"lines":[10,11],"#), "{json}");
  assert!(json.contains(r#""line":3,"depth":1"#), "{json}");
  let json = ok(&r, &["impact", "compute", ".", "--json", "--compact"]);
  assert!(json.contains(r#""line":10,"lines":[10,11],"#), "{json}");
}

#[test]
fn a_call_that_is_less_sure_has_a_row_of_its_own() {
  let r = Repo::new();
  r.write(
    "a.py",
    "\
class Job:
    def run(self, other):
        other.run(1)

    def go(self, other):
        self.run(1)
        other.run(1)
        self.run(1)

    def all(self, other):
        self.go(1)
        other.go(1)
",
  );
  let out = ok(&r, &["callers", "Job.run", "."]);
  let rows = out.lines().skip(1).take_while(|l| !l.is_empty());
  assert_eq!(
    rows.collect::<Vec<_>>(),
    [
      "a.py:6, 8  depth=1 a.py::Job::go  (Exact)",
      "a.py:7     depth=1 a.py::Job::go  (Inferred)",
    ]
  );
  // `other.run(1)` in `run` is most likely no call of itself, but it can be.
  let open = "a.py:3     in a.py::Job::run recv=other  (Ambiguous)";
  assert!(out.ends_with(&format!("{open}\n")), "{out}");
  // What counts functions counts it once.
  let out = ok(&r, &["callees", "Job.go", ".", "--depth", "2"]);
  assert_eq!(out.matches("a.py::Job::run").count(), 1, "{out}");
  let out = ok(&r, &["impact", "Job.run", "."]);
  assert!(out.contains("1 symbols transitively affected"), "{out}");
  assert!(out.contains("called by (1)"), "{out}");
  let json = ok(&r, &["impact", "Job.run", ".", "--json", "--compact"]);
  assert!(json.contains(r#""line":6,"lines":[6,7,8],"#), "{json}");
}

/// Neither a function that calls itself nor one that calls it in two rows takes a place from
/// another in `context`.
#[test]
fn context_has_as_many_callers_as_before() {
  let r = Repo::new();
  let callers = (1..50).map(|n| format!("    def c{n}(self, other):\n        self.run({n})\n\n"));
  let callers: String = callers.collect();
  r.write(
    "a.py",
    &format!(
      "class Job:\n    def run(self, n):\n        self.run(n - 1)\n\n    \
       def c0(self, other):\n        self.run(0)\n        other.run(0)\n\n{callers}"
    ),
  );
  let out = ok(&r, &["context", "Job.run", ".", "--json"]);
  assert!(out.contains(r#""truncated": false"#), "{out}");
  assert_eq!(out.matches(r#""qn": "a.py::Job::c"#).count(), 50, "{out}");
}

/// One further up has every line that leads there, through whichever function.
#[test]
fn a_caller_further_up_has_every_line_too() {
  let r = Repo::new();
  r.write(
    "a.py",
    "def low(): pass\n\ndef left(): low()\n\ndef right(): low()\n\ndef top():\n    left()\n    right()\n",
  );
  let out = ok(&r, &["callers", "low", ".", "--depth", "3"]);
  assert_eq!(
    out.lines().skip(3).collect::<Vec<_>>(),
    ["a.py:8, 9  depth=2 a.py::top  (Exact)"]
  );
}

/// A helper of the tests that calls itself is not reached by that.
#[test]
fn a_call_of_itself_is_no_test() {
  let r = Repo::new();
  r.write("tests/helpers.py", "def walk(n):\n    return walk(n - 1)\n");
  r.commit("one");
  r.write("tests/helpers.py", "def walk(n):\n    return walk(n - 2)\n");
  let review = ok(&r, &["review"]);
  assert!(!review.contains("tests/helpers.py::walk"), "{review}");
}

/// PHP's `parent::` is another class.
#[test]
fn a_call_of_the_parents_method_is_none_of_itself() {
  let r = Repo::new();
  r.write(
    "a.php",
    "<?php\nclass Child extends Base {\n  function __construct() { parent::__construct(); }\n  \
     function open() { $this->open(); }\n}\n",
  );
  let out = ok(&r, &["callers", "Child.__construct", "."]);
  assert!(out.starts_with("# 0 caller(s)"), "{out}");
  let out = ok(&r, &["callers", "Child.open", "."]);
  assert!(
    out.contains("a.php:4     depth=1 a.php::Child::open"),
    "{out}"
  );
  // `review` names one that is gone.
  r.commit("one");
  r.write(
    "a.php",
    "<?php\nclass Child extends Base {\n  function __construct() { }\n  \
     function open() { $this->open(); }\n}\n",
  );
  let review = ok(&r, &["review"]);
  assert!(review.contains("- super.__construct"), "{review}");
  // Nor is it one of a function of the name around the class.
  for (file, text) in [
    (
      "a.php",
      "<?php\nfunction open() {}\nclass Child extends Base {\n  function open() { parent::open(); }\n}\n",
    ),
    (
      "a.js",
      "function open() {}\nclass Child extends Base { open() { super.open(); } }\n",
    ),
    (
      "A.java",
      "class Outer {\n  void open() {}\n  class Child extends Base { void open() { super.open(); } }\n}\n",
    ),
  ] {
    let r = Repo::new();
    r.write(file, text);
    let out = ok(&r, &["callees", "Child.open", "."]);
    assert!(!out.contains("(Exact)"), "{out}");
  }
}
