//! A C++ free function declared `static`, or anything in an unnamed
//! namespace, has internal linkage: only its own translation unit can call
//! it (#172). A call of the same name in another file is to a function that
//! file declares and something else defines, and used to bind `Exact` to the
//! file-local one whenever it was the project's only function of the name.

mod common;

use common::{stderr, stdout, Repo};

fn ok(r: &Repo, args: &[&str]) -> String {
  let out = r.run(args);
  assert!(out.status.success(), "{args:?}: stderr: {}", stderr(&out));
  stdout(&out)
}

fn repo() -> Repo {
  let r = Repo::new();
  r.write(
    "a.cpp",
    "static int log_it(int x) { return x; }\n\
     namespace {\n\
     int hidden(int x) { return x; }\n\
     namespace detail { int deep(int x) { return x; } }\n\
     }\n\
     template <typename T> static T ident(T x) { return x; }\n\
     int use_a() { return log_it(1) + hidden(2) + detail::deep(3) + ident(4); }\n",
  );
  r.write(
    "b.cpp",
    "int log_it(int x);  // defined in a library\n\
     int hidden(int x);  // defined in a library\n\
     int deep(int x);\n\
     int ident(int x);\n\
     int use_b() { return log_it(3) + hidden(4) + deep(5) + ident(6); }\n",
  );
  r
}

#[test]
fn another_file_s_call_does_not_reach_a_file_local_function() {
  let r = repo();
  let callees = ok(&r, &["callees", "use_b", "."]);
  assert!(!callees.contains("a.cpp"), "{callees}");
  for name in ["log_it", "hidden", "deep", "ident"] {
    let callers = ok(&r, &["callers", name, "."]);
    assert!(callers.contains("a.cpp::use_a"), "{name}: {callers}");
    // Not as a resolved caller, and not as a possible one either.
    assert!(!callers.contains("b.cpp"), "{name}: {callers}");
  }
}

#[test]
fn a_static_prototype_gives_the_later_definition_its_linkage() {
  // Parameters named apart, and a default value, do not change the type.
  let r = repo();
  r.write(
    "p.cpp",
    "static int proto(int a, const char* s = nullptr);\n\
     int use_p() { return proto(1); }\n\
     int proto(int x, const char *t) { return x; }\n",
  );
  r.write(
    "q.cpp",
    "int proto(int x, const char* t);\nint use_q() { return proto(2, 0); }\n",
  );
  let callees = ok(&r, &["callees", "use_q", "."]);
  assert!(!callees.contains("p.cpp"), "{callees}");
  let callees = ok(&r, &["callees", "use_p", "."]);
  assert!(callees.contains("p.cpp::proto  (Exact)"), "{callees}");
}

#[test]
fn a_static_prototype_reaches_a_reopened_namespace_a_qualified_definition_and_a_template() {
  let r = repo();
  r.write(
    "n.cpp",
    "namespace n { static int reo(int); }\n\
     namespace n { int reo(int x) { return x; } }\n\
     namespace m { static int qual(int); }\n\
     int m::qual(int x) { return x; }\n\
     template <typename T> static T tpl(T);\n\
     template <typename T> T tpl(T x) { return x; }\n",
  );
  r.write(
    "u.cpp",
    "int reo(int x);\nint qual(int x);\nint tpl(int x);\n\
     int use_u() { return reo(1) + qual(2) + tpl(3); }\n",
  );
  let callees = ok(&r, &["callees", "use_u", "."]);
  assert!(!callees.contains("n.cpp"), "{callees}");
  let public = ok(&r, &["map", "n.cpp", "--no-private"]);
  for name in ["reo", "qual", "tpl"] {
    assert!(!public.contains(name), "{name}: {public}");
  }
}

#[test]
fn a_static_prototype_reaches_a_definition_that_respells_its_types() {
  // A `const` on the parameter itself, an array for a pointer, and
  // parentheses around the name change nothing; a `const` pointee does.
  let r = repo();
  r.write(
    "w.cpp",
    "static int cst(int);\nint cst(const int x) { return x; }\n\
     static int arr(int[]);\nint arr(int* a) { return *a; }\n\
     static int (par)(int);\nint par(int x) { return x; }\n\
     static int pc(const char*);\nint pc(char* s) { return 0; }\n\
     static int nil(void);\nint nil() { return 0; }\n\
     static int ccst(const int);\nint ccst(int x) { return x; }\n\
     static int one(int), two(int);\nint two(int x) { return x; }\n\
     static int tp(int* const);\nint tp(int* q) { return 0; }\n\
     static int pp(int* const*);\nint pp(int** p) { return 0; }\n\
     static int rf(int* const&);\nint rf(int*& r) { return 0; }\n",
  );
  let public = ok(&r, &["map", "w.cpp", "--no-private"]);
  for name in ["cst", "arr", "par", "nil", "ccst", "two", "tp"] {
    assert!(!public.contains(name), "{name}: {public}");
  }
  // A `const` past the parameter's own pointer, or under a reference, is
  // part of the type.
  for sig in ["int pc(char* s)", "int pp(int** p)", "int rf(int*& r)"] {
    assert!(public.contains(sig), "{sig}: {public}");
  }
}

#[test]
fn a_static_prototype_leaves_other_overloads_external() {
  let r = repo();
  r.write(
    "o.cpp",
    "static int ov(int);\nint ov(int x) { return x; }\nint ov(double x) { return 1; }\n",
  );
  r.write(
    "s.cpp",
    "int ov(double x);\nint use_s() { return ov(2.0); }\n",
  );
  let callees = ok(&r, &["callees", "use_s", "."]);
  assert!(callees.contains("o.cpp::ov  (Exact)"), "{callees}");
  let public = ok(&r, &["map", "o.cpp", "--no-private"]);
  assert!(public.contains("int ov(double x)"), "{public}");
  assert!(!public.contains("int ov(int x)"), "{public}");
}

#[test]
fn its_own_file_still_calls_it() {
  let r = repo();
  let callees = ok(&r, &["callees", "use_a", "."]);
  for target in ["a.cpp::log_it", "a.cpp::?::hidden", "a.cpp::ident"] {
    assert!(
      callees.contains(&format!("{target}  (Exact)")),
      "{target}: {callees}"
    );
  }
}

#[test]
fn a_function_with_external_linkage_still_takes_the_call() {
  let r = repo();
  r.write("c.cpp", "int shared(int x) { return x; }\n");
  // Overloads share a qn, which stays callable from elsewhere while any of
  // them has external linkage, whichever comes last.
  r.write(
    "d.cpp",
    "int over(double x) { return 1; }\nstatic int over(int x) { return x; }\n",
  );
  r.write(
    "e.cpp",
    "int shared(int x);\nint over(double x);\nint use_e() { return shared(1) + over(2.0); }\n",
  );
  let callees = ok(&r, &["callees", "use_e", "."]);
  assert!(callees.contains("c.cpp::shared  (Exact)"), "{callees}");
  assert!(callees.contains("d.cpp::over  (Exact)"), "{callees}");
}

#[test]
fn a_header_s_internal_linkage_is_every_includer_s() {
  // A header's `static` function, or one in its unnamed namespace, is
  // copied into each file that includes it, so each can call it.
  let r = repo();
  r.write(
    "util.hpp",
    "static inline int clamp0(int x) { return x < 0 ? 0 : x; }\n\
     namespace { int helper_h() { return 1; } }\n",
  );
  r.write(
    "main.cpp",
    "#include \"util.hpp\"\nint run() { return clamp0(-1) + helper_h(); }\n",
  );
  let callees = ok(&r, &["callees", "run", "."]);
  assert!(callees.contains("util.hpp::clamp0  (Exact)"), "{callees}");
  assert!(
    callees.contains("util.hpp::?::helper_h  (Exact)"),
    "{callees}"
  );
  let public = ok(&r, &["map", "util.hpp", "--no-private"]);
  assert!(
    public.contains("clamp0") && public.contains("helper_h"),
    "{public}"
  );
}

#[test]
fn no_private_leaves_internal_linkage_out_and_static_methods_in() {
  let r = repo();
  r.write(
    "util.hpp",
    "struct Util {\n  static int twice(int x) { return 2 * x; }\n};\n",
  );
  let all = ok(&r, &["map", "a.cpp"]);
  for name in ["log_it", "hidden", "deep", "ident", "use_a"] {
    assert!(all.contains(name), "{name}: {all}");
  }
  let public = ok(&r, &["map", "a.cpp", "--no-private"]);
  for name in ["log_it", "hidden", "deep", "ident"] {
    assert!(!public.contains(name), "{name}: {public}");
  }
  assert!(public.contains("use_a"), "{public}");
  // In a class, `static` says there is no `this`, not linkage.
  let util = ok(&r, &["map", "util.hpp", "--no-private"]);
  assert!(util.contains("twice"), "{util}");
}
