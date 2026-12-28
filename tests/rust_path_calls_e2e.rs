//! A Rust call through a module path that starts in the project reaches the
//! function the path names, in the file the module walk finds (#228, #154,
//! #203). `crate::engine::compute()`, `super::util::helper()`,
//! `mycli::run()` and `util::helper()` after `use super::util;` name one
//! module, so the call is `Exact` to the function declared there, whatever
//! other module declares a function of the same name.

mod common;

use common::{stderr, stdout, Repo};

fn callees(r: &Repo, symbol: &str) -> String {
  let out = r.run(&["callees", symbol, ".", "--rebuild"]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  stdout(&out)
}

/// The callee rows of `out` for calls on `line` of `file`, as
/// `target  (Confidence)`. Windows prints the file with `\`.
fn rows(out: &str, file: &str, line: u32) -> Vec<String> {
  let at = format!("{file}:{line} ");
  out
    .replace('\\', "/")
    .lines()
    .filter(|l| l.starts_with(&at))
    .map(|l| l[at.len()..].trim().to_string())
    .collect()
}

/// The #135 layout: `src/a.rs` owns `src/a/`, and `src/util.rs` is a decoy
/// one level up.
fn issue_135(r: &Repo) {
  r.write("Cargo.toml", "[package]\nname = \"x\"\n");
  r.write("src/lib.rs", "mod a;\nmod util;\npub fn top() {}\n");
  r.write("src/util.rs", "pub fn helper() {}\n");
  r.write("src/a.rs", "mod b;\nmod util;\nmod missing;\n");
  r.write("src/a/util.rs", "pub fn helper() {}\n");
  r.write(
    "src/a/b.rs",
    "use super::util;\nuse super::util::helper as h2;\nuse crate::top as t;\n\
     pub fn go() {\n    util::helper();\n    h2();\n    t();\n}\n",
  );
}

#[test]
fn the_135_fixture_reaches_the_module_of_the_folder() {
  let r = Repo::new();
  issue_135(&r);
  let out = callees(&r, "go");
  assert_eq!(
    rows(&out, "src/a/b.rs", 5),
    ["src/a/util.rs::helper  (Exact)"],
    "`util::helper()`:\n{out}"
  );
  assert_eq!(
    rows(&out, "src/a/b.rs", 6),
    ["src/a/util.rs::helper  (Exact)"],
    "`h2()`:\n{out}"
  );
  assert_eq!(
    rows(&out, "src/a/b.rs", 7),
    ["src/lib.rs::top  (Exact)"],
    "`t()`:\n{out}"
  );
}

/// The #228 crate, with a second `compute` in another module.
fn issue_228(r: &Repo) {
  r.write(
    "Cargo.toml",
    "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
  );
  r.write(
    "src/lib.rs",
    "pub mod engine;\npub mod other;\npub mod b;\n\
     pub fn from_lib() -> i32 { crate::engine::compute(0) }\n\
     pub fn from_lib_self() -> i32 { self::engine::compute(4) }\n\
     pub fn from_lib_bare() -> i32 { engine::compute(5) }\n",
  );
  r.write(
    "src/engine.rs",
    "pub fn compute(x: i32) -> i32 { x + 1 }\n\
     pub struct Engine;\nimpl Engine {\n    pub fn new() -> Engine { Engine }\n}\n",
  );
  r.write(
    "src/other.rs",
    "pub fn compute(x: i32) -> i32 { x + 2 }\n\
     pub struct Other;\nimpl Other {\n    pub fn new() -> Other { Other }\n}\n",
  );
  r.write(
    "src/b.rs",
    "use crate::other;\n\
     pub fn from_b() -> i32 { crate::engine::compute(1) }\n\
     pub fn from_b_super() -> i32 { super::engine::compute(2) }\n\
     pub fn from_b_other() -> i32 { other::compute(3) }\n\
     pub fn from_b_method() -> crate::engine::Engine { crate::engine::Engine::new() }\n",
  );
}

#[test]
fn a_crate_or_super_path_with_no_use_reaches_its_file() {
  let r = Repo::new();
  issue_228(&r);
  for (caller, line) in [("from_b", 2), ("from_b_super", 3)] {
    let out = callees(&r, caller);
    assert_eq!(
      rows(&out, "src/b.rs", line),
      ["src/engine.rs::compute  (Exact)"],
      "{caller}:\n{out}"
    );
  }
  let out = callees(&r, "from_b_other");
  assert_eq!(
    rows(&out, "src/b.rs", 4),
    ["src/other.rs::compute  (Exact)"],
    "{out}"
  );
}

#[test]
fn a_path_from_the_crate_root_reaches_its_file() {
  let r = Repo::new();
  issue_228(&r);
  for (caller, line) in [("from_lib", 4), ("from_lib_self", 5), ("from_lib_bare", 6)] {
    let out = callees(&r, caller);
    assert_eq!(
      rows(&out, "src/lib.rs", line),
      ["src/engine.rs::compute  (Exact)"],
      "{caller}:\n{out}"
    );
  }
}

#[test]
fn a_path_through_a_type_reaches_its_method() {
  let r = Repo::new();
  issue_228(&r);
  let out = callees(&r, "from_b_method");
  assert_eq!(
    rows(&out, "src/b.rs", 5),
    ["src/engine.rs::Engine::new  (Exact)"],
    "{out}"
  );
}

#[test]
fn a_path_through_the_package_name_reaches_the_library() {
  let r = Repo::new();
  r.write("Cargo.toml", "[package]\nname = \"my-cli\"\n");
  r.write("src/lib.rs", "pub mod other;\npub fn run() {}\n");
  r.write("src/other.rs", "pub fn run() {}\n");
  r.write(
    "src/main.rs",
    "fn main() {\n    my_cli::run();\n    my_cli::other::run();\n}\n",
  );
  let out = callees(&r, "main");
  assert_eq!(
    rows(&out, "src/main.rs", 2),
    ["src/lib.rs::run  (Exact)"],
    "{out}"
  );
  assert_eq!(
    rows(&out, "src/main.rs", 3),
    ["src/other.rs::run  (Exact)"],
    "{out}"
  );
}

#[test]
fn a_child_module_named_like_the_package_comes_first_in_the_library() {
  // Inside the library, `engine` is the child module `src/engine.rs`
  // before the package's own name; in `src/main.rs`, another crate of the
  // package, it is the library.
  let r = Repo::new();
  r.write("Cargo.toml", "[package]\nname = \"engine\"\n");
  r.write(
    "src/lib.rs",
    "pub mod engine;\nuse engine::run as r;\npub fn run() {}\n\
     pub fn go() {\n    engine::run();\n    r();\n}\n",
  );
  r.write("src/engine.rs", "pub fn run() {}\n");
  r.write("src/main.rs", "fn main() {\n    engine::run();\n}\n");
  let out = callees(&r, "go");
  assert_eq!(
    rows(&out, "src/lib.rs", 5),
    ["src/engine.rs::run  (Exact)"],
    "`engine::run()`:\n{out}"
  );
  assert_eq!(
    rows(&out, "src/lib.rs", 6),
    ["src/engine.rs::run  (Exact)"],
    "`r()`:\n{out}"
  );
  let out = callees(&r, "main");
  assert_eq!(
    rows(&out, "src/main.rs", 2),
    ["src/lib.rs::run  (Exact)"],
    "{out}"
  );
}

#[test]
fn super_super_climbs_two_modules() {
  let r = Repo::new();
  r.write("Cargo.toml", "[package]\nname = \"x\"\n");
  r.write("src/lib.rs", "mod a;\nmod x;\n");
  r.write("src/x.rs", "pub fn f() {}\n");
  r.write("src/a/mod.rs", "mod b;\nmod x;\n");
  r.write("src/a/x.rs", "pub fn f() {}\n");
  r.write("src/a/b.rs", "mod c;\nmod x;\n");
  r.write("src/a/b/x.rs", "pub fn f() {}\n");
  r.write(
    "src/a/b/c.rs",
    "pub fn go() {\n    super::super::x::f();\n}\n",
  );
  let out = callees(&r, "go");
  assert_eq!(
    rows(&out, "src/a/b/c.rs", 2),
    ["src/a/x.rs::f  (Exact)"],
    "{out}"
  );
}

#[test]
fn super_in_an_inline_module_is_the_file_s_module() {
  // `super` in `mod tests` is the module `b`, so `super::util` is `b::util`,
  // in `src/a/b/util.rs`, not `src/a/util.rs`.
  let r = Repo::new();
  r.write("Cargo.toml", "[package]\nname = \"x\"\n");
  r.write("src/lib.rs", "mod a;\n");
  r.write("src/a.rs", "mod b;\nmod util;\n");
  r.write("src/a/util.rs", "pub fn helper() {}\n");
  r.write(
    "src/a/b.rs",
    "mod util;\n#[cfg(test)]\nmod tests {\n    fn t() {\n        super::util::helper();\n    }\n}\n",
  );
  r.write("src/a/b/util.rs", "pub fn helper() {}\n");
  let out = callees(&r, "t");
  assert_eq!(
    rows(&out, "src/a/b.rs", 5),
    ["src/a/b/util.rs::helper  (Exact)"],
    "{out}"
  );
}

#[test]
fn a_use_of_a_module_names_that_module() {
  // #203's Rust form: two modules bound by `use`, each with a `helper`.
  let r = Repo::new();
  r.write("Cargo.toml", "[package]\nname = \"x\"\n");
  r.write("src/lib.rs", "mod a;\n");
  r.write("src/a.rs", "mod b;\nmod util;\nmod other;\n");
  r.write("src/a/util.rs", "pub fn helper() {}\n");
  r.write("src/a/other.rs", "pub fn helper() {}\n");
  r.write(
    "src/a/b.rs",
    "use super::util;\nuse super::other;\n\
     pub fn go() {\n    util::helper();\n    other::helper();\n}\n",
  );
  let out = callees(&r, "go");
  assert_eq!(
    rows(&out, "src/a/b.rs", 4),
    ["src/a/util.rs::helper  (Exact)"],
    "{out}"
  );
  assert_eq!(
    rows(&out, "src/a/b.rs", 5),
    ["src/a/other.rs::helper  (Exact)"],
    "{out}"
  );
}

#[test]
fn a_use_of_self_in_a_list_names_the_module() {
  // `use crate::calls::resolve::{self, X};` binds `resolve`.
  let r = Repo::new();
  r.write("Cargo.toml", "[package]\nname = \"x\"\n");
  r.write("src/lib.rs", "mod calls;\nmod other;\n");
  r.write("src/calls/mod.rs", "mod build;\nmod resolve;\n");
  r.write(
    "src/calls/resolve.rs",
    "pub struct Resolved;\npub fn run() -> Resolved { Resolved }\n",
  );
  r.write("src/other.rs", "pub fn run() {}\n");
  r.write(
    "src/calls/build.rs",
    "use crate::calls::resolve::{self, Resolved};\n\
     pub fn go() -> Resolved {\n    resolve::run()\n}\n",
  );
  let out = callees(&r, "go");
  assert_eq!(
    rows(&out, "src/calls/build.rs", 3),
    ["src/calls/resolve.rs::run  (Exact)"],
    "{out}"
  );
}

// ---- Guards: these answers must not change ----

#[test]
fn a_path_to_a_re_export_does_not_bind_to_the_module_file() {
  // `crate::deps::resolve()` names a `pub use`: `src/deps/mod.rs` declares
  // no `resolve`, so the call is not `Exact` to anything in it.
  let r = Repo::new();
  r.write("Cargo.toml", "[package]\nname = \"x\"\n");
  r.write("src/lib.rs", "mod deps;\nmod c;\n");
  r.write(
    "src/deps/mod.rs",
    "mod resolver;\npub use resolver::resolve;\n",
  );
  r.write("src/deps/resolver.rs", "pub fn resolve() {}\n");
  r.write(
    "src/c.rs",
    "pub fn go() {\n    crate::deps::resolve();\n}\n",
  );
  let out = callees(&r, "go");
  let got = rows(&out, "src/c.rs", 2);
  assert!(
    !got.iter().any(|row| row.starts_with("src/deps/mod.rs")),
    "{out}"
  );
}

#[test]
fn a_path_into_another_crate_stays_external() {
  let r = Repo::new();
  r.write("Cargo.toml", "[package]\nname = \"x\"\n");
  r.write("src/lib.rs", "mod c;\npub fn read() {}\n");
  r.write(
    "src/c.rs",
    "pub fn go() {\n    std::fs::read(\"p\");\n    serde::read();\n}\n",
  );
  let out = callees(&r, "go");
  assert_eq!(
    rows(&out, "src/c.rs", 2),
    ["[external] std::fs::read  (Exact)"],
    "{out}"
  );
  assert_eq!(
    rows(&out, "src/c.rs", 3),
    ["[external] serde::read  (Exact)"],
    "{out}"
  );
}

#[test]
fn a_method_call_on_a_value_named_like_a_module_is_no_module_call() {
  // `config.load()` calls a method on the parameter `config`: a value, which
  // Rust looks up apart from the module `use crate::config;` binds.
  // `self.load()` is a method call too.
  let r = Repo::new();
  r.write("Cargo.toml", "[package]\nname = \"x\"\n");
  r.write("src/lib.rs", "mod config;\nmod c;\npub fn load() {}\n");
  r.write(
    "src/config.rs",
    "pub fn load() {}\npub struct Cfg;\nimpl Cfg {\n    pub fn load(&self) {}\n}\n",
  );
  r.write(
    "src/c.rs",
    "use crate::config;\nuse crate::config::Cfg;\n\
     pub fn go(config: &Cfg) {\n    config.load();\n}\n",
  );
  let out = callees(&r, "go");
  assert!(
    !rows(&out, "src/c.rs", 4).contains(&"src/config.rs::load  (Exact)".to_string()),
    "{out}"
  );
}

#[test]
fn a_macro_through_a_path_is_no_call_to_a_function_of_its_name() {
  // `crate::foo!()` names the macro `foo`, which Rust keeps apart from the
  // function `foo`; `crate::foo()` names the function.
  let r = Repo::new();
  r.write("Cargo.toml", "[package]\nname = \"x\"\n");
  r.write(
    "src/lib.rs",
    "mod c;\npub fn foo() {}\n#[macro_export]\nmacro_rules! foo {\n    () => {};\n}\n",
  );
  r.write(
    "src/c.rs",
    "pub fn go() {\n    crate::foo!();\n    crate::foo();\n}\n",
  );
  let out = callees(&r, "go");
  assert!(
    !rows(&out, "src/c.rs", 2).contains(&"src/lib.rs::foo  (Exact)".to_string()),
    "{out}"
  );
  assert_eq!(
    rows(&out, "src/c.rs", 3),
    ["src/lib.rs::foo  (Exact)"],
    "{out}"
  );
}

#[test]
fn a_bare_path_not_below_the_caller_s_module_is_not_walked() {
  // `engine::compute()` in `src/b.rs` names `b::engine`, which does not
  // exist: `src/engine.rs` is `crate::engine`. The walk does not bind it.
  let r = Repo::new();
  r.write("Cargo.toml", "[package]\nname = \"x\"\n");
  r.write("src/lib.rs", "mod engine;\nmod other;\nmod b;\n");
  r.write("src/engine.rs", "pub fn compute() {}\n");
  r.write("src/other.rs", "pub fn compute() {}\n");
  r.write("src/b.rs", "pub fn go() {\n    engine::compute();\n}\n");
  let out = callees(&r, "go");
  assert!(
    !rows(&out, "src/b.rs", 2)
      .iter()
      .any(|row| row.ends_with("(Exact)")),
    "{out}"
  );
}

#[test]
fn a_self_path_and_a_local_type_keep_resolving() {
  let r = Repo::new();
  r.write("Cargo.toml", "[package]\nname = \"x\"\n");
  r.write(
    "src/lib.rs",
    "pub struct Config;\nimpl Config {\n    pub fn new() -> Config { Config }\n    pub fn again() -> Config { Self::new() }\n}\n\
     pub mod inner {\n    pub fn f() {}\n}\n\
     pub fn go() -> Config {\n    inner::f();\n    Config::new()\n}\n",
  );
  let out = callees(&r, "go");
  assert_eq!(
    rows(&out, "src/lib.rs", 10),
    ["src/lib.rs::inner::f  (Exact)"],
    "{out}"
  );
  assert_eq!(
    rows(&out, "src/lib.rs", 11),
    ["src/lib.rs::Config::new  (Exact)"],
    "{out}"
  );
}

#[test]
fn a_bare_path_inside_an_inline_module_is_not_walked_from_the_file() {
  // Inside `mod inner`, `util::helper()` names `inner::util`
  // (`src/inner/util.rs`), not the file module `src/util.rs`.
  let r = Repo::new();
  r.write("Cargo.toml", "[package]\nname = \"x\"\n");
  r.write(
    "src/lib.rs",
    "mod util;\npub mod inner {\n    pub mod util;\n\
     \x20   pub fn go() {\n        util::helper();\n    }\n}\n",
  );
  r.write("src/util.rs", "pub fn helper() {}\n");
  r.write("src/inner/util.rs", "pub fn helper() {}\n");
  let out = callees(&r, "go");
  assert!(
    !rows(&out, "src/lib.rs", 5).contains(&"src/util.rs::helper  (Exact)".to_string()),
    "{out}"
  );
}

#[test]
fn a_tuple_struct_through_a_module_path_is_its_type() {
  // `crate::engine::Wrap(1)` builds the type `Wrap` the path names.
  let r = Repo::new();
  r.write("Cargo.toml", "[package]\nname = \"x\"\n");
  r.write(
    "src/lib.rs",
    "mod engine;\nmod other;\npub fn go() {\n    let _ = crate::engine::Wrap(1);\n}\n",
  );
  r.write("src/engine.rs", "pub struct Wrap(pub u8);\n");
  r.write("src/other.rs", "pub struct Wrap(pub u8);\n");
  let out = callees(&r, "go");
  assert_eq!(
    rows(&out, "src/lib.rs", 4),
    ["src/engine.rs::Wrap  (Exact)"],
    "{out}"
  );
}

#[test]
fn super_from_a_file_under_an_inline_module_is_that_inline_module() {
  // `src/a/child.rs` is `mod child;` inside the inline `mod a { … }` of
  // `src/lib.rs`, so `super` is `a`: `super::f()` is `a::f`, not the
  // crate root's own `f`. `crate::a::f()` names the same function, and
  // `super::g::h()` reaches into an inline module below `a`.
  let r = Repo::new();
  r.write("Cargo.toml", "[package]\nname = \"demo\"\n");
  r.write(
    "src/lib.rs",
    "mod a {\n    pub fn f() {}\n    pub mod g {\n        pub fn h() {}\n    }\n    mod child;\n}\n\
     pub fn f() {}\npub mod g {\n    pub fn h() {}\n}\n",
  );
  r.write(
    "src/a/child.rs",
    "pub fn go() {\n    super::f();\n    crate::a::f();\n    super::g::h();\n    crate::f();\n}\n",
  );
  let out = callees(&r, "go");
  assert_eq!(
    rows(&out, "src/a/child.rs", 2),
    ["src/lib.rs::a::f  (Exact)"],
    "`super::f()`:\n{out}"
  );
  assert_eq!(
    rows(&out, "src/a/child.rs", 3),
    ["src/lib.rs::a::f  (Exact)"],
    "`crate::a::f()`:\n{out}"
  );
  assert_eq!(
    rows(&out, "src/a/child.rs", 4),
    ["src/lib.rs::a::g::h  (Exact)"],
    "`super::g::h()`:\n{out}"
  );
  assert_eq!(
    rows(&out, "src/a/child.rs", 5),
    ["src/lib.rs::f  (Exact)"],
    "`crate::f()`:\n{out}"
  );
}

#[test]
fn a_file_under_an_inline_module_keeps_its_other_paths() {
  // From `src/a/child.rs` under `mod a { … }`: `super::x` is the module
  // file `src/a/x.rs`, `super::super` is the crate root, `self` is the
  // file's own module, and under two inline modules `super` is `a::b`.
  let r = Repo::new();
  r.write("Cargo.toml", "[package]\nname = \"demo\"\n");
  r.write(
    "src/lib.rs",
    "mod a {\n    pub mod x;\n    mod child;\n    pub fn f() {}\n    mod b {\n        pub fn f() {}\n        mod deep;\n    }\n}\n\
     mod x;\npub fn f() {}\npub fn g() {}\n",
  );
  r.write("src/x.rs", "pub fn f() {}\n");
  r.write("src/a/x.rs", "pub fn f() {}\n");
  r.write(
    "src/a/child.rs",
    "pub fn g() {}\npub fn go() {\n    super::x::f();\n    super::super::f();\n    self::g();\n}\n",
  );
  r.write(
    "src/a/b/deep.rs",
    "pub fn go_deep() {\n    super::f();\n    super::super::f();\n}\n",
  );
  let out = callees(&r, "go");
  assert_eq!(
    rows(&out, "src/a/child.rs", 3),
    ["src/a/x.rs::f  (Exact)"],
    "`super::x::f()`:\n{out}"
  );
  assert_eq!(
    rows(&out, "src/a/child.rs", 4),
    ["src/lib.rs::f  (Exact)"],
    "`super::super::f()`:\n{out}"
  );
  assert_eq!(
    rows(&out, "src/a/child.rs", 5),
    ["src/a/child.rs::g  (Exact)"],
    "`self::g()`:\n{out}"
  );
  let out = callees(&r, "go_deep");
  assert_eq!(
    rows(&out, "src/a/b/deep.rs", 2),
    ["src/lib.rs::a::b::f  (Exact)"],
    "`super::f()`:\n{out}"
  );
  assert_eq!(
    rows(&out, "src/a/b/deep.rs", 3),
    ["src/lib.rs::a::f  (Exact)"],
    "`super::super::f()`:\n{out}"
  );
}

#[test]
fn a_function_imported_through_super_from_a_file_under_an_inline_module_is_that_module_s() {
  // `use super::f;` in `src/a/child.rs`, which is `mod child;` inside the
  // inline `mod a { … }` of `src/lib.rs`, imports `a::f`, not the crate
  // root's `f`; so does `use super::f as imported_f;`.
  let r = Repo::new();
  r.write("Cargo.toml", "[package]\nname = \"demo\"\n");
  r.write(
    "src/lib.rs",
    "mod a {\n    pub fn f() {}\n    mod child;\n    mod other;\n}\npub fn f() {}\nmod b;\n",
  );
  r.write(
    "src/a/child.rs",
    "use super::f;\npub fn go() {\n    f();\n}\n",
  );
  r.write(
    "src/a/other.rs",
    "use super::f as imported_f;\npub fn go2() {\n    imported_f();\n}\n",
  );
  // A file module's `super` is the crate root.
  r.write("src/b.rs", "use super::f;\npub fn go3() {\n    f();\n}\n");
  let out = callees(&r, "go");
  assert!(
    !rows(&out, "src/a/child.rs", 3)
      .iter()
      .any(|r| r == "src/lib.rs::f  (Exact)"),
    "`f()`:\n{out}"
  );
  let out = callees(&r, "go2");
  assert!(
    !rows(&out, "src/a/other.rs", 3)
      .iter()
      .any(|r| r == "src/lib.rs::f  (Exact)"),
    "`imported_f()`:\n{out}"
  );
  let out = callees(&r, "go3");
  assert_eq!(
    rows(&out, "src/b.rs", 3),
    ["src/lib.rs::f  (Exact)"],
    "`f()` in a file module:\n{out}"
  );
}

#[test]
fn a_function_imported_through_super_from_a_path_module_is_not_the_inline_module_s() {
  // `#[path = "net/tcp.rs"] pub mod tcp;` sits at the crate root, so
  // `super` in `src/net/tcp.rs` is the root, though the inline `mod net`
  // has the name of the folder: `helper()` is never `net::helper`. Inside
  // `mod web`, `#[path = "x.rs"] mod page;` loads `src/web/x.rs`, whose
  // `super` is `web`: `helper()` is never the root's `helper`. No inline
  // module declares either file by its name, so neither call is `Exact`.
  let r = Repo::new();
  r.write("Cargo.toml", "[package]\nname = \"demo\"\n");
  r.write(
    "src/lib.rs",
    "#[path = \"net/tcp.rs\"]\npub mod tcp;\npub fn helper() {}\nmod net {\n    pub fn helper(_x: u8) {}\n}\nmod web {\n    pub fn helper(_x: u8) {}\n    #[path = \"x.rs\"]\n    mod page;\n}\n",
  );
  r.write(
    "src/net/tcp.rs",
    "use super::helper;\npub fn tcp_go() {\n    helper();\n}\n",
  );
  r.write(
    "src/web/x.rs",
    "use super::helper;\npub fn page_go() {\n    helper(1);\n}\n",
  );
  let out = callees(&r, "tcp_go");
  assert!(
    !rows(&out, "src/net/tcp.rs", 3)
      .iter()
      .any(|r| r == "src/lib.rs::net::helper  (Exact)"),
    "`helper()` in a `#[path]` module at the root:\n{out}"
  );
  let out = callees(&r, "page_go");
  assert!(
    !rows(&out, "src/web/x.rs", 3)
      .iter()
      .any(|r| r == "src/lib.rs::helper  (Exact)"),
    "`helper(1)` in a `#[path]` module inside `mod web`:\n{out}"
  );
}

#[test]
fn a_super_path_from_a_path_module_names_no_inline_module_s_item() {
  // As for `use super::helper;`: `#[path = "net/tcp.rs"] pub mod tcp;` sits
  // at the crate root, so `super::helper()` in `src/net/tcp.rs` is never
  // the inline `net`'s `helper`. No inline module declares the file by its
  // name, so the module lookup names no declaration, and `callers` of the
  // root's `helper` keeps the site. `super::helper()` from a file that
  // `mod a { mod child; }` declares is still `a::helper`.
  let r = Repo::new();
  r.write("Cargo.toml", "[package]\nname = \"demo\"\n");
  r.write(
    "src/lib.rs",
    "#[path = \"net/tcp.rs\"]\npub mod tcp;\npub mod net {\n    pub fn helper() {}\n}\npub fn helper() {}\n\
     mod a {\n    pub fn helper() {}\n    mod child;\n}\n",
  );
  r.write(
    "src/net/tcp.rs",
    "pub fn caller() {\n    super::helper();\n}\n",
  );
  r.write(
    "src/a/child.rs",
    "pub fn kept() {\n    super::helper();\n}\n",
  );
  let out = callees(&r, "caller");
  assert!(
    !rows(&out, "src/net/tcp.rs", 2)
      .iter()
      .any(|r| r.ends_with("(Exact)")),
    "`super::helper()` in a `#[path]` module at the root:\n{out}"
  );
  let out = r.run(&["callers", "src/lib.rs:helper", "."]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  let out = stdout(&out).replace('\\', "/");
  assert!(out.contains("src/net/tcp.rs:2 "), "{out}");
  let out = callees(&r, "kept");
  assert_eq!(
    rows(&out, "src/a/child.rs", 2),
    ["src/lib.rs::a::helper  (Exact)"],
    "`super::helper()` under `mod a`:\n{out}"
  );
}

#[test]
fn a_function_imported_through_super_super_from_nested_inline_modules_is_the_outer_module_s() {
  // `src/a/b/child.rs` is `mod child;` inside `mod a { mod b { … } }`:
  // `use super::super::f;` imports `a::f`.
  let r = Repo::new();
  r.write("Cargo.toml", "[package]\nname = \"demo\"\n");
  r.write(
    "src/lib.rs",
    "mod a {\n    pub fn f() {}\n    mod b {\n        mod child;\n    }\n}\npub fn f() {}\n",
  );
  r.write(
    "src/a/b/child.rs",
    "use super::super::f;\npub fn go() {\n    f();\n}\n",
  );
  let out = callees(&r, "go");
  assert_eq!(
    rows(&out, "src/a/b/child.rs", 3),
    ["src/lib.rs::a::f  (Exact)"],
    "`f()`:\n{out}"
  );
}

#[test]
fn two_uses_that_bind_one_name_to_different_modules_name_no_module() {
  // `#[cfg(unix)]` and `#[cfg(windows)]` bind `imp` to two modules. The
  // file alone does not tell which one compiles, so `imp::open()` names
  // neither module and keeps both candidates (#282 review).
  let r = Repo::new();
  r.write("Cargo.toml", "[package]\nname = \"x\"\n");
  r.write("src/lib.rs", "pub mod sys;\npub mod one;\n");
  r.write("src/sys.rs", "pub mod unix;\npub mod windows;\n");
  r.write("src/sys/unix.rs", "pub fn open() {}\n");
  r.write("src/sys/windows.rs", "pub fn open() {}\n");
  r.write(
    "src/one.rs",
    "#[cfg(unix)]\nuse crate::sys::unix as imp;\n\
     #[cfg(windows)]\nuse crate::sys::windows as imp;\n\
     pub fn go_one() {\n    imp::open();\n}\n",
  );
  let out = callees(&r, "go_one");
  let row = rows(&out, "src/one.rs", 6);
  assert!(!row.is_empty(), "{out}");
  assert!(!row.iter().any(|r| r.ends_with("(Exact)")), "{out}");
}

#[test]
fn a_nested_use_that_binds_a_head_to_another_module_names_no_module() {
  // `use crate::other::b;` in an inline `mod` or a function body hides the
  // top-level `use crate::a::b;` there. The file keeps no scope of a
  // `use`, so `b::run()` names neither module. A nested `use` of the same
  // path, and another head, still name their module.
  let r = Repo::new();
  r.write("Cargo.toml", "[package]\nname = \"x\"\n");
  r.write(
    "src/lib.rs",
    "pub mod a;\npub mod other;\npub mod same;\nuse crate::a::b;\nuse crate::other as o;\n\
     pub mod inner {\n    use crate::other::b;\n    pub fn go() { b::run(); }\n}\n\
     pub fn f() {\n    use crate::other::b;\n    b::run();\n}\n\
     pub fn g() { o::b::run(); }\n",
  );
  r.write("src/a/mod.rs", "pub mod b;\n");
  r.write("src/a/b.rs", "pub fn run() {}\n");
  r.write("src/other/mod.rs", "pub mod b;\n");
  r.write("src/other/b.rs", "pub fn run() {}\n");
  r.write(
    "src/same.rs",
    "use crate::a::b;\nmod tests {\n    use crate::a::b;\n    pub fn t() { b::run(); }\n}\n\
     pub fn h() { b::run(); }\n",
  );
  for (symbol, line) in [("src/lib.rs:inner.go", 8), ("src/lib.rs:f", 12)] {
    let out = callees(&r, symbol);
    let row = rows(&out, "src/lib.rs", line);
    assert!(!row.is_empty(), "{symbol}: {out}");
    assert!(
      !row.iter().any(|r| r.ends_with("(Exact)")),
      "{symbol}: {out}"
    );
  }
  let out = callees(&r, "src/lib.rs:g");
  assert_eq!(
    rows(&out, "src/lib.rs", 14),
    ["src/other/b.rs::run  (Exact)"],
    "{out}"
  );
  for (symbol, line) in [("src/same.rs:tests.t", 4), ("src/same.rs:h", 6)] {
    let out = callees(&r, symbol);
    assert_eq!(
      rows(&out, "src/same.rs", line),
      ["src/a/b.rs::run  (Exact)"],
      "{symbol}: {out}"
    );
  }
}

#[test]
fn a_bare_path_whose_first_segment_the_file_does_not_declare_names_no_module() {
  // `foo` is a dependency, not a module: no `mod foo;` declares it, so
  // `foo::x::helper()` is not `src/foo/x/mod.rs::helper`. The same holds
  // for `bar::y::helper()` beside `src/bar/y.rs`, for `baz::helper()`
  // beside a `src/baz.rs` that no `mod baz;` declares, and for a `use`
  // that starts at such a name (#282 review).
  let r = Repo::new();
  r.write(
    "Cargo.toml",
    "[package]\nname = \"x\"\n\n[dependencies]\nfoo = \"1\"\nbar = \"1\"\nbaz = \"1\"\n",
  );
  r.write(
    "src/lib.rs",
    "pub mod c;\nuse foo::x as one;\npub fn direct() {\n    foo::x::helper();\n    \
     bar::y::helper();\n    baz::helper();\n    one::helper();\n}\n",
  );
  r.write("src/foo/x/mod.rs", "pub fn helper() {}\n");
  r.write("src/bar/y.rs", "pub fn helper() {}\n");
  r.write("src/baz.rs", "pub fn helper() {}\n");
  r.write("src/zz.rs", "pub fn helper() {}\n");
  r.write(
    "src/c.rs",
    "use foo::x as one;\nuse bar::y;\npub fn hops() {\n    one::helper();\n    y::helper();\n}\n",
  );
  let out = callees(&r, "direct");
  for line in 4..=7 {
    assert!(
      !rows(&out, "src/lib.rs", line)
        .iter()
        .any(|r| r.ends_with("(Exact)")),
      "line {line}: {out}"
    );
  }
  let out = callees(&r, "hops");
  for line in 4..=5 {
    assert!(
      !rows(&out, "src/c.rs", line)
        .iter()
        .any(|r| r.ends_with("(Exact)")),
      "line {line}: {out}"
    );
  }
}

#[test]
fn a_bare_path_through_a_module_the_file_declares_reaches_its_file() {
  // The controls: `mod foo;` and an inline `mod net { pub mod tcp; }`
  // declare the first segment, so the walk goes on.
  let r = Repo::new();
  r.write("Cargo.toml", "[package]\nname = \"x\"\n");
  r.write(
    "src/lib.rs",
    "mod foo;\nmod net {\n    pub mod tcp;\n}\nmod zz;\n\
     pub fn go() {\n    foo::x::helper();\n    net::tcp::helper();\n}\n",
  );
  r.write("src/foo/mod.rs", "pub mod x;\n");
  r.write("src/foo/x/mod.rs", "pub fn helper() {}\n");
  r.write("src/net/tcp.rs", "pub fn helper() {}\n");
  r.write("src/zz.rs", "pub fn helper() {}\n");
  let out = callees(&r, "go");
  assert_eq!(
    rows(&out, "src/lib.rs", 7),
    ["src/foo/x/mod.rs::helper  (Exact)"],
    "{out}"
  );
  assert_eq!(
    rows(&out, "src/lib.rs", 8),
    ["src/net/tcp.rs::helper  (Exact)"],
    "{out}"
  );
}

#[test]
fn an_extern_crate_self_alias_is_no_module_of_the_file() {
  // `extern crate self as facade;` names the crate, wherever it is
  // written. In `src/other/mod.rs`, `facade::cfg` is `src/cfg.rs`, not
  // the file's own child `src/other/cfg.rs`.
  let r = Repo::new();
  r.write("Cargo.toml", "[package]\nname = \"x\"\n");
  r.write("src/lib.rs", "pub mod cfg;\npub mod other;\n");
  let config = "pub struct Config;\nimpl Config {\n    pub fn new() -> Self { Config }\n}\n";
  r.write("src/cfg.rs", config);
  r.write("src/other/cfg.rs", config);
  r.write(
    "src/other/mod.rs",
    "pub mod cfg;\nextern crate self as facade;\npub fn go() { facade::cfg::Config::new(); }\n",
  );
  let out = callees(&r, "src/other/mod.rs:go");
  let row = rows(&out, "src/other/mod.rs", 3);
  assert!(!row.is_empty(), "{out}");
  assert!(
    !row
      .iter()
      .any(|r| r == "src/other/cfg.rs::Config::new  (Exact)"),
    "{out}"
  );
}

#[test]
fn a_path_to_a_constant_or_static_reaches_no_declaration() {
  // `crate::handlers::HANDLER()` calls the function the value holds, not
  // the value's initializer: the constant is no call target, so the call
  // stays as on main, and `trace` does not run through `select()`. A path
  // to the function itself still reaches it.
  for kind in ["static", "const"] {
    let r = Repo::new();
    r.write("Cargo.toml", "[package]\nname = \"x\"\n");
    r.write(
      "src/lib.rs",
      "pub mod handlers;\n\npub fn go() {\n    crate::handlers::HANDLER();\n}\n\n\
       pub fn go_fn() {\n    crate::handlers::select();\n}\n",
    );
    r.write(
      "src/handlers.rs",
      &format!(
        "pub fn noop() {{}}\n\npub const fn select() -> fn() {{\n    noop\n}}\n\n\
         pub {kind} HANDLER: fn() = select();\n"
      ),
    );
    let out = callees(&r, "go");
    let got = rows(&out, "src/lib.rs", 4);
    assert!(
      !got.iter().any(|row| row.contains("handlers.rs::HANDLER")),
      "{kind}: {got:?}"
    );
    let out = callees(&r, "go_fn");
    assert_eq!(
      rows(&out, "src/lib.rs", 8),
      vec!["src/handlers.rs::select  (Exact)".to_string()],
      "{kind}"
    );
  }
}

#[test]
fn a_module_main_declares_named_like_the_package_is_not_the_library() {
  // Package `engine`, `src/main.rs` with `mod engine;` and a call
  // `engine::run()`: in a call path the module comes before the extern
  // crate, so the call is not the library's `run`. The call resolver has
  // no `mod` list to tell it from a module file nothing declares, so the
  // call keeps main's answer.
  let r = Repo::new();
  r.write("Cargo.toml", "[package]\nname = \"engine\"\n");
  r.write("src/lib.rs", "pub fn run() {}\n");
  r.write("src/engine.rs", "pub fn run() {}\n");
  r.write(
    "src/main.rs",
    "mod engine;\nfn main() {\n    engine::run();\n}\n",
  );
  let out = callees(&r, "main");
  assert_ne!(
    rows(&out, "src/main.rs", 3),
    ["src/lib.rs::run  (Exact)"],
    "{out}"
  );
}
