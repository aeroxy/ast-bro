//! A Rust call through a path that names nothing in the project does not
//! bind by name to a project function (#145). `std::fs::read(p)` is not a
//! call to the project's `read`, and `Vec::new()` is not a call to
//! `Config::new`. A path that starts in the project keeps resolving.

mod common;

use common::{stderr, stdout, Repo};

const CARGO: &str = "[package]\nname = \"x\"\nversion = \"0.1.0\"\n";

/// The project of the issue: a `Config::new` and a free `read`, with the
/// calls in `uses` written in the crate root, which reaches both.
fn project(r: &Repo, uses: &str) {
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    &format!(
      "pub mod config;\n\
       pub fn read(p: &str) -> String {{\n    p.to_string()\n}}\n{uses}"
    ),
  );
  r.write(
    "src/config.rs",
    "pub struct Config;\n\
     impl Config {\n    pub fn new() -> Config {\n        Config\n    }\n}\n",
  );
}

fn callers(r: &Repo, symbol: &str) -> String {
  let out = r.run(&["callers", symbol, "."]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  stdout(&out)
}

fn callees(r: &Repo, symbol: &str) -> String {
  let out = r.run(&["callees", symbol, "."]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  stdout(&out)
}

#[test]
fn a_std_path_does_not_reach_a_project_function() {
  let r = Repo::new();
  project(
    &r,
    "pub fn uses_std(p: &str) -> usize {\n    std::fs::read(p).map(|b| b.len()).unwrap_or(0)\n}\n",
  );
  let out = callers(&r, "read");
  assert!(!out.contains("uses_std"), "{out}");
  let out = callees(&r, "uses_std");
  assert!(!out.contains("src/lib.rs::read"), "{out}");
  assert!(out.contains("[external] std::fs::read"), "{out}");
}

#[test]
fn a_std_type_does_not_reach_a_project_method() {
  let r = Repo::new();
  project(
    &r,
    "pub fn uses_vec() -> usize {\n    let v: Vec<u8> = Vec::new();\n    v.len()\n}\n\
     pub fn uses_turbofish() -> usize {\n    Vec::<u8>::new().len()\n}\n\
     pub fn uses_absolute() -> String {\n    ::std::string::String::new()\n}\n",
  );
  let out = callers(&r, "Config.new");
  assert!(!out.contains("uses_vec"), "{out}");
  assert!(!out.contains("uses_turbofish"), "{out}");
  assert!(!out.contains("uses_absolute"), "{out}");
  let out = callees(&r, "uses_vec");
  assert!(out.contains("[external] Vec::new"), "{out}");
}

#[test]
fn an_external_crate_path_does_not_reach_a_project_method() {
  let r = Repo::new();
  project(
    &r,
    "use ignore::WalkBuilder;\n\
     pub fn walk_full() {\n    ignore::WalkBuilder::new(\".\");\n}\n\
     pub fn walk_used() {\n    WalkBuilder::new(\".\");\n}\n",
  );
  let out = callers(&r, "Config.new");
  assert!(!out.contains("walk_full"), "{out}");
  assert!(!out.contains("walk_used"), "{out}");
  let out = callees(&r, "walk_full");
  assert!(out.contains("[external] ignore::WalkBuilder::new"), "{out}");
  let out = callees(&r, "walk_used");
  assert!(out.contains("[external] WalkBuilder::new"), "{out}");
}

#[test]
fn an_external_macro_path_does_not_reach_a_project_function() {
  let r = Repo::new();
  project(&r, "pub fn logs() {\n    log::read!(\"x\");\n}\n");
  let out = callers(&r, "read");
  assert!(!out.contains("logs"), "{out}");
  let out = callees(&r, "logs");
  assert!(out.contains("[external] log::read"), "{out}");
}

#[test]
fn a_path_into_the_project_keeps_resolving() {
  let r = Repo::new();
  project(
    &r,
    "use crate::config::Config;\n\
     use crate::config;\n\
     pub fn by_import() -> Config {\n    Config::new()\n}\n\
     pub fn by_module() -> Config {\n    config::Config::new()\n}\n\
     pub fn by_crate() -> Config {\n    crate::config::Config::new()\n}\n\
     pub fn by_crate_fn() -> String {\n    crate::read(\"x\")\n}\n",
  );
  let out = callers(&r, "Config.new");
  for f in ["by_import", "by_module", "by_crate"] {
    assert!(out.contains(&format!("src/lib.rs::{f}")), "{f}: {out}");
  }
  let out = callers(&r, "read");
  assert!(out.contains("src/lib.rs::by_crate_fn"), "{out}");
}

#[test]
fn a_path_through_a_chain_of_uses_into_the_project_keeps_resolving() {
  let r = Repo::new();
  project(
    &r,
    "use crate::config as cfg;\nuse cfg::Config;\n\
     pub fn build() {\n    let _c = Config::new();\n}\n",
  );
  let out = callees(&r, "build");
  assert!(out.contains("src/config.rs::Config::new"), "{out}");
  assert!(!out.contains("[external]"), "{out}");
}

#[test]
fn a_project_type_and_self_keep_resolving() {
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub struct Config;\n\
     impl Config {\n    pub fn new() -> Config {\n        Config\n    }\n\
     \x20   pub fn again() -> Config {\n        Self::new()\n    }\n}\n\
     pub fn by_type() -> Config {\n    Config::new()\n}\n",
  );
  let out = callers(&r, "Config.new");
  assert!(out.contains("src/lib.rs::by_type"), "{out}");
  assert!(out.contains("Config::again"), "{out}");
}

#[test]
fn the_lib_name_starts_in_the_project() {
  // The package's other crates reach the library by its `[lib] name`, not
  // by the package name.
  let r = Repo::new();
  r.write(
    "Cargo.toml",
    "[package]\nname = \"pkg\"\nversion = \"0.1.0\"\n\n[lib]\nname = \"public_api\"\n",
  );
  r.write(
    "src/lib.rs",
    "pub struct Config;\n\
     impl Config {\n    pub fn new() -> Config {\n        Config\n    }\n}\n",
  );
  r.write(
    "tests/it.rs",
    "pub fn t() {\n    public_api::Config::new();\n}\n",
  );
  // As on main, the name-based passes decide the call.
  let out = callees(&r, "t");
  assert!(!out.contains("[external]"), "{out}");
  assert!(out.contains("new"), "{out}");
}

#[test]
fn a_workspace_member_s_name_starts_in_the_project() {
  // The member lives in `crates/core` but is named `foo-core`: no
  // directory gives its name.
  let r = Repo::new();
  r.write(
    "Cargo.toml",
    "[workspace]\nmembers = [\n    \"crates/core\",\n    \"crates/app\",\n]\n",
  );
  r.write(
    "crates/core/Cargo.toml",
    "[package]\nname = \"foo-core\"\nversion = \"0.1.0\"\n",
  );
  r.write(
    "crates/core/src/lib.rs",
    "pub struct Config;\n\
     impl Config {\n    pub fn new() -> Config {\n        Config\n    }\n}\n\
     impl Default for Config {\n    fn default() -> Self {\n        Config\n    }\n}\n\
     pub fn read(p: &str) -> usize {\n    p.len()\n}\n",
  );
  r.write(
    "crates/app/Cargo.toml",
    "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n\
     [dependencies]\nfoo-core = { path = \"../core\" }\n",
  );
  r.write(
    "crates/app/src/lib.rs",
    "use foo_core::Config;\n\
     pub fn by_path() -> usize {\n    foo_core::read(\"p\")\n}\n\
     pub fn by_use() -> Config {\n    Config::new()\n}\n\
     pub fn by_type() {\n    let _c: foo_core::Config = Default::default();\n}\n",
  );
  // A dependency on another member is a dependency on the project.
  let out = callees(&r, "by_type");
  assert!(out.contains("[unresolved] default  (Ambiguous)"), "{out}");
  let out = callees(&r, "by_path");
  assert!(!out.contains("[external]"), "{out}");
  let out = callees(&r, "by_use");
  assert!(!out.contains("[external]"), "{out}");
}

#[test]
fn a_project_impl_for_a_std_type_does_not_make_it_a_project_type() {
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub struct Config;\n\
     impl Config {\n    pub fn new() -> Config {\n        Config\n    }\n}\n\
     pub trait Make {\n    fn make() -> Self;\n}\n\
     impl Make for Vec<u8> {\n    fn make() -> Self {\n        Vec::new()\n    }\n}\n\
     impl From<Config> for String {\n    fn from(_: Config) -> String {\n        String::new()\n    }\n}\n\
     pub fn walk() -> usize {\n    let v: Vec<u8> = Vec::new();\n    String::new().len() + v.len()\n}\n",
  );
  let out = callees(&r, "walk");
  assert!(out.contains("[external] Vec::new"), "{out}");
  assert!(out.contains("[external] String::new"), "{out}");
}

#[test]
fn a_project_type_alias_starts_in_the_project() {
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub struct Config;\n\
     impl Config {\n    pub fn new() -> Config {\n        Config\n    }\n}\n\
     pub type Settings = Config;\n\
     pub fn by_alias() -> Settings {\n    Settings::new()\n}\n",
  );
  let out = callers(&r, "Config.new");
  assert!(out.contains("src/lib.rs::by_alias"), "{out}");
}

#[test]
fn the_crate_s_own_name_starts_in_the_project() {
  let r = Repo::new();
  project(&r, "");
  r.write(
    "tests/it.rs",
    "#[test]\nfn reads() {\n    x::read(\"p\");\n}\n",
  );
  let out = callers(&r, "read");
  assert!(out.contains("tests/it.rs::reads"), "{out}");
}

#[test]
fn a_comment_after_the_crate_s_name_is_not_part_of_it() {
  let r = Repo::new();
  project(&r, "");
  r.write(
    "Cargo.toml",
    "[package]\nname = \"x\" # the crate\nversion = \"0.1.0\"\n",
  );
  r.write(
    "tests/it.rs",
    "#[test]\nfn reads() {\n    x::read(\"p\");\n}\n",
  );
  let out = callers(&r, "read");
  assert!(out.contains("tests/it.rs::reads"), "{out}");
}

#[test]
fn a_generic_parameter_is_not_taken_for_a_path_outside_the_project() {
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub trait Make {\n    fn make() -> Self;\n}\n\
     pub fn build<T: Make>() -> T {\n    T::make()\n}\n\
     pub struct Holder<U>(U);\n\
     impl<U: Make> Holder<U> {\n    pub fn fill() -> Holder<U> {\n        Holder(U::make())\n    }\n}\n",
  );
  // `T` and `U` name no project type, but each may stand for one: the call
  // keeps the binding passes B and C give it.
  let out = callers(&r, "Make.make");
  assert!(out.contains("src/lib.rs::build"), "{out}");
  assert!(out.contains("Holder::fill"), "{out}");
}

#[test]
fn a_type_declared_in_the_function_is_not_outside_the_project() {
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub fn walk() -> u8 {\n    enum Step {\n        Visit(u8),\n    }\n\
     \x20   let s = Step::Visit(1);\n    match s {\n        Step::Visit(n) => n,\n    }\n}\n",
  );
  let out = callees(&r, "walk");
  assert!(!out.contains("[external] Step"), "{out}");
}

#[test]
fn a_type_declared_in_a_const_or_static_value_is_not_outside_the_project() {
  // The block of a `const` or `static` value declares its own items, as a
  // function body does: `Local::new()` keeps the binding passes B and C
  // give it.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub struct Config;\n\
     impl Config {\n    pub const fn new() -> Self {\n        Config\n    }\n}\n\
     pub const C: Config = {\n    type Local = Config;\n    Local::new()\n};\n\
     pub static S: Config = {\n    type Local2 = Config;\n    Local2::new()\n};\n",
  );
  let out = callers(&r, "Config.new");
  assert!(out.contains("src/lib.rs::C"), "{out}");
  assert!(out.contains("src/lib.rs::S"), "{out}");
}

#[test]
fn a_path_root_with_a_combining_mark_is_read_whole() {
  // `A` and U+0301 COMBINING ACUTE ACCENT: one identifier, `Á` written
  // decomposed. The path starts at the project type, not at `A`.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub struct A\u{301};\n\
     impl A\u{301} {\n    pub fn new() -> Self {\n        A\u{301}\n    }\n}\n\
     pub fn caller() {\n    A\u{301}::new();\n}\n",
  );
  let out = callees(&r, "caller");
  assert!(!out.contains("[external]"), "{out}");
  assert!(out.contains("src/lib.rs::A\u{301}::new"), "{out}");
}

#[test]
fn an_extern_crate_self_alias_starts_in_the_project() {
  // `extern crate self as facade;` names the crate in every file of it:
  // `facade::Config::new()` keeps the binding passes B and C give it, in
  // the crate root and in another file.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "extern crate self as facade;\nmod other;\npub struct Config;\n\
     impl Config {\n    pub fn new() -> Self {\n        Config\n    }\n}\n\
     pub fn caller() {\n    facade::Config::new();\n}\n",
  );
  r.write(
    "src/other.rs",
    "pub fn far() {\n    facade::Config::new();\n}\n",
  );
  let out = callers(&r, "Config.new");
  assert!(out.contains("src/lib.rs::caller"), "{out}");
  assert!(out.contains("in src/other.rs::far"), "{out}");
}

#[test]
fn a_use_in_an_inline_module_is_followed_and_one_in_a_body_holds() {
  // A `use` inside `mod client { … }` binds the path root as a file-level
  // `use` does: `C::new()` after `use crate::Config as C;` starts in the
  // project, and `F::read(..)` after `use std::fs as F;` still starts
  // outside it. A root a `use` in a function body binds is ruled out, so
  // `G::read(..)` is decided as on main.
  let r = Repo::new();
  project(
    &r,
    "mod client {\n    use crate::config::Config as C;\n    use std::fs as F;\n\
     \x20   pub fn caller() {\n        C::new();\n    }\n\
     \x20   pub fn reader() {\n        let _ = F::read(\"x\");\n    }\n}\n\
     pub fn body() {\n    use crate::config::Config as D;\n    D::new();\n}\n\
     pub fn local() {\n    use std::fs as G;\n    let _ = G::read(\"x\");\n}\n\
     pub fn inner() {\n    {\n        use std::fs as H;\n        let _ = H::read(\"x\");\n    }\n}\n",
  );
  let out = callers(&r, "Config.new");
  assert!(out.contains("client::caller"), "{out}");
  assert!(out.contains("src/lib.rs::body"), "{out}");
  let out = callers(&r, "read");
  assert!(!out.contains("reader"), "{out}");
  assert!(out.contains("src/lib.rs::local"), "{out}");
  assert!(out.contains("src/lib.rs::inner"), "{out}");
}

#[test]
fn an_inline_dependencies_table_makes_a_path_dependency() {
  // `dependencies = { … }` at the top of the manifest is the
  // `[dependencies]` table: `kernel` renames the path dependency
  // `foo-core`, a crate of the project.
  let r = Repo::new();
  r.write(
    "Cargo.toml",
    "dependencies = { kernel = { package = \"foo-core\", path = \"core\" } }\n\n\
     [package]\nname = \"app\"\nversion = \"0.1.0\"\n",
  );
  r.write(
    "core/Cargo.toml",
    "[package]\nname = \"foo-core\"\nversion = \"0.1.0\"\n",
  );
  r.write(
    "core/src/lib.rs",
    "pub struct Config;\nimpl Config {\n    pub fn new() -> Self {\n        Config\n    }\n}\n",
  );
  r.write(
    "src/lib.rs",
    "pub fn go() {\n    kernel::Config::new();\n}\n",
  );
  let out = callees(&r, "go");
  assert!(!out.contains("[external]"), "{out}");
  let out = callers(&r, "Config.new");
  assert!(out.contains("src/lib.rs::go"), "{out}");
}

#[test]
fn a_std_type_is_not_a_use_of_a_project_type_of_its_name() {
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub struct Error;\n\
     pub fn fail() -> std::io::Error {\n    std::io::Error::other(\"disk full\")\n}\n",
  );
  let out = callers(&r, "Error");
  assert!(!out.contains("fail"), "{out}");
}

/// Two project types with a `Default` impl each, and `From<u8>` for `Opts`.
fn trait_project(r: &Repo, user: &str) {
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub mod opts;\npub mod other;\npub mod user;\n",
  );
  r.write(
    "src/opts.rs",
    "pub struct Opts {\n    pub a: u8,\n    pub b: u8,\n}\n\
     impl Default for Opts {\n    fn default() -> Self {\n        Opts { a: 1, b: 2 }\n    }\n}\n\
     impl From<u8> for Opts {\n    fn from(a: u8) -> Self {\n        Opts { a, b: 0 }\n    }\n}\n\
     impl Opts {\n    pub fn with_a(a: u8) -> Self {\n        Self { a, ..Default::default() }\n    }\n}\n",
  );
  r.write(
    "src/other.rs",
    "pub struct Other;\n\
     impl Default for Other {\n    fn default() -> Self {\n        Other\n    }\n}\n",
  );
  r.write(
    "src/user.rs",
    &format!("use crate::opts::Opts;\nuse crate::other::Other;\n{user}"),
  );
}

#[test]
fn a_trait_call_the_project_implements_is_a_possible_caller_only() {
  // A std trait call (`Default::default()`, `From::from`) reaches a method
  // the project implements, but which impl only type inference can say:
  // the declared-types rule (#277) takes no type from the code around the
  // call. The call names the project's methods, `Ambiguous`, and binds none.
  let r = Repo::new();
  trait_project(
    &r,
    "pub fn literal() -> Opts {\n    Opts { a: 5, ..Default::default() }\n}\n\
     pub fn annotated() -> u8 {\n    let o: Opts = Default::default();\n    o.a\n}\n\
     pub fn converted() -> u8 {\n    let o: Opts = From::from(3u8);\n    o.a\n}\n\
     pub fn tail() -> Other {\n    Default::default()\n}\n\
     pub fn spelled_out() -> u8 {\n    let o: Opts = std::default::Default::default();\n    o.a\n}\n\
     pub fn rooted() -> Opts {\n    ::core::convert::From::from(3u8)\n}\n",
  );
  for (f, name) in [
    ("literal", "default"),
    ("annotated", "default"),
    ("converted", "from"),
    ("tail", "default"),
    ("spelled_out", "default"),
    ("rooted", "from"),
  ] {
    let out = callees(&r, f);
    assert!(
      out.contains(&format!("[unresolved] {name}  (Ambiguous)")),
      "{f}: {out}"
    );
    assert!(!out.contains(&format!("::{name}  (Exact)")), "{f}: {out}");
  }
  // `callers` lists such a call as a possible caller. `from` has one project
  // impl, so its rows are not withheld.
  let out = callers(&r, "Opts.from");
  assert!(out.contains("converted"), "{out}");
  assert!(out.contains("rooted"), "{out}");
}

#[test]
fn a_std_type_named_like_a_project_trait_is_no_trait_call() {
  // The project implements `std::error::Error`, and `std::io::Error` is a
  // type of that name: its `new` and `other` are std's, not those of a
  // project type that does not implement the trait.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "use std::io::Error;\n\
     #[derive(Debug)]\npub struct MyErr;\n\
     impl std::fmt::Display for MyErr {\n    fn fmt(&self, _f: &mut std::fmt::Formatter) -> std::fmt::Result {\n        Ok(())\n    }\n}\n\
     impl std::error::Error for MyErr {}\n\
     pub struct Config;\n\
     impl Config {\n    pub fn new() -> Config {\n        Config\n    }\n    pub fn other() -> Config {\n        Config\n    }\n}\n\
     pub fn by_path() {\n    let _ = std::io::Error::new(std::io::ErrorKind::Other, \"x\");\n}\n\
     pub fn by_other() {\n    let _ = std::io::Error::other(\"x\");\n}\n\
     pub fn by_use() {\n    let _ = Error::other(\"x\");\n}\n",
  );
  for (f, call) in [
    ("by_path", "[external] std::io::Error::new"),
    ("by_other", "[external] std::io::Error::other"),
    ("by_use", "[external] Error::other"),
  ] {
    let out = callees(&r, f);
    assert!(out.contains(call), "{f}: {out}");
  }
}

#[test]
fn a_concrete_type_outside_the_project_takes_no_type_from_the_code_around_it() {
  // `Cell` is a type, not a trait the project implements: the call is
  // std's, whatever the function returns.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub struct Config;\n\
     impl Config {\n    pub fn into_inner(self) -> Config {\n        self\n    }\n}\n\
     pub fn consume(c: std::cell::Cell<Config>) -> Config {\n    std::cell::Cell::into_inner(c)\n}\n",
  );
  let out = callees(&r, "consume");
  assert!(
    out.contains("[external] std::cell::Cell::into_inner"),
    "{out}"
  );
}

#[test]
fn a_std_trait_call_the_project_does_not_implement_stays_external() {
  // No project type implements `Default`, so the call is std's, typed or
  // not.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub struct Opts;
     impl Opts {\n    pub fn default() -> Opts {\n        Opts\n    }\n}\n     pub fn std_only() -> u8 {\n    let n: u8 = Default::default();\n    n\n}\n     pub fn typed() -> Opts {\n    Default::default()\n}\n     pub fn generic<T: Default>() -> T {\n    Default::default()\n}\n",
  );
  for f in ["std_only", "typed", "generic"] {
    let out = callees(&r, f);
    assert!(out.contains("[external] Default::default"), "{f}: {out}");
  }
}

#[test]
fn a_module_function_outside_the_project_stays_external() {
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write("src/lib.rs", "pub mod state;\npub mod user;\n");
  r.write(
    "src/state.rs",
    "#[derive(Default)]\npub struct State {\n    pub n: u8,\n}\n\
     impl State {\n    pub fn take(&mut self) -> State {\n        State { n: 0 }\n    }\n\
     \x20   pub fn random() -> State {\n        State { n: 1 }\n    }\n\
     \x20   pub fn replace(&mut self, _o: State) {}\n}\n",
  );
  r.write(
    "src/user.rs",
    "use std::mem;\nuse crate::state::State;\n\
     pub fn taken(s: &mut State) -> State {\n    std::mem::take(s)\n}\n\
     pub fn replaced(s: &mut State, n: State) -> State {\n    let old: State = std::mem::replace(s, n);\n    old\n}\n\
     pub fn rolled() -> State {\n    rand::random()\n}\n\
     pub fn through_use(s: &mut State) -> State {\n    mem::take(s)\n}\n",
  );
  for (f, call) in [
    ("taken", "[external] std::mem::take"),
    ("replaced", "[external] std::mem::replace"),
    ("rolled", "[external] rand::random"),
    ("through_use", "[external] mem::take"),
  ] {
    let out = callees(&r, f);
    assert!(out.contains(call), "{f}: {out}");
    assert!(!out.contains("src/state.rs"), "{f}: {out}");
  }
}

#[test]
fn a_project_impl_for_a_std_type_is_a_possible_callee_only() {
  // `String::from("abc")` takes std's own `From<&str>`, and
  // `String::from(kind)` the project's `From<Kind>`: the syntax does not
  // say which, so neither is `Exact` nor `External`.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/kind.rs",
    "pub struct Kind;\n\
     impl From<Kind> for String {\n    fn from(_k: Kind) -> String {\n        String::new()\n    }\n}\n\
     impl From<Kind> for u8 {\n    fn from(_k: Kind) -> u8 {\n        0\n    }\n}\n",
  );
  r.write(
    "src/lib.rs",
    "pub mod kind;\nuse kind::Kind;\n\
     pub trait Make {\n    fn make() -> Self;\n}\n\
     impl Make for Vec<u8> {\n    fn make() -> Vec<u8> {\n        Vec::new()\n    }\n}\n\
     pub fn tail() -> String {\n    String::from(\"abc\")\n}\n\
     pub fn typed_let() -> usize {\n    let s: String = String::from(\"abc\");\n    s.len()\n}\n\
     pub fn argument(k: Kind) -> usize {\n    takes(String::from(k))\n}\n\
     fn takes(s: String) -> usize {\n    s.len()\n}\n\
     pub fn small(k: Kind) -> u8 {\n    u8::from(k)\n}\n\
     pub fn untyped() -> usize {\n    let v = Vec::make();\n    v.len()\n}\n",
  );
  for (f, name) in [
    ("tail", "from"),
    ("typed_let", "from"),
    ("argument", "from"),
    ("small", "from"),
    ("untyped", "make"),
  ] {
    let out = callees(&r, f);
    let line = out
      .lines()
      .find(|l| l.contains(&format!("::{name}  (")) || l.contains(&format!("] {name}  (")))
      .unwrap_or_else(|| panic!("{f}: no `{name}` call: {out}"));
    assert!(!line.contains("(Exact)"), "{f}: {out}");
  }
}
#[test]
fn a_path_dependency_is_a_crate_of_the_project() {
  // `foo` is a facade crate whose `lib.rs` holds only `pub use`, and
  // `kernel` renames `foo-core`: both are crates of the project, as their
  // `path` says, so a call through them is not `External`.
  let r = Repo::new();
  r.write("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n");
  r.write(
    "crates/core/Cargo.toml",
    "[package]\nname = \"foo-core\"\nversion = \"0.1.0\"\n",
  );
  r.write(
    "crates/core/src/lib.rs",
    "pub struct Config;\n\
     impl Config {\n    pub fn new() -> Config {\n        Config\n    }\n}\n\
     pub fn read() {}\n",
  );
  r.write(
    "crates/facade/Cargo.toml",
    "[package]\nname = \"foo\"\nversion = \"0.1.0\"\n\n\
     [dependencies]\nfoo-core = { path = \"../core\" }\n",
  );
  r.write("crates/facade/src/lib.rs", "pub use foo_core::*;\n");
  r.write(
    "crates/app/Cargo.toml",
    "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n\
     [dependencies]\nfoo = { path = \"../facade\" }\n\
     kernel = { package = \"foo-core\", path = \"../core\" }\n",
  );
  r.write(
    "crates/app/src/main.rs",
    "use foo::Config as Cfg;\n\
     fn through_facade() {\n    foo::read();\n    foo::Config::new();\n}\n\
     fn through_use() {\n    Cfg::new();\n}\n\
     fn through_rename() {\n    kernel::read();\n}\n\
     fn main() {}\n",
  );
  // In the project, the calls go through passes B and C, as on main.
  for (f, calls) in [
    (
      "through_facade",
      &[
        "[unresolved] read  (Ambiguous)",
        "[unresolved] new  (Ambiguous)",
      ][..],
    ),
    ("through_use", &["[unresolved] new  (Ambiguous)"]),
    ("through_rename", &["[unresolved] read  (Ambiguous)"]),
  ] {
    let out = callees(&r, f);
    assert!(!out.contains("[external]"), "{f}: {out}");
    for call in calls {
      assert!(out.contains(call), "{f}: {out}");
    }
  }
}

#[test]
fn a_path_outside_the_project_reaches_no_project_impl_by_its_last_name() {
  // `std::sync::Mutex` and `std::io::Error` are std's types, whatever
  // project types share their names: a project `impl Mutex` or
  // `impl From<Parse> for Error` is not what these calls reach.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub mod a;\npub mod b;\nuse std::io::Error;\n\
     pub fn lock() {\n    let _m = std::sync::Mutex::new(1);\n}\n\
     pub fn other() {\n    let _e = std::io::Error::other(\"x\");\n}\n\
     pub fn used() {\n    let _e = Error::other(\"x\");\n}\n",
  );
  r.write("src/a.rs", "pub struct Mutex;\npub struct Error;\n");
  r.write(
    "src/b.rs",
    "use crate::a::{Error, Mutex};\nimpl Mutex {\n    pub fn new(_n: u8) -> Self { Mutex }\n}\n\
     impl Error {\n    pub fn other(_s: &str) -> Self { Error }\n}\n",
  );
  for (caller, target, external) in [
    (
      "lock",
      "src/b.rs::impl_Mutex::new",
      "[external] std::sync::Mutex::new  (Exact)",
    ),
    (
      "other",
      "src/b.rs::impl_Error::other",
      "[external] std::io::Error::other  (Exact)",
    ),
    (
      "used",
      "src/b.rs::impl_Error::other",
      "[external] Error::other  (Exact)",
    ),
  ] {
    let out = callees(&r, caller);
    assert!(out.contains(external), "{caller}: {out}");
    // No edge to the project's impl, at any confidence.
    assert!(!out.contains(&format!("{target}  (")), "{caller}: {out}");
  }
}

#[test]
fn a_renamed_trait_or_type_is_decided_by_the_name_it_renames() {
  // `use std::default::Default as D;` makes `D::default()` the call
  // `Default::default()` is: a possible call to the project's impls, not
  // `External` because no project type implements a trait named `D`.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "use std::convert::From as Convert;\n\
     use std::default::Default as D;\n\
     use std::string::String as Text;\n\
     pub struct Opts;\n\
     impl From<u8> for Opts {\n    fn from(_k: u8) -> Opts {\n        Opts\n    }\n}\n\
     impl Default for Opts {\n    fn default() -> Opts {\n        Opts\n    }\n}\n\
     impl From<Opts> for String {\n    fn from(_o: Opts) -> String {\n        String::new()\n    }\n}\n\
     pub fn renamed() {\n    let _a: Opts = Convert::from(3u8);\n    let _b: Opts = D::default();\n    let _t: String = Text::from(Opts);\n}\n",
  );
  r.write(
    "src/main.rs",
    "use std::{convert::From as Cv, default::Default as Df};\nuse x::Opts;\n\
     fn grouped() {\n    let _a: Opts = Cv::from(3u8);\n    let _b: Opts = Df::default();\n}\n\
     fn main() {}\n",
  );
  let out = callees(&r, "renamed");
  assert!(!out.contains("[external]"), "{out}");
  assert!(out.contains("[unresolved] from  (Ambiguous)"), "{out}");
  assert!(out.contains("[unresolved] default  (Ambiguous)"), "{out}");
  assert!(out.contains("src/lib.rs::impl_String::from"), "{out}");
  let out = callees(&r, "grouped");
  assert!(!out.contains("[external]"), "{out}");
  assert!(out.contains("[unresolved] from  (Ambiguous)"), "{out}");
  assert!(out.contains("[unresolved] default  (Ambiguous)"), "{out}");
  // A renamed std type the project has no impl for stays `External`.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "use std::sync::Mutex as Lock;\npub struct Opts;\n\
     impl Opts {\n    pub fn new() -> Opts {\n        Opts\n    }\n}\n\
     pub fn locks() {\n    let _m = Lock::new(1);\n}\n",
  );
  let out = callees(&r, "locks");
  assert!(out.contains("[external] Lock::new"), "{out}");
}

#[test]
fn an_impl_of_a_renamed_trait_is_decided_by_the_name_it_renames() {
  // `impl StdError for MyErr` after `use std::error::Error as StdError;`
  // implements `Error`. A call to it by either name stays a possible call
  // to the project's method, also in a file that does not rename it.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub mod user;
     use std::error::Error as StdError;
     use std::fmt::Display as Show;
     #[derive(Debug)]
pub struct MyErr;
     impl Show for MyErr {
    fn fmt(&self, _f: &mut std::fmt::Formatter) -> std::fmt::Result {
        Ok(())
    }
}
     impl StdError for MyErr {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        None
    }
}
     pub fn by_alias(e: &MyErr) {
    let _ = StdError::source(e);
}
     pub fn by_full(e: &MyErr) {
    let _ = std::error::Error::source(e);
}
     pub fn show_alias(e: &MyErr, f: &mut std::fmt::Formatter) {
    let _ = Show::fmt(e, f);
}
     pub fn show_full(e: &MyErr, f: &mut std::fmt::Formatter) {
    let _ = std::fmt::Display::fmt(e, f);
}
",
  );
  r.write(
    "src/user.rs",
    "use std::error::Error;
use crate::MyErr;
     pub fn by_use(e: &MyErr) {
    let _ = Error::source(e);
}
",
  );
  for (f, name) in [
    ("by_alias", "source"),
    ("by_full", "source"),
    ("by_use", "source"),
    ("show_alias", "fmt"),
    ("show_full", "fmt"),
  ] {
    let out = callees(&r, f);
    assert!(
      out.contains(&format!("[unresolved] {name}  (Ambiguous)")),
      "{f}: {out}"
    );
  }
  let out = callers(&r, "MyErr.source");
  for f in ["by_alias", "by_full", "by_use"] {
    assert!(out.contains(f), "{f}: {out}");
  }
  // The impl names the std path the `use` renames: `std::io::Error` is
  // another one, so its `new` is std's, not `MyErr::new`.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "use std::error::Error as StdError;\n\
     #[derive(Debug)]\npub struct MyErr;\n\
     impl MyErr {\n    pub fn new() -> Self {\n        MyErr\n    }\n}\n\
     impl std::fmt::Display for MyErr {\n    fn fmt(&self, _f: &mut std::fmt::Formatter) -> std::fmt::Result {\n        Ok(())\n    }\n}\n\
     impl StdError for MyErr {}\n\
     pub fn by_path() {\n    let _e = std::io::Error::new(std::io::ErrorKind::Other, \"x\");\n}\n",
  );
  let out = callees(&r, "by_path");
  assert!(
    out.contains("[external] std::io::Error::new  (Exact)"),
    "{out}"
  );
}

#[test]
fn an_impl_in_an_inline_module_is_decided_by_the_name_its_module_renames() {
  // The `use` that renames the trait is in the impl's own inline module,
  // and two modules give `D` two meanings: `Opts` implements `Default`,
  // `Shown` implements `Display`. A call through either std path stays a
  // possible call to the project's method.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "mod inner {
    use std::default::Default as D;
    pub struct Opts;
    impl D for Opts {
        fn default() -> Self {
            Opts
        }
    }
}
mod other {
    use std::fmt::Display as D;
    pub struct Shown;
    impl D for Shown {
        fn fmt(&self, _f: &mut std::fmt::Formatter) -> std::fmt::Result {
            Ok(())
        }
    }
}
pub fn by_full() {
    let _o: inner::Opts = std::default::Default::default();
}
pub fn by_bare() {
    let _o: inner::Opts = Default::default();
}
pub fn show_full(s: &other::Shown, f: &mut std::fmt::Formatter) {
    let _ = std::fmt::Display::fmt(s, f);
}
",
  );
  for (f, name) in [
    ("by_full", "default"),
    ("by_bare", "default"),
    ("show_full", "fmt"),
  ] {
    let out = callees(&r, f);
    assert!(
      out.contains(&format!("[unresolved] {name}  (Ambiguous)")),
      "{f}: {out}"
    );
  }
  let out = callers(&r, "Opts.default");
  for f in ["by_full", "by_bare"] {
    assert!(out.contains(f), "{f}: {out}");
  }
  // `D` is `Display` in `other` only: `Opts` does not implement it.
  let out = callers(&r, "Shown.fmt");
  assert!(out.contains("show_full"), "{out}");
}

#[test]
fn a_raw_identifier_path_is_not_taken_for_a_path_outside_the_project() {
  // `r#type::work()` starts at the module `r#type`, inline or in
  // `src/type.rs`: its root is not `r`, and it is not outside the project.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub mod r#type {\n    pub fn work() {}\n}\npub fn caller() {\n    r#type::work();\n}\n",
  );
  let out = callees(&r, "caller");
  assert!(!out.contains("[external]"), "{out}");
  assert!(out.contains("src/lib.rs::r#type::work"), "{out}");
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub mod r#type;\npub fn caller() {\n    r#type::work();\n}\n",
  );
  r.write("src/type.rs", "pub fn work() {}\n");
  // As on main: the name passes decide it.
  let out = callees(&r, "caller");
  assert!(!out.contains("[external]"), "{out}");
  assert!(out.contains("[unresolved] work  (Ambiguous)"), "{out}");
}

#[test]
fn a_trait_with_generic_arguments_is_decided_by_its_name() {
  // `From::<u8>::from(1)` is the call `From::from(1u8)` is, also when the
  // argument is a path itself.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub mod a {\n    pub struct B;\n}\npub struct Config;\n\
     impl From<u8> for Config {\n    fn from(_k: u8) -> Config {\n        Config\n    }\n}\n\
     impl From<Vec<a::B>> for Config {\n    fn from(_k: Vec<a::B>) -> Config {\n        Config\n    }\n}\n\
     pub fn small() {\n    let _c: Config = From::<u8>::from(1);\n}\n\
     pub fn nested() {\n    let _c: Config = From::<Vec<a::B>>::from(Vec::new());\n}\n",
  );
  for f in ["small", "nested"] {
    let out = callees(&r, f);
    assert!(!out.contains("[external] From"), "{f}: {out}");
    assert!(out.contains("[unresolved] from  (Ambiguous)"), "{f}: {out}");
  }
}

/// `core` holds the package `zreal`, which `app` reaches through the
/// dependency `kernel` its `deps` tables declare.
fn renamed_dep_project(r: &Repo, deps: &str) {
  r.write(
    "core/Cargo.toml",
    "[package]\nname = \"zreal\"\nversion = \"0.1.0\"\n",
  );
  r.write("core/src/lib.rs", "pub fn read() {}\n");
  r.write(
    "app/Cargo.toml",
    &format!("[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n{deps}"),
  );
  r.write(
    "app/src/lib.rs",
    "pub fn caller() {\n    kernel::read();\n}\n",
  );
}

#[test]
fn a_single_quoted_dependency_key_is_a_crate_of_the_project() {
  for deps in [
    "[dependencies]\n'kernel' = { package = \"zreal\", path = \"../core\" }\n",
    "[dependencies.'kernel']\npackage = \"zreal\"\npath = \"../core\"\n",
  ] {
    let r = Repo::new();
    renamed_dep_project(&r, deps);
    let out = callees(&r, "caller");
    assert!(!out.contains("[external]"), "{deps}: {out}");
  }
}

#[test]
fn a_dependency_inherited_from_a_workspace_below_the_root_is_a_crate_of_the_project() {
  // The workspace sits in `ws/`, below the walk root: its
  // `[workspace.dependencies]` makes `kernel` a path dependency of `app`.
  let r = Repo::new();
  r.write(
    "ws/Cargo.toml",
    "[workspace]\nmembers = [\"app\", \"core\"]\n\n\
     [workspace.dependencies]\nkernel = { path = \"core\", package = \"zreal\" }\n",
  );
  r.write(
    "ws/core/Cargo.toml",
    "[package]\nname = \"zreal\"\nversion = \"0.1.0\"\n",
  );
  r.write("ws/core/src/lib.rs", "pub fn read() {}\n");
  r.write(
    "ws/app/Cargo.toml",
    "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nkernel.workspace = true\n",
  );
  r.write(
    "ws/app/src/lib.rs",
    "pub fn caller() {\n    kernel::read();\n}\n",
  );
  let out = callees(&r, "caller");
  assert!(!out.contains("[external]"), "{out}");
}

#[test]
fn a_lib_header_inside_a_multiline_string_is_no_lib_table() {
  // The `[lib]` line is part of the description: the library is still
  // named `actual_crate`, so the call keeps its candidates, as on main.
  for quote in ["'''", "\"\"\""] {
    let r = Repo::new();
    r.write(
      "Cargo.toml",
      &format!(
        "[package]\nname = \"actual_crate\"\nversion = \"0.1.0\"\n\
         description = {quote}\nA crate.\n[lib]\nname = \"wrong\"\n{quote}\n"
      ),
    );
    r.write("src/lib.rs", "pub fn read() {}\n");
    r.write("src/main.rs", "fn main() {\n    actual_crate::read();\n}\n");
    let out = callees(&r, "main");
    assert!(
      out.contains("[unresolved] read  (Ambiguous)"),
      "{quote}: {out}"
    );
  }
}

#[test]
fn a_comment_after_an_inline_table_makes_no_path_dependency() {
  // `vendor` is a registry crate: the `path` in the comment is not a key.
  let r = Repo::new();
  r.write(
    "Cargo.toml",
    "[workspace]\nmembers = [\"crates/app\", \"crates/core\"]\n",
  );
  r.write(
    "crates/core/Cargo.toml",
    "[package]\nname = \"foo-core\"\nversion = \"0.1.0\"\n",
  );
  r.write(
    "crates/core/src/lib.rs",
    "pub struct Config;\n\
     impl Config {\n    pub fn new() -> Config {\n        Config\n    }\n}\n",
  );
  r.write(
    "crates/app/Cargo.toml",
    "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\n\
     vendor = { version = \"1\" } # previously, path = \"../vendor\"\n",
  );
  r.write(
    "crates/app/src/main.rs",
    "fn main() {\n    vendor::Config::new();\n}\n",
  );
  let out = callees(&r, "main");
  assert!(
    out.contains("[external] vendor::Config::new  (Exact)"),
    "{out}"
  );
}

#[test]
fn a_std_type_named_like_a_project_trait_reaches_no_method_of_an_implementer() {
  // `MyErr` implements `std::error::Error` and has its own `new`:
  // `std::io::Error` is another std path, a type, so its `new` is std's.
  // `std::fmt::Display` and `core::fmt::Display` are one trait, so that
  // call stays a possible call to the project's `fmt`.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "#[derive(Debug)]\npub struct MyErr;\n\
     impl MyErr {\n    pub fn new() -> Self {\n        MyErr\n    }\n}\n\
     impl core::fmt::Display for MyErr {\n    fn fmt(&self, _f: &mut std::fmt::Formatter) -> std::fmt::Result {\n        Ok(())\n    }\n}\n\
     impl std::error::Error for MyErr {}\n\
     pub fn by_path() {\n    let _e = std::io::Error::new(std::io::ErrorKind::Other, \"x\");\n}\n\
     pub fn shown(e: &MyErr, f: &mut std::fmt::Formatter) -> std::fmt::Result {\n    std::fmt::Display::fmt(e, f)\n}\n",
  );
  let out = callees(&r, "by_path");
  assert!(
    out.contains("[external] std::io::Error::new  (Exact)"),
    "{out}"
  );
  let out = callees(&r, "shown");
  assert!(out.contains("[unresolved] fmt  (Ambiguous)"), "{out}");
}

#[test]
fn a_std_trait_through_a_prelude_path_is_a_possible_caller() {
  // A `prelude` module re-exports items of other std paths:
  // `std::prelude::v1::Default` is `std::default::Default`. The paths
  // cannot tell, so the call stays a possible call to the project's
  // method, on the call side and on the impl side.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub struct K;\n\
     impl std::default::Default for K {\n    fn default() -> Self {\n        K\n    }\n}\n\
     impl std::prelude::v1::Clone for K {\n    fn clone(&self) -> Self {\n        K\n    }\n}\n\
     pub struct Sink;\n\
     impl std::io::Write for Sink {\n    fn write(&mut self, _b: &[u8]) -> std::io::Result<usize> {\n        Ok(0)\n    }\n    fn flush(&mut self) -> std::io::Result<()> {\n        Ok(())\n    }\n}\n\
     pub fn by_v1() {\n    let _k: K = std::prelude::v1::Default::default();\n}\n\
     pub fn by_edition() {\n    let _k: K = std::prelude::rust_2021::Default::default();\n}\n\
     pub fn by_io_prelude(s: &mut Sink) {\n    let _ = std::io::prelude::Write::flush(s);\n}\n\
     pub fn by_clone(k: &K) {\n    let _ = std::clone::Clone::clone(k);\n}\n",
  );
  for (f, name) in [
    ("by_v1", "default"),
    ("by_edition", "default"),
    ("by_io_prelude", "flush"),
    ("by_clone", "clone"),
  ] {
    let out = callees(&r, f);
    assert!(
      out.contains(&format!("[unresolved] {name}  (Ambiguous)")),
      "{f}: {out}"
    );
  }
  let out = callers(&r, "Sink.flush");
  assert!(out.contains("by_io_prelude"), "{out}");
}

#[test]
fn a_std_trait_call_left_unresolved_is_no_use_of_a_project_type_of_its_name() {
  // `std::default::Default::default()` stays a possible call to
  // `Opts::default`, but it neither constructs nor names the project's
  // `struct Default`. `m::Default::build()` and `m::Default { n: 1 }`,
  // unresolved too, go through a path in the project, and do.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub mod m;\npub struct Opts;\n\
     impl std::default::Default for Opts {\n    fn default() -> Opts {\n        Opts\n    }\n}\n\
     pub fn by_trait() {\n    let _o: Opts = std::default::Default::default();\n}\n\
     pub fn by_type() {\n    let _d = m::Default::build();\n}\n\
     pub fn by_literal() {\n    let _d = m::Default { n: 1 };\n}\n",
  );
  r.write("src/m.rs", "pub struct Default {\n    pub n: u8,\n}\n");
  let out = callees(&r, "by_trait");
  assert!(out.contains("[unresolved] default  (Ambiguous)"), "{out}");
  let out = callers(&r, "Default");
  assert!(out.contains("in src/lib.rs::by_type  (Ambiguous)"), "{out}");
  assert!(
    out.contains("in src/lib.rs::by_literal  (Ambiguous)"),
    "{out}"
  );
  assert!(!out.contains("by_trait"), "{out}");
}

#[test]
fn a_member_reached_only_by_its_package_name_is_a_crate_of_the_project() {
  // No manifest names `foo-core` as a dependency: only its own package
  // name makes `foo_core::read()` in its integration test start in the
  // project.
  let r = Repo::new();
  r.write("Cargo.toml", "[workspace]\nmembers = [\"crates/core\"]\n");
  r.write(
    "crates/core/Cargo.toml",
    "[package]\nname = \"foo-core\"\nversion = \"0.1.0\"\n",
  );
  r.write("crates/core/src/lib.rs", "pub fn read() {}\n");
  r.write(
    "crates/core/tests/it.rs",
    "fn reads() {\n    foo_core::read();\n}\n",
  );
  let out = callees(&r, "reads");
  assert!(out.contains("[unresolved] read  (Ambiguous)"), "{out}");
}

#[test]
fn two_trait_impls_in_one_file_keep_both_bases_after_an_edit() {
  // `impl Default for Opts` and `impl From<u8> for Opts` in one file make
  // one synthetic `impl_Opts` with both bases. An edit to another file
  // keeps `Default::default()` the possible call a cold build gives, not
  // `External` because the update kept the bases of the last impl only.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "mod impls;\nmod opts;\nuse opts::Opts;\n\
     pub fn go() {\n    let _: Opts = Default::default();\n}\n",
  );
  r.write("src/opts.rs", "pub struct Opts {\n    pub n: u8,\n}\n");
  r.write(
    "src/impls.rs",
    "use crate::opts::Opts;\n\
     impl Default for Opts {\n    fn default() -> Self {\n        Opts { n: 0 }\n    }\n}\n\
     impl From<u8> for Opts {\n    fn from(n: u8) -> Self {\n        Opts { n }\n    }\n}\n",
  );
  let cold = callees(&r, "go");
  assert!(cold.contains("[unresolved] default  (Ambiguous)"), "{cold}");
  r.write(
    "src/opts.rs",
    "pub struct Opts {\n    pub n: u8,\n}\n// edited\n",
  );
  let warm = callees(&r, "go");
  assert_eq!(warm, cold);
  // The impls' own file read again by the update.
  r.write(
    "src/impls.rs",
    "use crate::opts::Opts;\n\
     impl Default for Opts {\n    fn default() -> Self {\n        Opts { n: 0 }\n    }\n}\n\
     impl From<u8> for Opts {\n    fn from(n: u8) -> Self {\n        Opts { n }\n    }\n}\n// edited\n",
  );
  let warm = callees(&r, "go");
  assert_eq!(warm, cold);
}

#[test]
fn a_root_a_glob_use_may_bind_is_decided_as_on_main() {
  // `Settings` is no project type or module: `pub use … as Settings` in
  // `re` names `Config`, and `use crate::re::*;` brings it in, in a
  // module, at the top of a file, in a body or in another file. A path
  // from it is decided as on main. `std::fs::read(..)` and a glob from
  // std still start outside.
  let r = Repo::new();
  project(
    &r,
    "pub mod re {\n    pub use crate::config::Config as Settings;\n}\n\
     pub mod client {\n    use crate::re::*;\n\
     \x20   pub fn caller() {\n        Settings::new();\n    }\n\
     \x20   pub fn reader() {\n        let _ = std::fs::read(\"x\");\n    }\n}\n\
     pub fn body() {\n    use crate::re::*;\n    Settings::new();\n}\n\
     pub mod other;\npub mod top;\n\
     pub mod std_glob {\n    use std::collections::*;\n\
     \x20   pub fn map() {\n        let _: HashMap<u8, u8> = HashMap::new();\n    }\n}\n",
  );
  r.write(
    "src/other.rs",
    "use crate::re::*;\npub fn far() {\n    Settings::new();\n}\n",
  );
  r.write(
    "src/top.rs",
    "pub fn near() {\n    Settings::new();\n}\nuse crate::re::*;\n",
  );
  let out = callers(&r, "Config.new");
  for caller in [
    "src/lib.rs::client::caller",
    "src/lib.rs::body",
    "src/other.rs::far",
    "src/top.rs::near",
  ] {
    assert!(out.contains(caller), "{caller}: {out}");
  }
  let out = callers(&r, "read");
  assert!(!out.contains("reader"), "{out}");
  let out = callees(&r, "map");
  assert!(out.contains("[external] HashMap::new"), "{out}");
}

#[test]
fn a_use_binds_no_path_root_in_a_child_inline_module() {
  // A `use` binds a name in its own module only. `use std::io::Error;` in
  // `mod outer` does not reach `mod inner`, which declares its own
  // `Error`, and `use std::fs as Settings;` at the top of the file does
  // not reach `mod child`: both calls reach the project's `new`, as on
  // main. A child module's own `use` still binds its root.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "#[allow(unused_imports)]\nuse std::fs as Settings;\n\
     mod outer {\n    #[allow(unused_imports)]\n    use std::io::Error;\n\
     \x20   pub mod inner {\n        pub struct Error;\n\
     \x20       impl Error {\n            pub fn new() -> Self {\n                Error\n            }\n        }\n\
     \x20       pub fn caller() {\n            let _ = Error::new();\n        }\n    }\n}\n\
     pub mod child {\n    pub struct Settings;\n\
     \x20   impl Settings {\n        pub fn new() -> Self {\n            Settings\n        }\n    }\n\
     \x20   pub fn maker() {\n        let _ = Settings::new();\n    }\n\
     \x20   pub mod own {\n        use std::fs as Settings;\n\
     \x20       pub fn reader() {\n            let _ = Settings::read(\"x\");\n        }\n    }\n}\n",
  );
  let out = callers(&r, "Error.new");
  assert!(out.contains("src/lib.rs::outer::inner::caller"), "{out}");
  let out = callers(&r, "Settings.new");
  assert!(out.contains("src/lib.rs::child::maker"), "{out}");
  let out = callees(&r, "reader");
  assert!(out.contains("[external] Settings::read"), "{out}");
}

#[test]
fn a_glob_use_of_super_binds_the_parent_module_s_uses() {
  // `use super::*;` in `mod tests` brings in the names the file's `use`s
  // bind, so `PathBuf::from()` there starts at `std`. An item of the
  // module shadows the glob: `mod shadow` declares its own `PathBuf`. A
  // module with no such glob (`mod plain`) is decided as on main.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "use std::path::PathBuf;\npub struct Config;\n\
     impl Config {\n    pub fn from(_: &str) -> Self {\n        Config\n    }\n}\n\
     mod tests {\n    use super::*;\n\
     \x20   pub fn in_tests() {\n        let _ = PathBuf::from(\"x\");\n    }\n\
     \x20   mod shadow {\n        use super::*;\n        pub struct PathBuf;\n\
     \x20       impl PathBuf {\n            pub fn from(_: &str) -> Self {\n                PathBuf\n            }\n        }\n\
     \x20       pub fn in_shadow() {\n            let _ = PathBuf::from(\"x\");\n        }\n    }\n\
     \x20   mod plain {\n        pub fn in_plain() {\n            let _ = PathBuf::from(\"x\");\n        }\n    }\n}\n",
  );
  let out = callees(&r, "in_tests");
  assert!(out.contains("[external] PathBuf::from"), "{out}");
  let out = callees(&r, "in_shadow");
  assert!(!out.contains("[external]"), "{out}");
  let out = callees(&r, "in_plain");
  assert!(!out.contains("[external]"), "{out}");
}

#[test]
fn a_dependencies_table_of_a_tool_makes_no_path_dependency() {
  // `vendor` is a registry dependency. `dependencies = { … }` in
  // `[package.metadata.example]` (and `[package.metadata.tool.dependencies]`)
  // is a tool's table, not Cargo's, so its `path` makes no crate of the
  // project: `vendor::Config::new()` starts outside the project.
  for metadata in [
    "[package.metadata.example]\ndependencies = { vendor = { path = \"unused\" } }\n",
    "[package.metadata.tool.dependencies]\nvendor = { path = \"unused\" }\n",
  ] {
    let r = Repo::new();
    r.write(
      "Cargo.toml",
      &format!("{CARGO}\n[dependencies]\nvendor = \"1\"\n\n{metadata}"),
    );
    r.write(
      "src/lib.rs",
      "pub struct Config;\nimpl Config {\n    pub fn new() -> Self {\n        Config\n    }\n}\n\
       pub fn caller() {\n    let _ = vendor::Config::new();\n}\n",
    );
    let out = callees(&r, "caller");
    assert!(
      out.contains("[external] vendor::Config::new"),
      "{metadata}: {out}"
    );
  }
}
