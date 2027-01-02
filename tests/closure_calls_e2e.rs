//! A call inside an anonymous closure belongs to the declaration around it
//! (#179, #130): `.map(|x| helper(x))`, `forEach { helper(it) }`, a Java,
//! Scala, C#, C++ or Python lambda, a PHP closure and a Go function literal
//! each give `helper` a caller. No adapter makes a declaration of a closure,
//! so the walk goes through it, as the TypeScript walker already did (#23).

mod common;

use common::{stderr, stdout, Repo};

/// `(file, source, callers of helper the answer must name)` per language.
const CASES: &[(&str, &str, &[&str])] = &[
  (
    "lib.rs",
    "pub fn helper(x: i32) -> i32 { x + 1 }\n\
     pub fn outer(v: Vec<i32>) -> Vec<i32> { v.into_iter().map(|x| helper(x)).collect() }\n",
    &["outer"],
  ),
  (
    "Streams.java",
    "class Streams {\n    static int helper(int x) { return x + 1; }\n\
     \x20   static void outer(java.util.List<Integer> v) { v.forEach(x -> helper(x)); }\n}\n",
    &["outer"],
  ),
  (
    "Lists.kt",
    "fun helper(x: Int): Int = x + 1\nfun outer(v: List<Int>) { v.forEach { helper(it) } }\n\
     fun anon(v: List<Int>) = v.map(fun(x: Int) = helper(x))\n",
    &["outer", "anon"],
  ),
  (
    "Seqs.scala",
    "object Seqs {\n  def helper(x: Int): Int = x + 1\n\
     \x20 def outer(v: List[Int]): List[Int] = v.map(x => helper(x))\n}\n",
    &["outer"],
  ),
  (
    "Linq.cs",
    "using System.Linq;\nclass Linq {\n    static int helper(int x) { return x + 1; }\n\
     \x20   static void outer(int[] v) { var r = v.Select(x => helper(x)).ToList(); }\n\
     \x20   static void local() { int Twice(int y) => helper(helper(y)); Twice(1); }\n}\n",
    &["outer", "local"],
  ),
  (
    "algo.cpp",
    "#include <algorithm>\n#include <vector>\nint helper(int x) { return x + 1; }\n\
     void outer(std::vector<int>& v) { std::for_each(v.begin(), v.end(), [](int x) { helper(x); }); }\n",
    &["outer"],
  ),
  (
    "label.go",
    "package demo\n\nfunc helper(id string) string { return \"L\" + id }\n\n\
     func viaClosure(ids []string) {\n\tadd := func(id string) { _ = helper(id) }\n\tadd(ids[0])\n}\n\n\
     func viaArgument(ids []string) { each(ids, func(id string) { _ = helper(id) }) }\n\n\
     func each(ids []string, f func(string)) { f(ids[0]) }\n",
    &["viaClosure", "viaArgument"],
  ),
  (
    "list.php",
    "<?php\nfunction helper($x) { return $x; }\n\
     function closure($v) { return array_map(function ($x) { return helper($x); }, $v); }\n\
     class Lists {\n  function arrow($v) { return array_map(fn($x) => helper($x), $v); }\n}\n",
    &["closure", "Lists::arrow"],
  ),
  (
    "lists.py",
    "def helper(x):\n    return x\n\n\ndef outer(v):\n    return sorted(v, key=lambda x: helper(x))\n",
    &["outer"],
  ),
];

#[test]
fn a_call_in_a_closure_belongs_to_the_function_around_it() {
  for (file, source, callers) in CASES {
    let r = Repo::new();
    r.write(file, source);
    let out = r.run(&["callers", "helper", "."]);
    assert!(out.status.success(), "{file}: {}", stderr(&out));
    let found = stdout(&out);
    for caller in *callers {
      assert!(
        found.contains(&format!("::{caller}")),
        "{file}: {caller} missing:\n{found}"
      );
    }
  }
}

/// What a lambda is given is no function, and hides nothing outside of it.
#[test]
fn a_parameter_of_a_lambda_is_what_it_calls() {
  let r = Repo::new();
  r.write("util.py", "def helper():\n    return 1\n");
  r.write(
    "lists.py",
    "def outer(v):\n    each(v, lambda helper, n=1: helper(n))\n\n\ndef each(v, f):\n    pass\n",
  );
  let found = stdout(&r.run(&["callees", "outer", "."]));
  assert!(
    found.contains("[unresolved] helper  (Ambiguous)"),
    "{found}"
  );
  assert!(!found.contains("util.py"), "{found}");
  r.write(
    "lists.py",
    "from util import helper\n\n\nclass Box:\n    def items(self):\n        return []\n\n\n\
     def outer(x: Box):\n    helper(x.items(), key=lambda x, n=helper(): x.key())\n    \
     each(lambda helper: helper(1))\n",
  );
  let found = stdout(&r.run(&["callees", "outer", "."]));
  assert!(found.contains("lists.py::Box::items  (Exact)"), "{found}");
  assert!(
    found.contains("lists.py:10    util.py::helper  (Exact)"),
    "{found}"
  );
  assert!(
    found.contains("lists.py:11    [unresolved] helper  (Ambiguous)"),
    "{found}"
  );
}

/// A name that it binds itself is no function of the file.
#[test]
fn a_name_that_a_lambda_binds_is_its_own() {
  let r = Repo::new();
  r.write(
    "lists.py",
    "def helper():\n    return 1\n\n\ndef outer(v):\n    \
     each(v, lambda: (helper := make(), helper()))\n    helper()\n",
  );
  let found = stdout(&r.run(&["callees", "outer", "."]));
  let words = |l: &str| l.split_whitespace().collect::<Vec<_>>().join(" ");
  let rows: Vec<String> = found.lines().map(words).collect();
  for row in [
    "lists.py:6 [unresolved] helper (Ambiguous)",
    "lists.py:7 lists.py::helper (Exact)",
  ] {
    assert!(rows.iter().any(|r| r == row), "{row}: {found}");
  }
}

/// Nor is its `self` the object of the method around it. In the body of a class it is.
#[test]
fn the_self_of_a_lambda_is_another_object() {
  let r = Repo::new();
  r.write(
    "lists.py",
    "class Box:\n    def run(self):\n        pass\n\n    def outer(self, v):\n        \
     each(v, lambda self: self.run())\n\n    at = property(lambda self: self.run())\n\n\n\
     class Cart:\n    def run(self):\n        pass\n\n\ndef each(v, f):\n    pass\n",
  );
  let found = stdout(&r.run(&["callers", "Box.run", "."]));
  assert!(found.contains("lists.py::Box::at  (Exact)"), "{found}");
  assert!(!found.contains("lists.py::Box::outer"), "{found}");
  // It has what the class inherits.
  r.write(
    "boxes.py",
    "from lists import Box, Cart\n\n\nclass Big(Box):\n    at = property(lambda self: self.run())\n",
  );
  let found = stdout(&r.run(&["callers", "Box.run", "."]));
  assert!(found.contains("boxes.py::Big::at  (Exact)"), "{found}");
}

/// And `callees` of the enclosing function lists the call beside the ones
/// around the closure.
#[test]
fn callees_include_the_calls_in_a_closure() {
  let r = Repo::new();
  r.write("lib.rs", CASES[0].1);
  let out = stdout(&r.run(&["callees", "outer", "."]));
  for callee in ["helper", "map", "collect"] {
    assert!(out.contains(callee), "{callee}: {out}");
  }
}
