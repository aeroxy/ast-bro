//! C++ member and top-level shapes the outline used to drop or misname
//! (part of #184): reference and pointer returns, conversion operators,
//! member templates, nested types, several declarators in one declaration,
//! function-pointer members, `union`, `typedef struct` and `extern "C"`; and
//! a definition's parameters, which were read from the wrong node.

mod common;

use common::{stderr, stdout, Repo};
use std::process::Output;

fn ok(out: Output) -> String {
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  stdout(&out)
}

/// `(kind, name)` of each member of the top-level declaration `name`.
fn members(r: &Repo, file: &str, name: &str) -> Vec<(String, String)> {
  let json: serde_json::Value = serde_json::from_str(&ok(r.run(&["map", file, "--json"]))).unwrap();
  json["files"][0]["declarations"]
    .as_array()
    .unwrap()
    .iter()
    .find(|d| d["name"] == name)
    .unwrap_or_else(|| panic!("no {name} in {json}"))["children"]
    .as_array()
    .unwrap()
    .iter()
    .map(|c| {
      (
        c["kind"].as_str().unwrap().to_string(),
        c["name"].as_str().unwrap().to_string(),
      )
    })
    .collect()
}

#[test]
fn class_members_keep_their_shape_and_name() {
  let r = Repo::new();
  r.write(
    "holder.hpp",
    "class Holder {\n public:\n  const int& getRef() const;\n  int* getPtr();\n\
     operator bool() const { return true; }\n  explicit operator int() const;\n\
     template <typename T> T convert(T t);\n  class Inner { void innerMethod(); };\n\
     enum Mode { A, B };\n  int a, b;\n  int (*handler)(int);\n  int arr[4];\n\
     Holder();\n  ~Holder();\n};\n",
  );
  let got = members(&r, "holder.hpp", "Holder");
  let has = |kind: &str, name: &str| got.iter().any(|(k, n)| k == kind && n == name);
  for (kind, name) in [
    ("method", "getRef"),
    ("method", "getPtr"),
    ("operator", "operator bool"),
    ("operator", "operator int"),
    ("method", "convert"),
    ("class", "Inner"),
    ("enum", "Mode"),
    ("field", "a"),
    ("field", "b"),
    // A pointer to a function is data, named by its identifier.
    ("field", "handler"),
    ("field", "arr"),
    ("ctor", "Holder"),
    ("dtor", "~Holder"),
  ] {
    assert!(has(kind, name), "{kind} {name}: {got:?}");
  }
  let show = ok(r.run(&["show", "holder.hpp", "getRef"]));
  assert!(show.contains("const int& getRef() const;"), "{show}");
  let map = ok(r.run(&["map", "holder.hpp"]));
  assert!(map.contains("int* getPtr()"), "{map}");
  assert!(map.contains("void innerMethod()"), "{map}");
}

#[test]
fn top_level_unions_typedefs_and_extern_c_are_read() {
  let r = Repo::new();
  r.write(
    "api.hpp",
    "union Value { int i; float f; };\ntemplate <typename T> union Slot { T t; int i; };\n\
     typedef struct {\n  int x;\n} Point;\ntypedef struct {\n  int h;\n} *Handle;\n\
     extern \"C\" { int c_linkage(int v) { return v; } }\nextern \"C\" int solo(int v) { return v; }\n",
  );
  let map = ok(r.run(&["map", "api.hpp"]));
  for entry in [
    "union Value",
    "union Slot",
    "struct Point",
    // A pointer alias names the type by its identifier, not `*Handle`.
    "struct Handle",
    "int c_linkage(int v)",
    "int solo(int v)",
  ] {
    assert!(map.contains(entry), "{entry}: {map}");
  }
  // A typedef spans the whole declaration, over every line of it.
  let show = ok(r.run(&["show", "api.hpp", "Point"]));
  assert!(show.contains("api.hpp:3-5 "), "{show}");
  assert!(show.contains("} Point;"), "{show}");
}

/// What a member's signature tells apart: a `const` overload, a conversion
/// operator's target, a ref qualifier; and the lines a member template takes.
#[test]
fn signatures_keep_qualifiers_and_member_templates_their_header() {
  let r = Repo::new();
  r.write(
    "q.hpp",
    "class Q {\n  const int& get() const;\n  int& get();\n  operator int*() const;\n\
     operator const int&() &&;\n  int size() const { return 0; }\n  int (max)(int a, int b);\n\
     template <typename T>\n  T convert(T t);\n  class Impl;\n  struct Inner { int x; } value;\n\
     typedef struct { int y; } Pt;\n  struct { int anon_x; } anon_value;\n};\n",
  );
  let map = ok(r.run(&["map", "q.hpp"]));
  for entry in [
    "const int& get() const",
    "int& get()",
    "operator int*() const",
    "operator const int&() &&",
    "int size() const",
    // Parentheses around a bare name still declare a function.
    "int max(int a, int b)",
    "class Impl",
    "struct Inner",
    "struct Inner value",
    "struct Pt",
    // An unnamed type's members are listed under the field declared with it.
    "struct {…} anon_value",
    "int anon_x",
  ] {
    assert!(map.contains(entry), "{entry}: {map}");
  }
  let show = ok(r.run(&["show", "q.hpp", "convert"]));
  assert!(show.contains("template <typename T>"), "{show}");
}

/// A definition's parameters and the `*` of its return type sit on its
/// declarator, and are read from there.
#[test]
fn a_definition_shows_its_parameters() {
  let r = Repo::new();
  r.write(
    "defs.cpp",
    "char* dup(const char* s, int n) { return 0; }\nclass K {\n  void m(int x) {}\n};\n",
  );
  let map = ok(r.run(&["map", "defs.cpp"]));
  assert!(map.contains("char* dup(const char* s, int n)"), "{map}");
  assert!(map.contains("void m(int x)"), "{map}");
}

/// Unnamed types nested with two objects at every level are listed once per
/// level, under the first object, not copied under each: a copy per object
/// doubles the tree with each level. Ten levels tell the two apart (one
/// `leaf` against 1,024) without costing a regressed build much memory.
#[test]
fn nested_unnamed_types_are_not_copied_per_object() {
  let r = Repo::new();
  let depth = 10;
  let mut src = String::from("struct Outer { ");
  for _ in 0..depth {
    src.push_str("struct { ");
  }
  src.push_str("int leaf; ");
  for i in 0..depth {
    src.push_str(&format!("}} a{i}, b{i}; "));
  }
  src.push_str("};\n");
  r.write("deep.hpp", &src);
  let map = ok(r.run(&["map", "deep.hpp"]));
  assert_eq!(map.matches("int leaf").count(), 1, "{:.400}", map);
}

/// An export or visibility macro between `class` and the name made the class
/// parse as a function (#184). The macro is blanked for the parse only, so
/// the class has its members, bases and calls, and `show` prints it as
/// written; text that reads the same in a string or a comment is left as it
/// is, and so is an upper-case name that only looks like a macro.
#[test]
fn an_export_macro_leaves_the_class_whole() {
  let r = Repo::new();
  r.write(
    "api.hpp",
    "#pragma once\n#include \"export.h\"\nvoid helper() {}\n\
     class MYLIB_API Env {\n public:\n  virtual void Schedule();\n  void run() { helper(); }\n};\n\
     class MYLIB_API UMyComponent : public UActorComponent {\n public:\n  void Tick(float dt);\n};\n\
     struct LEVELDB_EXPORT Options final {\n  int size;\n};\n\
     template <typename T>\nclass Q_CORE_EXPORT Q_DECL_DEPRECATED Box {\n  T value;\n};\n\
     class MYLIB_API api::Qualified {\n  void q();\n};\n\
     class FOO final {\n  void run();\n};\n\
     struct STAT { int value; };\nstruct Holder {\n  struct STAT st{};\n  int n;\n};\n\
     void with_default(const char* text = \"class FOO Bar {\") {}\n\
     // class MYLIB_API Commented { void c(); };\n\
     void derive(const char* how = \"class EXPORT_X Thing : public Base\") {}\n\
     const char* raw = R\"x(class MYLIB_API Raw { void r(); };)x\";\n",
  );
  let env = members(&r, "api.hpp", "Env");
  for member in ["Schedule", "run"] {
    assert!(env.iter().any(|(_, n)| n == member), "{member}: {env:?}");
  }
  assert!(members(&r, "api.hpp", "Options")
    .iter()
    .any(|(_, n)| n == "size"));
  assert!(members(&r, "api.hpp", "Box")
    .iter()
    .any(|(_, n)| n == "value"));

  let show = ok(r.run(&["show", "api.hpp", "UMyComponent"]));
  assert!(
    show.contains("class MYLIB_API UMyComponent : public UActorComponent {"),
    "{show}"
  );
  let implementors = ok(r.run(&["implements", "UActorComponent", "."]));
  assert!(implementors.contains("UMyComponent"), "{implementors}");
  let callers = ok(r.run(&["callers", "helper", "."]));
  assert!(callers.contains("api.hpp::Env::run"), "{callers}");
  assert!(members(&r, "api.hpp", "api::Qualified")
    .iter()
    .any(|(_, n)| n == "q"));

  // No macro: `FOO` is the class's own name, and `st` a braced field.
  assert!(members(&r, "api.hpp", "FOO")
    .iter()
    .any(|(_, n)| n == "run"));
  let holder = members(&r, "api.hpp", "Holder");
  assert!(
    holder.iter().any(|(k, n)| n == "st" && k == "field"),
    "{holder:?}"
  );
  // The parse reads strings and comments as written.
  let map = ok(r.run(&["map", "api.hpp"]));
  assert!(
    map.contains("void with_default(const char* text = \"class FOO Bar {\")"),
    "{map}"
  );
  assert!(!map.contains("Commented") && !map.contains("Raw"), "{map}");
  assert!(
    map.contains("void derive(const char* how = \"class EXPORT_X Thing : public Base\")"),
    "{map}"
  );
}

/// A parameter with a default and a variadic one are parameters too; only
/// plain ones reached the signature.
#[test]
fn defaulted_and_variadic_parameters_reach_the_signature() {
  let r = Repo::new();
  r.write(
    "p.cpp",
    "void plain(const char* text = \"hello\") {}\nvoid log(const char* fmt, ...) {}\n\
     template <typename... Args> void fwd(Args... args) {}\n\
     class K { public: void m(int n = 3); };\n",
  );
  let map = ok(r.run(&["map", "p.cpp"]));
  for sig in [
    "void plain(const char* text = \"hello\")",
    "void log(const char* fmt, ...)",
    "void fwd(Args... args)",
    "void m(int n = 3)",
  ] {
    assert!(map.contains(sig), "{sig}: {map}");
  }
}

/// A class body with only inline methods, an access label, a constructor's
/// initializer list or a digit separator is still a class body; a braced
/// initializer with calls in it is still a field.
#[test]
fn an_export_macro_before_inline_only_bodies_is_blanked() {
  let r = Repo::new();
  r.write(
    "inl.hpp",
    "void helper() {}\nclass API Worker { public: void run() {} };\n\
     class API Inline { void go() { helper(); } };\n\
     class API Pair { void set(int a, int b) { } };\n\
     class API Config {\n  int n = 1'000;\n};\n\
     class API Ctor { Ctor() : x(1) {} int x; };\n\
     struct STAT { int v; };\nstruct Holder { struct STAT u{ make(1, 2), 3 }; };\n\
     char c = 'a';\nclass API After { void z(); };\n",
  );
  for (class, member) in [
    ("Worker", "run"),
    ("Inline", "go"),
    ("Pair", "set"),
    ("Config", "n"),
    ("Ctor", "x"),
    ("After", "z"),
  ] {
    let members = members(&r, "inl.hpp", class);
    assert!(
      members.iter().any(|(_, n)| n == member),
      "{class}.{member}: {members:?}"
    );
  }
  let holder = members(&r, "inl.hpp", "Holder");
  assert!(
    holder.iter().any(|(k, n)| n == "u" && k == "field"),
    "{holder:?}"
  );
}

/// A macro on a line of its own before a namespace made a function of it, with
/// every class and function in its body (#361).
#[test]
fn a_macro_line_hides_no_declaration() {
  let r = Repo::new();
  r.write(
    "lock.hpp",
    "namespace absl {\nABSL_NAMESPACE_BEGIN\n// Locks.\nnamespace base {\n\n\
     class Lock {\n  Q_OBJECT\n public:\n  API_COLD  // rare\n\
     \n  void Get() { Acquire(); }\n};\n\
     #ifdef X\nABSL_NOINLINE\n#endif\ninline void Acquire() {}\n\n}\nABSL_NAMESPACE_END\n}\n",
  );
  let map = ok(r.run(&["map", "lock.hpp"]));
  assert!(
    map.contains(
      "\nnamespace absl\n    namespace base\n        class Lock  L6-12\n            void Get()  L11\n"
    ),
    "{map}"
  );
  assert!(map.contains("        void Acquire()  L16"), "{map}");
  assert!(!map.contains("parse error"), "{map}");
  let callers = ok(r.run(&["callers", "Acquire", "."]));
  assert!(
    callers.contains("lock.hpp::absl::base::Lock::Get"),
    "{callers}"
  );
}

/// A word in capitals on a line of its own can be a type.
#[test]
fn a_type_on_a_line_of_its_own_stays() {
  let r = Repo::new();
  r.write(
    "start.c",
    "BOOL\nWINAPI\nStart(HANDLE h)\n{\n  return run(h);\n}\nstruct S {\n  UINT\n    size;\n};\n",
  );
  let map = ok(r.run(&["map", "start.c"]));
  for entry in ["BOOL WINAPI Start(HANDLE h)  L1-6", "UINT size"] {
    assert!(map.contains(entry), "{entry}: {map}");
  }
}

const ANNOTATED: &str = "\
class API Cache {
 public:
  Cache() LOCKS(mu_) : size_(0) { made(); }
  ~Cache() LOCKS(mu_);
  void Lock() LOCK_FUNCTION(mu_) { held(); }
  int Get() const SHARED(mu_) NOTHROW { return got(); }
  virtual int Put(const Key& key) SHARED(mu_) = 0;
  char* name() LIFETIME_BOUND;
 private:
  int size_ GUARDED_BY(mu_) = 0;
  T* const ptr_ PT_GUARDED_BY(mu_);
  std::vector<int> items_ GUARDED_BY(mu_);
  static const int MAX = 5;
  int RED;
};
static Cache* Next(Cache* c)
    REQUIRES(c->mu) {
  return step(c);
}
";

/// A macro behind a member or a function took its place, and its body (#358).
#[test]
fn an_annotation_hides_nothing() {
  let r = Repo::new();
  r.write("cache.hpp", ANNOTATED);
  let members = members(&r, "cache.hpp", "Cache");
  let names: Vec<&str> = members.iter().map(|(_, name)| name.as_str()).collect();
  assert_eq!(
    names.join(" "),
    "Cache ~Cache Lock Get Put name size_ ptr_ items_ MAX RED"
  );
  let map = ok(r.run(&["map", "cache.hpp"]));
  for entry in [
    "    int Get() const  L6",
    "    int size_  L10",
    "Cache* Next(Cache* c)  L16-19",
  ] {
    assert!(map.contains(entry), "{entry}: {map}");
  }
  assert!(!map.contains("parse error"), "{map}");
  for (caller, called) in [
    ("Cache.Cache", "made"),
    ("Cache.Lock", "held"),
    ("Cache.Get", "got"),
    ("Next", "step"),
  ] {
    let callees = ok(r.run(&["callees", caller, "."]));
    assert!(callees.contains(called), "{caller}: {callees}");
  }
  // The file itself is shown, macros and all.
  let show = ok(r.run(&["show", "cache.hpp", "size_"]));
  assert!(show.contains("int size_ GUARDED_BY(mu_) = 0;"), "{show}");
}

/// A macro before a constructor with an initializer list made a function of the whole
/// class (#363).
#[test]
fn a_macro_before_a_constructor_keeps_the_class() {
  let r = Repo::new();
  r.write(
    "env.hpp",
    "class Env {\n public:\n  API Env(int n) : n_(n), m_(0) { start(); }\n  int size() const;\n  int n_;\n  int m_;\n};\n\
     void start() {}\n\
     template <class T>\nstruct Spec<T,\n            char> : Env {\n  int width();\n};\n",
  );
  let names: Vec<_> = members(&r, "env.hpp", "Env")
    .into_iter()
    .map(|(_, name)| name)
    .collect();
  assert_eq!(names, ["Env", "size", "n_", "m_"]);
  let callers = ok(r.run(&["callers", "start", "."]));
  assert!(callers.contains("env.hpp::Env::Env"), "{callers}");
  // A name over two lines is printed on one.
  let map = ok(r.run(&["map", "env.hpp"]));
  assert!(map.contains("struct Spec<T, char> : Env  L10-13"), "{map}");
}

/// Where the parser still loses its way in a class, here behind a macro in lowercase, it
/// gives the class as the type of a function. The class is listed by itself (#363).
#[test]
fn a_class_that_reads_as_the_type_of_a_function_is_listed() {
  let r = Repo::new();
  r.write(
    "env.hpp",
    "class Env {\n public:\n  void open() { start(); }\n  api Env(int n) : n_(n), m_(0) { start(); }\n  int size() const { return n_; }\n};\n\
     void start() {}\n",
  );
  let map = ok(r.run(&["map", "env.hpp"]));
  assert!(
    map.contains("class Env  L1-4\n    void open()  L3\n"),
    "{map}"
  );
  assert!(map.contains("size() const  L5\n"), "{map}");
  let callers = ok(r.run(&["callers", "start", "."]));
  assert!(callers.contains("env.hpp::Env::open"), "{callers}");
}

/// Nor does one that is a statement, or what is left of it.
#[test]
fn a_macro_statement_hides_no_empty_function() {
  let r = Repo::new();
  r.write(
    "reg.cpp",
    "namespace shop {\nint f() {}\nREGISTER(Foo);\n}\nint g() {}\nREGISTER(Foo);\nint h() { return 1; }\n",
  );
  let map = ok(r.run(&["map", "reg.cpp"]));
  for entry in ["    int f()  L2", "int g()  L5", "int h()  L7"] {
    assert!(map.lines().any(|line| line == entry), "{entry}: {map}");
  }
}

/// Nor does one that is all a struct holds.
#[test]
fn a_struct_of_macros_is_listed() {
  let text = "struct stream {\n  HANDLE_FIELDS\n  STREAM_FIELDS\n};\n\n\
     int stop(struct stream* s);\n\nstruct handle {\n  HANDLE_FIELDS\n};\nint size(int a);\n";
  for file in ["uv.h", "uv.hpp"] {
    let r = Repo::new();
    r.write(file, text);
    let map = ok(r.run(&["map", file]));
    for entry in ["struct stream  L1-4", "struct handle  L8-10"] {
      assert!(map.lines().any(|line| line == entry), "{entry}: {map}");
    }
    assert!(!map.contains("parse error"), "{map}");
  }
}

/// The parser ends a macro at a comment, and read its other lines as code (#373).
#[test]
fn a_comment_in_a_macro_hides_nothing() {
  let r = Repo::new();
  r.write(
    "shop.cpp",
    "#define CHECK_IN_CHILD(call) \\\n  do { \\\n    if (call < 0) { \\\n      \\\n     /* Nothing left \\\n         to do. */ \\\n      _exit(1); \\\n    } \\\n  } while (0)\n\n\\\n     namespace shop {\n\nint run(int n) { return n; }\n\n}\n",
  );
  let map = ok(r.run(&["map", "shop.cpp"]));
  assert!(map.contains("namespace shop\n    int run(int n)"), "{map}");
  assert!(!map.contains("parse error"), "{map}");
}

/// In C++ a `;` behind an empty body makes a variable of the function (#372).
#[test]
fn an_empty_function_with_a_stray_end_is_listed() {
  let r = Repo::new();
  r.write(
    "env.cpp",
    "void reset() {};\nvoid Env::stop() const {};\nvoid (*hook)() {};\nauto f = []() {};\n",
  );
  let map = ok(r.run(&["map", "env.cpp"]));
  for entry in ["void reset()  L1", "void Env::stop() const  L2"] {
    assert!(map.lines().any(|line| line == entry), "{entry}: {map}");
  }
  assert!(!map.contains("hook") && !map.contains("  L4"), "{map}");
}

/// A name in capitals is a function's own where the parentheses behind it hold
/// parameters, and no macro's.
#[test]
fn a_function_named_in_capitals_is_listed() {
  let r = Repo::new();
  r.write(
    "max.hpp",
    "template <typename T>\nT MAX(T a, T b) { return a; }\n\
     static __inline__ uint32_t ROTL32(uint32_t x, int r) { return x; }\n\
     int use() { return MAX(1, 2); }\n\
     BOOL\n__stdcall\nhandler(int n) { return MAX(n, 1); }\n\
     struct Foo MAKE(int a) { if (a) MAX(a, 1); return {a}; }\n\
     extern \"C\" void RUN_IT(int a) { if (a) MAX(a, 1); }\n",
  );
  r.write(
    "pair.c",
    "struct pair { int a, b; } *make(void) { return 0; }\n",
  );
  let map = ok(r.run(&["map", "."]));
  for entry in [
    "T MAX(T a, T b)  L2",
    "uint32_t ROTL32(uint32_t x, int r)  L3",
    "BOOL handler(int n)  L5-7",
    "struct pair { int a, b; }* make(void)  L1",
  ] {
    assert!(map.contains(entry), "{entry}: {map}");
  }
  let callers = ok(r.run(&["callers", "MAX", "."]));
  for caller in [
    "max.hpp::use",
    "max.hpp::handler",
    "max.hpp::MAKE",
    "max.hpp::RUN_IT",
  ] {
    assert!(callers.contains(&format!("{caller}  (Exact)")), "{callers}");
  }
}

/// A brace in each branch of an `#if` and one for both at the end: the parser gives
/// up there, and what follows was lost (#362).
#[test]
fn what_follows_an_unreadable_construct_is_kept() {
  let r = Repo::new();
  r.write(
    "split.c",
    "int first(void) { return 1; }\n#if FAST\nint run(int n) {\n#else\nint run(long n) {\n#endif\n  \
     return step(n);\n}\nint step(int n) { return n; }\nstruct Later { int x; };\n\
     int later(int n) { return n; }\n",
  );
  let map = ok(r.run(&["map", "split.c"]));
  for entry in [
    "int first(void)  L1",
    "int run(long n)  L5-8",
    "int step(int n)  L9",
    "struct Later  L10",
    "int later(int n)  L11",
  ] {
    assert!(map.contains(entry), "{entry}: {map}");
  }
  let callers = ok(r.run(&["callers", "step", "."]));
  assert!(callers.contains("split.c::run"), "{callers}");
  // A class that is never closed has all that follows as its members.
  r.write(
    "open.hpp",
    "class Open {\n public:\n  int f() {\n    int x = 1;\n};\nclass Later {\n public:\n  \
     int ok() { return 1; }\n};\nint later(int x) { return x; }\n",
  );
  let map = ok(r.run(&["map", "open.hpp"]));
  for entry in [
    "class Later  L6-9",
    "    int ok()  L8",
    "int later(int x)  L10",
  ] {
    assert!(map.contains(entry), "{entry}: {map}");
  }
}

/// No function stands in another one, so a `{` too many ends with the next (#362).
#[test]
fn a_body_that_is_never_closed_holds_no_function() {
  let r = Repo::new();
  r.write(
    "timer.c",
    "\
int poll(int n)
{
  for_each(i) {
    work(i);
  }
  if (n) {
    work(n);
  return n;
}

/* Starts it. */
static int start(void)
{
  return work(2);
}

#ifdef SLOW
int stop(void) { return work(3); }
#endif

struct timer { int at; };
int work(int n) { return n; }
",
  );
  let map = ok(r.run(&["map", "timer.c"]));
  for entry in [
    "int poll(int n)  L1-9",
    "int start(void)  L12-15",
    "int stop(void)  L18",
    "struct timer  L21",
    "int work(int n)  L22",
  ] {
    assert!(map.lines().any(|line| line == entry), "{entry}: {map}");
  }
  assert!(!map.contains("for_each"), "{map}");
  let callers = ok(r.run(&["callers", "work", "."]));
  for (line, caller) in [("4, 7", "poll"), ("14", "start"), ("18", "stop")] {
    let row = format!("timer.c:{line} ");
    let row = callers.lines().find(|l| l.starts_with(&row));
    let is_its = row.is_some_and(|row| row.contains(&format!("timer.c::{caller} ")));
    assert!(is_its, "{line}: {callers}");
  }
  // A constructor has no type.
  r.write(
    "env.cpp",
    "void poll(int n) {\n  if (n) {\n  return;\n}\nEnv::Env(int n) : n_(n) { work(n); }\n",
  );
  let map = ok(r.run(&["map", "env.cpp"]));
  assert!(
    map.contains("void poll(int n)  L1-4\n") && map.contains("Env::Env(int n)  L5"),
    "{map}"
  );
  // An `else` behind an `#endif` reads as the type of a function `if`.
  r.write(
    "else.c",
    "int pick(int n)\n{\n#ifdef FAST\n  if (n > 1) {\n    work(1);\n  }\n#endif\n  else if (n) {\n    \
     work(2);\n  }\n#ifdef SLOW\n  if (n > 2) {\n  }\n#endif\n  else for_each_item(a, n) {\n    \
     work(3);\n  }\n  return last(n);\n}\nint last(int n) { return n; }\n",
  );
  let map = ok(r.run(&["map", "else.c"]));
  assert!(map.contains("int pick(int n)  L1-19"), "{map}");
  assert!(!map.contains("if(") && !map.contains("for_each"), "{map}");
  let callers = ok(r.run(&["callers", "last", "."]));
  assert!(callers.contains("else.c:18 "), "{callers}");
  // A function of a macro's type can take any number of arguments.
  r.write(
    "log.c",
    "int first(void)\n{\n  if (1) {\n  return 1;\n}\n\nPyAPI_FUNC(int) write_log(const char *text, ...)\n{\n  \
     return flush();\n}\nint flush(void) { return 0; }\n",
  );
  let map = ok(r.run(&["map", "log.c"]));
  assert!(
    map.contains("write_log(const char *text, ...)  L7-10"),
    "{map}"
  );
  // `for_each(i)` and the line behind it read as a function up to the next `{`.
  r.write(
    "sum.c",
    "int sum(void)\n{\n  for_each(i)\n    n += get(i).at;\n  over = (n > max);\n}\n\nint get(int i)\n{\n  \
     return i;\n}\n",
  );
  let map = ok(r.run(&["map", "sum.c"]));
  assert!(map.contains("int sum(void)  L1-"), "{map}");
  assert!(!map.contains("for_each"), "{map}");
  // GNU C has them, and a file without an error stays as it is.
  r.write(
    "gnu.c",
    "int outer(int a)\n{\n  int inner(int b) { return b; }\n  return inner(a);\n}\n",
  );
  let map = ok(r.run(&["map", "gnu.c"]));
  assert!(map.contains("int outer(int a)  L1-5"), "{map}");
  assert!(!map.contains("inner"), "{map}");
}

/// Behind a class that is never closed, `Env::open` reads as a field `Env`.
#[test]
fn a_method_behind_an_open_class_has_its_name() {
  let r = Repo::new();
  r.write(
    "env.cpp",
    "class Env {\n#if X\n  void f() {\n#else\n  void g() {\n#endif\n  }\n};\n\
     void Env::open(int n) { work(n); }\nEnv* Env::get() { return 0; }\nint work(int n) { return n; }\n\
     std::function<void(int)> Env::handler() { work(1); }\n",
  );
  let map = ok(r.run(&["map", "env.cpp"]));
  for entry in ["void Env::open(int n)  L9", "Env* Env::get()  L10"] {
    assert!(map.lines().any(|line| line == entry), "{entry}: {map}");
  }
  let callers = ok(r.run(&["callers", "work", "."]));
  for name in ["::open ", "::handler "] {
    assert!(callers.contains(name), "{name}: {callers}");
  }
}

/// Behind such a class `namespace inner { … }` reads as a function of the type `namespace`,
/// and as a member of the class where a `}` too many closes it.
#[test]
fn a_namespace_behind_an_open_class_is_one() {
  let r = Repo::new();
  for end in ["", "};\n"] {
    r.write(
      "open.hpp",
      &format!(
        "class Open {{\n public:\n  void run() {{\n    if (a) {{\n  }}\n}};\nnamespace inner {{\n\
         int last(int n);\nstruct Late {{ int n; }};\nint last(int n) {{ return n; }}\n}}\n{end}"
      ),
    );
    let map = ok(r.run(&["map", "open.hpp"]));
    for entry in [
      "namespace inner\n",
      "struct Late  L9",
      "int last(int n)  L10",
    ] {
      assert!(map.contains(entry), "{entry}: {map}");
    }
    assert!(!map.contains("int last(int n)  L8"), "{map}");
  }
  // An unnamed one is its file's alone.
  r.write(
    "own.cpp",
    "class Open {\n public:\n  void run() {\n    if (a) {\n  }\n};\nnamespace {\n\
     int last(int n) { return n; }\n}\n",
  );
  let map = ok(r.run(&["map", "own.cpp"]));
  assert!(map.contains("namespace ?\n"), "{map}");
  let map = ok(r.run(&["map", "own.cpp", "--no-private"]));
  assert!(!map.contains("last"), "{map}");
}

/// A macro's call with a block reads as a function in a function.
#[test]
fn the_calls_in_a_macros_block_belong_to_the_function() {
  let heads = [
    "for_each(i)",
    "for_each_entry(a, b)",
    "foreach (const QString &s, list)",
    "BOOST_FOREACH(int x, list)",
    "SECTION(\"opens\")",
    "for_each(i)\n  if (i)",
    "for_each(i)\n  for_each(k)",
  ];
  let text: String = (heads.iter().enumerate())
    .map(|(n, head)| format!("void f{n}(void) {{\n  {head} {{\n    work({n});\n  }}\n}}\n"))
    .collect();
  for file in ["a.c", "b.cpp"] {
    let r = Repo::new();
    r.write(file, &format!("{text}int work(int n) {{ return n; }}\n"));
    let callers = ok(r.run(&["callers", "work", "."]));
    for (n, head) in heads.iter().enumerate() {
      let before = text.split(&format!("work({n});")).next().unwrap();
      let line = before.lines().count();
      let row = callers
        .lines()
        .find(|l| l.starts_with(&format!("{file}:{line} ")));
      let is_its = row.is_some_and(|row| row.contains(&format!("::f{n} ")));
      assert!(is_its, "{file}: {head}: {callers}");
    }
  }
}

/// A member template of a class template is defined behind two lists (#359).
#[test]
fn a_definition_behind_two_template_lists_is_read() {
  let r = Repo::new();
  r.write(
    "box.hpp",
    "template <class T>\nstruct Box {\n  template <class U>\n  void put(U value);\n};\n\
     template <class T>\ntemplate <class U>\nvoid Box<T>::put(U value) {\n  stored();\n}\n\
     void stored() {}\n\
     template <class T>\ntemplate <class U>\nstruct Box<T>::Inner {\n  U value;\n};\n",
  );
  let map = ok(r.run(&["map", "box.hpp"]));
  for entry in [
    "void Box<T>::put(U value)  L8-10",
    "struct Box<T>::Inner  L14-16",
  ] {
    assert!(map.contains(entry), "{entry}: {map}");
  }
  let callers = ok(r.run(&["callers", "stored", "."]));
  assert!(callers.contains("box.hpp::put"), "{callers}");
  // `CATCH` leaves the parser with a brace too many, in an error behind the class.
  r.write(
    "catch.hpp",
    "template <class T>\nstruct Held {\n  void run() {\n    TRY { step(); }\n    \
     CATCH(const Error &) { stop(); }\n  }\n};\n",
  );
  let map = ok(r.run(&["map", "catch.hpp"]));
  assert!(map.contains("struct Held  L2-6"), "{map}");
}

/// A function that a class defines as its friend belongs to the namespace around it
/// (#370).
#[test]
fn a_friend_function_is_listed() {
  let r = Repo::new();
  r.write(
    "money.hpp",
    "namespace bank {\nvoid swap(Money &a, Money &b);\nstruct Money {\n  int cents;\n  \
     friend bool operator==(const Money &a, const Money &b) { return same(a, b); }\n  \
     template <class H>\n  friend H hash(H h, const Money &m) { return mix(h, m.cents); }\n  \
     class Part {\n    friend void swap(Money &a, Money &b) { same(a, b); }\n  };\n  \
     friend class Bank;\n  friend void audit(Money &m);\n#if 0\n  \
     friend void off(Money &m) { same(m, m); }\n#endif\n};\n\
     inline bool same(const Money &a, const Money &b) { return a.cents == b.cents; }\n}\n",
  );
  r.write(
    "use.cpp",
    "#include \"money.hpp\"\nvoid use(bank::Money a, bank::Money b) { swap(a, b); }\n",
  );
  let map = ok(r.run(&["map", "money.hpp"]));
  for entry in [
    "    bool operator==(const Money &a, const Money &b)  L5",
    "    H hash(H h, const Money &m)  L6-7",
    "    void swap(Money &a, Money &b)  L9",
  ] {
    assert!(map.lines().any(|line| line == entry), "{entry}: {map}");
  }
  for other in ["audit", "  L2", "off"] {
    assert!(!map.contains(other), "{other}: {map}");
  }
  let callers = ok(r.run(&["callers", "same", "."]));
  for caller in ["money.hpp::bank::operator==", "money.hpp::bank::swap"] {
    assert!(callers.contains(&format!("{caller}  (Exact)")), "{callers}");
  }
  let callers = ok(r.run(&["callers", "swap", "."]));
  assert!(callers.contains("use.cpp::use  (Exact)"), "{callers}");
  // One that is declared `static` before is its file's alone.
  r.write(
    "own.cpp",
    "static void settle(int n);\nstruct Own {\n  friend void settle(int n) { same(n, n); }\n};\n",
  );
  r.write("other.cpp", "void other() { settle(1); }\n");
  let callers = ok(r.run(&["callers", "settle", "."]));
  assert!(!callers.contains("other.cpp"), "{callers}");
}
