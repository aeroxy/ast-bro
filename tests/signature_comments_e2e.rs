//! A comment inside a declaration's head is no part of its signature, in the outline and in
//! `diff` (#384).

mod common;

use common::{stderr, stdout, Repo};

fn ok(r: &Repo, args: &[&str]) -> String {
  let out = r.run(args);
  assert!(out.status.success(), "{args:?}: {}", stderr(&out));
  stdout(&out)
}

/// A file, and the line that the outline has for it.
const FILES: &[(&str, &str, &str)] = &[
  (
    "a.rs",
    "fn total(\n  a: i32, // first\n  b: i32 /* second */, c: i32,\n) -> i32 {\n  1\n}\n",
    "fn total( a: i32, b: i32, c: i32, ) -> i32  L1-6",
  ),
  (
    "a.go",
    "package p\n\nfunc total(\n\ta int, // first\n\tb int,\n) int {\n\treturn 1\n}\n",
    "func total( a int, b int, ) int  L3-8",
  ),
  (
    "b.go",
    "package p\n\ntype A struct{}\n\nfunc (a *A) total(\n\tb int, // first\n) int {\n\treturn 1\n}\n",
    "func (a *A) total( b int, ) int  L5-9",
  ),
  (
    "c.ts",
    "export /* first */ const total = (a: number) => {\n  return a;\n};\n",
    "export const total = (a: number) =>  L1-3",
  ),
  (
    "c.cpp",
    "struct A {\n  int /* first */ total;\n};\n",
    "int total  L2",
  ),
  (
    "A.java",
    "class A {\n  int total(\n    int a, // first\n    int b\n  ) { // body\n    return 1;\n  }\n}\n",
    "int total( int a, int b )  L2-7",
  ),
  (
    "B.java",
    "class A {\n  int/* a */total(/* first */ List</* c */ A /* d */> a) {\n    return 1;\n  }\n}\n",
    "int total(List<A> a)  L2-4",
  ),
  (
    "C.java",
    "class A {\n  void total(类型/* first */参数, int/* b */$x) {\n  }\n}\n",
    "void total(类型 参数, int $x)  L2-3",
  ),
  (
    "A.cs",
    "class A {\n  int total(\n    int a, // first\n    int b\n  ) { // body\n    return 1;\n  }\n}\n",
    "int total( int a, int b )  L2-7",
  ),
  (
    "a.kt",
    "fun total(\n  a: Int, // first\n  b: Int,\n): Int {\n  return 1\n}\n",
    "fun total( a: Int, b: Int, ): Int  L1-6",
  ),
  (
    "a.scala",
    "object A {\n  def total(\n    a: Int, // first\n    b: Int\n  ): Int = {\n    1\n  }\n}\n",
    "def total( a: Int, b: Int ): Int  L2-7",
  ),
  (
    "a.ts",
    "function total(\n  a: number, // first\n  b: number,\n): number {\n  return 1;\n}\n",
    "function total( a: number, b: number, ): number  L1-6",
  ),
  (
    "b.ts",
    "export const total = (\n  a: number, // first\n  b: number,\n) => {\n  return 1;\n};\n",
    "export const total = ( a: number, b: number, ) =>  L1-6",
  ),
  (
    "a.c",
    "int total(\n  int a, // first\n  int b\n) {\n  return 1;\n}\n",
    "int total(int a, int b)  L1-6",
  ),
  (
    "a.php",
    "<?php\nfunction total(\n  $a, // first\n  $b\n) {\n  return 1;\n}\n",
    "function total($a, $b)  L2-7",
  ),
  (
    "b.py",
    "total: Annotated[\n    int,  # first\n    \"x\",\n] = 1\n",
    "total: Annotated[ int, \"x\", ]  L1-4",
  ),
  (
    "B.cs",
    "class A {\n  int total => a // first\n    + b;\n}\n",
    "int total => a + b  L2-3",
  ),
  (
    "b.cpp",
    "int total(const char* /* first */ name);\n",
    "int total(const char* name)  L1",
  ),
  (
    "b.rb",
    "class A\n  has_many :total, # first\n           dependent: :destroy\nend\n",
    "has_many :total, dependent: :destroy  L2-3",
  ),
  (
    "a.ex",
    "defmodule A do\n  @type total ::\n          :a # first\n          | :b\nend\n",
    "@type total :: :a | :b  L2-4",
  ),
  (
    "a.rb",
    "def total(\n  a, # first\n  b\n)\n  1\nend\n",
    "def total(a, b)  L1-6",
  ),
  (
    "a.py",
    "def total(\n    a,  # first\n    b,\n):  # noqa\n    # Sum them.\n    return 1\n",
    "def total( a, b, )  L1-6",
  ),
];

#[test]
fn a_comment_is_no_part_of_a_signature() {
  for (file, text, want) in FILES {
    let r = Repo::new();
    r.write(file, text);
    let map = ok(&r, &["map", file]);
    let found = map.lines().any(|l| l.trim_start() == *want);
    assert!(found, "{file}: {want}\n{map}");
  }
}

/// So its change is none of the signature, and no caller has to follow it.
#[test]
fn a_changed_comment_changes_no_signature() {
  for (file, text, _) in FILES {
    let r = Repo::new();
    r.write(file, text);
    r.commit("one");
    let text = text
      .replace("first", "the first")
      .replace("Sum them", "Add them");
    r.write(file, &text);
    let diff = ok(&r, &["diff"]);
    assert!(diff.contains("1 more reformatted only"), "{file}: {diff}");
    assert!(!diff.contains("total"), "{file}: {diff}");
  }
}
