//! A C or C++ function declared without a body at file or namespace scope is
//! outlined, as most of a header's API is such prototypes (#217). Its callers are
//! those of the definition.

mod common;

use common::{stderr, stdout, Repo};

fn ok(r: &Repo, args: &[&str]) -> String {
  let out = r.run(args);
  assert!(out.status.success(), "{args:?}: {}", stderr(&out));
  stdout(&out)
}

const HEADER: &str = "\
class Fwd;
int add(int a, int b);
extern \"C\" int c_add(int a, int b);
extern \"C\" { void c_one(void); void c_two(void); }
namespace geo {
double area(double r), edge(double r);
template <typename T>
T *make(T value);
}
class K { int x; };
int (*handler)(int);
REGISTER(add);
extern int counter;
void __stdcall hooked(int n);
";

#[test]
fn a_header_lists_its_functions() {
  let r = Repo::new();
  r.write("api.hpp", HEADER);
  let map = ok(&r, &["map", "api.hpp"]);
  for entry in [
    "int add(int a, int b)  L2",
    "int c_add(int a, int b)  L3",
    "void c_one(void)",
    "void c_two(void)",
    "    double area(double r)  L6",
    "    double edge(double r)  L6",
    "    T* make(T value)  L7-8",
    "void hooked(int n)  L14",
  ] {
    assert!(map.contains(entry), "{entry}: {map}");
  }
  for other in ["handler", "REGISTER", "counter"] {
    assert!(!map.contains(other), "{other}: {map}");
  }
  let show = ok(&r, &["show", "api.hpp", "geo.area"]);
  assert!(
    show.contains("double area(double r), edge(double r);"),
    "{show}"
  );
}

#[test]
fn a_definition_has_the_callers() {
  let r = Repo::new();
  r.write("api.hpp", "int add(int a, int b);\n");
  r.write(
    "api.cpp",
    "#include \"api.hpp\"\nint add(int a, int b) { return a + b; }\n",
  );
  r.write(
    "main.cpp",
    "#include \"api.hpp\"\nint main() { return add(1, 2); }\n",
  );
  let callers = ok(&r, &["callers", "add", "."]);
  assert!(callers.starts_with("# 1 caller(s) for 'add':"), "{callers}");
  assert!(callers.contains("main.cpp::main  (Exact)"), "{callers}");
}

#[test]
fn a_file_that_defines_the_function_lists_it_once() {
  let r = Repo::new();
  r.write(
    "a.c",
    "static int helper(int);\nint other(int);\nint run(void) { return helper(1); }\n\
     static int helper(int x) { return x; }\n",
  );
  let map = ok(&r, &["map", "a.c"]);
  assert_eq!(map.matches("helper(").count(), 1, "{map}");
  assert!(map.contains("int other(int)"), "{map}");
  // C++ tells two overloads apart.
  r.write(
    "a.cpp",
    "namespace n { int f(int); int f(double); }\nint n::f(int x) { return x; }\n",
  );
  let map = ok(&r, &["map", "a.cpp"]);
  assert!(map.contains("int f(double)"), "{map}");
  assert!(!map.contains("    int f(int)"), "{map}");
}

/// Real headers put macros before and behind a function.
/// A macro in capitals is blanked before the parse. Any other one is taken for the
/// type, and the type for a part of the name.
#[test]
fn a_macro_beside_a_function_hides_nothing() {
  let r = Repo::new();
  let text = "my_export Status Open(const char *name);\n\
     my_export Cardinality AtLeast(int n);\n\
     my_export int (lua_next) (lua_State *L);\n\
     void C_SYMBOL(Yield)(int n);\n\
     char *copy(const char *s) __THROW;\n\
     int found(int key) [[nodiscard]];\n\
     my_export cache_t* cache_new(size_t size);\n\
     my_export const db::Cache *cache_of(int n);\n\
     void warnf(const char *fmt, ...) PRINTF(1, 2);\n\
     int load(int flags) WARN_UNUSED;\n\
     my_export int answer(void) { return 42; }\n\
     int early [[nodiscard]] (int key);\n\
     struct Unknown { STDMETHOD_(ULONG, Release)(int n) const = 0; };\n";
  r.write("low.hpp", text);
  r.write("api.hpp", &text.replace("my_export", "API_EXPORT"));
  let low = ok(&r, &["map", "low.hpp"]);
  let map = ok(&r, &["map", "api.hpp"]);
  for entry in [
    "my_export Status Open(const char *name)  L1",
    "my_export Cardinality AtLeast(int n)  L2",
    "my_export int lua_next(lua_State *L)  L3",
    "void C_SYMBOL(Yield)(int n)  L4",
    "char* copy(const char *s)  L5",
    "int found(int key)  L6",
    "my_export cache_t* cache_new(size_t size)  L7",
    "my_export const db::Cache* cache_of(int n)  L8",
    "void warnf(const char *fmt, ...)  L9",
    "int load(int flags)  L10",
    "my_export int answer(void)  L11",
    "int early(int key)  L12",
    "    STDMETHOD_(ULONG, Release)(int n) const  L13",
  ] {
    assert!(low.lines().any(|line| line == entry), "{entry}: {low}");
    let blanked = entry.replace("my_export ", "");
    assert!(map.lines().any(|line| line == blanked), "{blanked}: {map}");
  }
  for name in [
    "Open",
    "AtLeast",
    "lua_next",
    "Yield",
    "copy",
    "cache_new",
    "cache_of",
    "early",
  ] {
    let show = ok(&r, &["show", "low.hpp", name]);
    assert!(show.contains(&format!(" {name} (function)")), "{show}");
  }
  let show = ok(&r, &["show", "low.hpp", "Release"]);
  assert!(show.contains("Unknown.Release (method)"), "{show}");
}

/// What reads like a function and is none.
#[test]
fn an_object_and_a_macro_call_are_no_functions() {
  let r = Repo::new();
  r.write(
    "a.cpp",
    "std::mutex lock(other);\nRegistrar object(a, b);\n\
     std::vector<int> made(std::begin(a), std::end(a));\n\
     std::vector<int> built(a, /* to */ b);\n\
     static int count GUARDED_BY(lock);\n\
     bool E::All() const\n  LOCKS(lock) {\n  return true;\n}\n",
  );
  let text =
    "struct Node {\n  int a;\n} __aligned(8);\nstruct Last {\n  int a;\n} __aligned(SIZE);\n";
  r.write("node.c", text);
  r.write("node.h", text);
  for file in ["a.cpp", "node.c", "node.h"] {
    let map = ok(&r, &["map", file, "--json"]);
    assert!(!map.contains("prototype"), "{map}");
  }
  // No object is `void`, an operator or a template, and none has a type's
  // parameters, or something behind them.
  let functions = [
    "void check(T)",
    "bool operator==(Foo, Foo)",
    "int plain(int)",
    "int named(Foo foo)",
    "int pointed(Foo *)",
    "int boxed(Box<Foo>)",
    "int quiet(Foo) noexcept",
    "T made(T)",
  ];
  let text = functions
    .join(";\n")
    .replace("T made", "template <class T> T made")
    + ";\n";
  r.write("b.cpp", &text);
  // A header is where such a function stands, and hardly an object.
  r.write(
    "c.hpp",
    "std::string to_string(Color);\nvoid INIT(Color);\nint F(Color);\nunsigned int MAX(Color);\nAPI DECLARE_MUTEX(lock);\n",
  );
  let map = ok(&r, &["map", "."]);
  let header = [
    "std::string to_string(Color)",
    "void INIT(Color)",
    "int F(Color)",
    "unsigned int MAX(Color)",
  ];
  for entry in functions.iter().chain(&header) {
    assert!(map.contains(entry), "{entry}: {map}");
  }
  assert!(!map.contains("DECLARE_MUTEX"), "{map}");
}

/// An `#if` between a function and its `;` or its body cuts it off there.
#[test]
fn a_function_with_a_conditional_behind_it_is_listed() {
  let r = Repo::new();
  r.write(
    "log.h",
    "void Log(const char *format, ...)\n#ifdef __GNUC__\n  \
     __attribute__((format(printf, 1, 2)))\n#endif\n  ;\n",
  );
  r.write(
    "main.c",
    "#ifdef WIDE\nint wmain(int argc, wchar_t *argv[])\n#else\n\
     int main(int argc, char *argv[])\n#endif\n{\n  return 0;\n}\n",
  );
  let map = ok(&r, &["map", "."]);
  for entry in [
    "void Log(const char *format, ...)  L1",
    "int wmain(int argc, wchar_t *argv[])  L2",
    "int main(int argc, char *argv[])  L4",
  ] {
    assert!(map.lines().any(|line| line == entry), "{entry}: {map}");
  }
}

#[test]
fn a_definition_takes_its_own_prototype_only() {
  let r = Repo::new();
  r.write(
    "a.cpp",
    "extern \"C\" int once(int x);\nextern \"C\" int once(int x) { return x; }\n\
     void *operator new(size_t n);\nvoid *operator new(size_t n) { return get(n); }\n\
     int value(int /* units */ x, int & /* out */ y);\nint value(int x, int &y) { return x; }\n\
     namespace n { int f(int), f(double); }\nint n::f(int x) { return x; }\n",
  );
  let map = ok(&r, &["map", "a.cpp"]);
  assert_eq!(map.matches("once(").count(), 1, "{map}");
  assert_eq!(map.matches("operator new(").count(), 1, "{map}");
  assert_eq!(map.matches("value(").count(), 1, "{map}");
  // Behind a macro that reads as the type, or as a function of its own.
  r.write(
    "c.cpp",
    "my_api std::string at_least(int n);\nstd::string at_least(int n) { return {}; }\n\
     void C_SYMBOL(next)(int n);\nvoid C_SYMBOL(next)(int n) {}\n",
  );
  let behind = ok(&r, &["map", "c.cpp"]);
  assert_eq!(behind.matches("at_least(").count(), 1, "{behind}");
  assert_eq!(behind.matches("next").count(), 1, "{behind}");
  assert!(map.contains("    int f(double)"), "{map}");
  assert!(!map.contains("    int f(int)"), "{map}");
  // Never built together.
  r.write(
    "b.c",
    "#ifdef FAST\nstatic int helper(int x) { return x; }\n#else\nint helper(int x);\n#endif\n",
  );
  let map = ok(&r, &["map", "b.c"]);
  assert_eq!(map.matches("helper(").count(), 2, "{map}");
}

#[test]
fn a_static_prototype_is_private_in_its_file() {
  let r = Repo::new();
  // The second one of a `static` function is `static` too.
  let text = "static int inner(int);\nint inner(int);\nint outer(int);\n";
  r.write("a.c", text);
  r.write("a.h", text);
  let map = ok(&r, &["map", "a.c", "--no-private"]);
  assert!(
    map.contains("outer(int)") && !map.contains("inner"),
    "{map}"
  );
  // Every file that includes the header can call it.
  let map = ok(&r, &["map", "a.h", "--no-private"]);
  assert!(map.contains("inner(int)"), "{map}");
}

/// The definition is what `log`, `context` and `review` are asked about.
#[test]
fn a_prototype_stands_back_behind_the_definition() {
  let r = Repo::new();
  r.write("api.h", "int add(int a, int b);\nvoid gone(void);\n");
  r.write(
    "api.c",
    "int add(int a, int b) { return a + b; }\nvoid gone(void) {}\n",
  );
  r.write("main.c", "int main(void) { gone(); return add(1, 2); }\n");
  r.commit("first");
  let log = ok(&r, &["log", "add"]);
  assert!(log.contains("function add in api.c"), "{log}");
  let log = ok(&r, &["log", "add", "api.h"]);
  assert!(log.contains("function add in api.h"), "{log}");

  r.write("api.h", "int add(long a, long b);\n");
  r.write("api.c", "int add(long a, long b) { return a + b; }\n");
  let review = ok(&r, &["review"]);
  assert!(review.contains("~ prototype add  api.h:1  sig"), "{review}");
  assert!(review.contains("callers at the head: 1"), "{review}");
  assert!(!review.contains("callers at the head: none"), "{review}");
  assert!(
    review.contains("still called by a name that is gone: 1"),
    "{review}"
  );

  // Of two functions that share a name, each is gone for itself.
  r.write(
    "alpha.hpp",
    "namespace Alpha {\nvoid run();\nint keep();\n}\n",
  );
  r.write(
    "beta.cpp",
    "namespace Beta {\nvoid run() {}\nint stay() { return 1; }\n}\n",
  );
  r.write("use.cpp", "void use() { Alpha::run(); Beta::run(); }\n");
  r.commit("second");
  let out = r.run(&["log", "run"]);
  assert!(
    stderr(&out).contains("2 declarations match"),
    "{}",
    stderr(&out)
  );
  r.write("alpha.hpp", "namespace Alpha {\nint keep();\n}\n");
  r.write(
    "beta.cpp",
    "namespace Beta {\nint stay() { return 1; }\n}\n",
  );
  let review = ok(&r, &["review"]);
  assert!(
    review.contains("still called by a name that is gone: 2"),
    "{review}"
  );
  // One that is defined out of its namespace is no other one.
  r.write(
    "alpha.hpp",
    "namespace Alpha {\nvoid run();\nint keep();\n}\n",
  );
  r.write("alpha.cpp", "void Alpha::run() {}\n");
  r.write("use.cpp", "namespace Alpha {\nvoid use() { run(); }\n}\n");
  r.commit("third");
  let log = ok(&r, &["log", "run"]);
  assert!(log.contains("function run in alpha.cpp"), "{log}");
  // The same where both have another name.
  for (header, body) in [
    ("namespace Alpha {\nint keep();\n}\n", "\n"),
    (
      "namespace Alpha {\nvoid jump();\nint keep();\n}\n",
      "void Alpha::jump() {}\n",
    ),
  ] {
    r.write("alpha.hpp", header);
    r.write("alpha.cpp", body);
    let review = ok(&r, &["review"]);
    assert!(
      review.contains("still called by a name that is gone: 1"),
      "{review}"
    );
  }
  // An overload that the file only declares has a history of its own.
  for value in ["(int)x", "(int)x + 1"] {
    let body = format!("int grade(int);\nint grade(double x) {{ return {value}; }}\n");
    r.write("grade.cpp", &body);
    r.commit(value);
  }
  for _ in 0..8 {
    let log = ok(&r, &["log", "grade"]);
    assert!(log.contains("body"), "{log}");
  }
  // A template is another function than one of its name.
  r.write(
    "send.hpp",
    "template <class T  // the type\n> void send(int n);\ntemplate <int N> void send(int n);\n\
     template <typename U = int> /* k */ void send(int n) {}\nvoid send(int n) {}\n\
     template <Number T> void stop(T n);\ntemplate <Number T = int> void stop(T n) {}\n",
  );
  let map = ok(&r, &["map", "send.hpp"]);
  assert_eq!(map.matches("send(int n)").count(), 3, "{map}");
  assert_eq!(map.matches("stop(T n)").count(), 1, "{map}");
  // Nor is a function outside of `Apart` the one that it declares.
  r.write("apart.hpp", "namespace Apart {\nvoid walk();\n}\n");
  r.write("apart.cpp", "void walk() {}\n");
  r.commit("apart");
  let out = r.run(&["log", "walk"]);
  assert!(
    stderr(&out).contains("2 declarations match"),
    "{}",
    stderr(&out)
  );
  // One that is defined out of the inner namespace alone.
  r.write(
    "alpha.hpp",
    "namespace geo::Alpha {\nvoid run();\nint keep();\n}\n",
  );
  r.write("alpha.cpp", "namespace geo {\nvoid Alpha::run() {}\n}\n");
  r.commit("fourth");
  let log = ok(&r, &["log", "run"]);
  assert!(log.contains("in alpha.cpp"), "{log}");
  r.write("alpha.hpp", "namespace geo::Alpha {\nint keep();\n}\n");
  r.write("alpha.cpp", "\n");
  let review = ok(&r, &["review"]);
  assert!(
    review.contains("still called by a name that is gone: 1"),
    "{review}"
  );

  r.write(
    "near.hpp",
    "void show_it(const char *s);\ninline void show_it(int x) { shown(x); }\n",
  );
  let context = ok(&r, &["context", "show_it", "."]);
  assert!(
    context.contains("inline void show_it(int x) { shown(x); }"),
    "{context}"
  );
  r.write(
    "line.cpp",
    "int level(int a); int level(double x) { return (int)x; }\n",
  );
  let context = ok(&r, &["context", "level", "."]);
  assert!(context.contains("return (int)x;"), "{context}");
}
