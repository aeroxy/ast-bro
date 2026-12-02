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
  let r = repo();
  r.write(
    "p.cpp",
    "static int proto(int);\nint use_p() { return proto(1); }\nint proto(int x) { return x; }\n",
  );
  r.write(
    "q.cpp",
    "int proto(int x);\nint use_q() { return proto(2); }\n",
  );
  let callees = ok(&r, &["callees", "use_q", "."]);
  assert!(!callees.contains("p.cpp"), "{callees}");
  let callees = ok(&r, &["callees", "use_p", "."]);
  assert!(callees.contains("p.cpp::proto  (Exact)"), "{callees}");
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
