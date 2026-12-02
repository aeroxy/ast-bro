//! A call inside an anonymous closure belongs to the declaration around it
//! (#179, #130): `.map(|x| helper(x))`, `forEach { helper(it) }`, a Java,
//! Scala, C# or C++ lambda and a Go function literal each give `helper` a
//! caller. No adapter makes a declaration of a closure, so the walk goes
//! through it, as the TypeScript walker already did (#23).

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
