//! Declarations inside a preprocessor conditional (`#ifndef`, `#ifdef`, `#if`,
//! with their `#elif` and `#else` branches) are read in C++ and C#, so an
//! include-guarded header no longer outlines as empty (#182); and a C++
//! namespace nested in braces inside another is read (#76).

mod common;

use common::{stderr, stdout, Repo};
use std::process::Output;

fn ok(out: Output) -> String {
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  stdout(&out)
}

#[test]
fn an_include_guarded_header_is_outlined() {
  let r = Repo::new();
  r.write(
    "widget.hpp",
    "#ifndef WIDGET_HPP\n#define WIDGET_HPP\nclass Widget {\n public:\n  void draw();\n};\n\
     inline int widget_count() { return 1; }\nvoid render() {\n#ifdef DEBUG\n  widget_count();\n#endif\n}\n#endif\n",
  );
  let map = ok(r.run(&["map", "widget.hpp"]));
  for entry in ["class Widget", "void draw()", "widget_count()", "render()"] {
    assert!(map.contains(entry), "{entry}: {map}");
  }
  let show = ok(r.run(&["show", "widget.hpp", "Widget"]));
  assert!(show.contains("void draw();"), "{show}");
  // A call made inside a conditional reaches the call graph too.
  let callers = ok(r.run(&["callers", "widget_count", "."]));
  assert!(callers.contains("widget.hpp::render"), "{callers}");
}

#[test]
fn every_branch_is_read_but_one_switched_off() {
  let r = Repo::new();
  r.write(
    "platform.cpp",
    "#ifdef _WIN32\nvoid win_only() {}\n#elif defined(__APPLE__)\nvoid mac_only() {}\n\
     #else\nvoid posix_only() {}\n#endif\n#if 0\nvoid switched_off() {}\n#else\nvoid built() {}\n#endif\n",
  );
  let map = ok(r.run(&["map", "platform.cpp"]));
  for entry in ["win_only()", "mac_only()", "posix_only()", "built()"] {
    assert!(map.contains(entry), "{entry}: {map}");
  }
  assert!(!map.contains("switched_off"), "{map}");
}

#[test]
fn a_class_body_reads_its_conditional_members() {
  let r = Repo::new();
  r.write(
    "svc.hpp",
    "class Svc {\n public:\n#ifdef DEBUG\n  void dump();\n#elif defined(TRACE)\n  int traced;\n\
     #else\n  Svc();\n#endif\n  void run();\n};\n",
  );
  let map = ok(r.run(&["map", "svc.hpp"]));
  for entry in ["void dump()", "int traced", "Svc()", "void run()"] {
    assert!(map.contains(entry), "{entry}: {map}");
  }
}

#[test]
fn csharp_members_and_types_under_if_are_read() {
  let r = Repo::new();
  r.write(
    "Svc.cs",
    "#if NET6\nnamespace Modern { public class OnlySix { } }\n#endif\npublic class Svc\n{\n\
     #if DEBUG\n    public void DebugDump() { }\n#elif TRACE\n    public void TraceDump() { }\n\
     #else\n    public int Plain;\n#endif\n#if false\n    public void SwitchedOff() { }\n#endif\n\
     #region Api\n    public void Run() { }\n    #endregion\n}\n",
  );
  let map = ok(r.run(&["map", "Svc.cs"]));
  for entry in [
    "class OnlySix",
    "DebugDump()",
    "TraceDump()",
    "Plain",
    "Run()",
  ] {
    assert!(map.contains(entry), "{entry}: {map}");
  }
  assert!(!map.contains("SwitchedOff"), "{map}");
}

#[test]
fn a_namespace_nested_in_braces_is_read() {
  let r = Repo::new();
  r.write(
    "nested.cpp",
    "namespace A {\nnamespace In {\nclass X {\n  void run();\n};\n}\nclass Y {};\n}\n",
  );
  let map = ok(r.run(&["map", "nested.cpp"]));
  for entry in ["namespace In", "class X", "void run()", "class Y"] {
    assert!(map.contains(entry), "{entry}: {map}");
  }
  let show = ok(r.run(&["show", "nested.cpp", "X"]));
  assert!(show.contains("class X"), "{show}");
}

/// Each `#elif` nests inside the branch before it, so a long chain is a deep
/// tree; it is unwrapped without a stack frame per branch.
#[test]
fn a_long_elif_chain_is_read_whole() {
  let r = Repo::new();
  let n = 5_000;
  let mut src = String::from("#if defined(B0)\nvoid f0() {}\n");
  for i in 1..n {
    src.push_str(&format!("#elif defined(B{i})\nvoid f{i}() {{}}\n"));
  }
  src.push_str("#endif\n");
  r.write("chain.cpp", &src);
  let map = ok(r.run(&["map", "chain.cpp"]));
  assert_eq!(map.matches("void f").count(), n, "{:.300}", map);
}

/// A branch switched off in any spelling of a constant zero is not built, and
/// neither are the calls a function body makes inside one; its `#else` side
/// is read as usual.
#[test]
fn a_switched_off_branch_holds_no_declarations_or_calls() {
  let r = Repo::new();
  r.write(
    "off.cpp",
    "#if (0)\nvoid paren_off() {}\n#endif\n#if 0L\nvoid suffix_off() {}\n#endif\n\
     #if '0'\nvoid char_on() {}\n#endif\n\
     void helper() {}\nvoid fallback() {}\nvoid run() {\n#if 0\n  helper();\n#else\n  fallback();\n#endif\n}\n",
  );
  let map = ok(r.run(&["map", "off.cpp"]));
  assert!(
    !map.contains("paren_off") && !map.contains("suffix_off"),
    "{map}"
  );
  // A character constant is not zero, however it reads.
  assert!(map.contains("char_on()"), "{map}");
  let helper = ok(r.run(&["callers", "helper", "."]));
  assert!(helper.contains("# 0 caller(s)"), "{helper}");
  let fallback = ok(r.run(&["callers", "fallback", "."]));
  assert!(fallback.contains("off.cpp::run"), "{fallback}");
}

/// An interface member is public without saying so, under `#if` too, so a view
/// that hides private members keeps it.
#[test]
fn a_csharp_interface_member_under_if_stays_public() {
  let r = Repo::new();
  r.write(
    "IRepo.cs",
    "public interface IRepo\n{\n    void Load();\n#if DEBUG\n    void Dump();\n#elif TRACE\n    void Trace();\n#else\n    void Plain();\n#endif\n}\n",
  );
  let digest = ok(r.run(&["digest", "IRepo.cs"]));
  for member in ["Load()", "Dump()", "Trace()", "Plain()"] {
    assert!(digest.contains(member), "{member}: {digest}");
  }
}
