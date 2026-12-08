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
  assert!(out.contains("Config::default  (Exact)"), "{out}");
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
fn a_struct_literal_base_reaches_its_type_s_default() {
  let r = Repo::new();
  trait_project(
    &r,
    "pub fn literal() -> Opts {\n    Opts { a: 5, ..Default::default() }\n}\n",
  );
  let out = callers(&r, "Opts.default");
  assert!(out.contains("src/user.rs::literal  (Exact)"), "{out}");
  let out = callers(&r, "Other.default");
  assert!(!out.contains("literal"), "{out}");
}

#[test]
fn a_self_literal_base_reaches_the_impl_type_s_default() {
  let r = Repo::new();
  trait_project(&r, "");
  let out = callers(&r, "Opts.default");
  assert!(out.contains("Opts::with_a  (Exact)"), "{out}");
}

#[test]
fn a_typed_let_reaches_its_type_s_method() {
  let r = Repo::new();
  trait_project(
    &r,
    "pub fn annotated() -> u8 {\n    let o: Opts = Default::default();\n    o.a\n}\n\
     pub fn converted() -> u8 {\n    let o: Opts = From::from(3u8);\n    o.a\n}\n",
  );
  let out = callers(&r, "Opts.default");
  assert!(out.contains("src/user.rs::annotated  (Exact)"), "{out}");
  let out = callers(&r, "Opts.from");
  assert!(out.contains("src/user.rs::converted  (Exact)"), "{out}");
}

#[test]
fn an_impl_in_another_file_than_its_type_is_reached() {
  let r = Repo::new();
  trait_project(
    &r,
    "pub fn annotated() -> Other {\n    let o: Other = From::from(1u8);\n    o\n}\n",
  );
  r.write(
    "src/conv.rs",
    "use crate::other::Other;\n\
     impl From<u8> for Other {\n    fn from(_: u8) -> Self {\n        Other\n    }\n}\n",
  );
  r.write(
    "src/lib.rs",
    "pub mod conv;\npub mod opts;\npub mod other;\npub mod user;\n",
  );
  let out = callees(&r, "annotated");
  assert!(
    out.contains("src/conv.rs::impl_Other::from  (Exact)"),
    "{out}"
  );
}

#[test]
fn a_tail_or_return_reaches_the_return_type_s_method() {
  let r = Repo::new();
  trait_project(
    &r,
    "pub fn tail() -> Other {\n    Default::default()\n}\n\
     pub fn early(x: bool) -> Opts {\n    if x {\n        return Default::default();\n    }\n    Opts { a: 0, b: 0 }\n}\n",
  );
  let out = callers(&r, "Other.default");
  assert!(out.contains("src/user.rs::tail  (Exact)"), "{out}");
  let out = callers(&r, "Opts.default");
  assert!(out.contains("src/user.rs::early  (Exact)"), "{out}");
  assert!(!out.contains("tail"), "{out}");
}

#[test]
fn a_std_trait_call_without_a_project_type_stays_external() {
  let r = Repo::new();
  trait_project(
    &r,
    "pub fn std_only() -> u8 {\n    let n: u8 = Default::default();\n    n\n}\n\
     pub fn take(o: Opts) -> u8 {\n    o.a\n}\n\
     pub fn argument() -> u8 {\n    take(Default::default())\n}\n\
     pub fn generic<T: Default>() -> T {\n    Default::default()\n}\n",
  );
  for f in ["std_only", "argument", "generic"] {
    let out = callees(&r, f);
    assert!(out.contains("[external] Default::default"), "{f}: {out}");
  }
}

#[test]
fn a_type_from_outside_the_project_does_not_reach_a_project_type_of_its_name() {
  let r = Repo::new();
  trait_project(
    &r,
    "pub fn pathed() -> u8 {\n    let _o: vendor::Opts = Default::default();\n    0\n}\n",
  );
  r.write(
    "src/lib.rs",
    "pub mod opts;\npub mod other;\npub mod user;\npub mod imported;\n",
  );
  r.write(
    "src/imported.rs",
    "use vendor::Opts;\n\
     pub fn bare() -> u8 {\n    let _o: Opts = Default::default();\n    0\n}\n",
  );
  let out = callers(&r, "Opts.default");
  assert!(!out.contains("pathed"), "{out}");
  assert!(!out.contains("bare"), "{out}");
  for f in ["pathed", "bare"] {
    let out = callees(&r, f);
    assert!(out.contains("[external] Default::default"), "{f}: {out}");
  }
}

#[test]
fn a_project_type_through_a_module_path_reaches_its_method() {
  let r = Repo::new();
  trait_project(
    &r,
    "use crate::opts;\nuse crate::opts as o2;\n\
     pub fn by_module() -> u8 {\n    let o: opts::Opts = Default::default();\n    o.a\n}\n\
     pub fn by_alias() -> u8 {\n    let o: o2::Opts = Default::default();\n    o.a\n}\n\
     pub fn by_crate() -> u8 {\n    let o: crate::opts::Opts = Default::default();\n    o.a\n}\n",
  );
  let out = callers(&r, "Opts.default");
  for f in ["by_module", "by_alias", "by_crate"] {
    assert!(
      out.contains(&format!("src/user.rs::{f}  (Exact)")),
      "{f}: {out}"
    );
  }
}

/// Two project modules that each declare an `Opts`, with the calls in
/// `user` written in the crate root. `b`'s `Opts` implements `Default` by
/// hand; `a`'s does so as `a_opts` gives it.
fn two_opts_project(r: &Repo, a_opts: &str, user: &str) {
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    &format!("pub mod a;\npub mod b;\npub mod user;\n{user}"),
  );
  r.write("src/a.rs", a_opts);
  r.write(
    "src/b.rs",
    "pub struct Opts;\n\
     impl Default for Opts {\n    fn default() -> Self {\n        Opts\n    }\n}\n",
  );
}

const BY_PATH: &str = "pub fn by_crate() {\n    let _o: crate::a::Opts = Default::default();\n}\n\
   pub fn by_module() {\n    let _o: a::Opts = Default::default();\n}\n";

const BY_USE: &str = "use crate::a::Opts;\n\
   pub fn by_use() {\n    let _o: Opts = Default::default();\n}\n";

#[test]
fn a_type_s_module_path_picks_the_type_of_that_module() {
  let r = Repo::new();
  two_opts_project(
    &r,
    "pub struct Opts;\n\
     impl Default for Opts {\n    fn default() -> Self {\n        Opts\n    }\n}\n",
    BY_PATH,
  );
  r.write("src/user.rs", BY_USE);
  let out = callers(&r, "src/a.rs::Opts::default");
  for f in ["lib.rs::by_crate", "lib.rs::by_module", "user.rs::by_use"] {
    assert!(out.contains(&format!("src/{f}  (Exact)")), "{f}: {out}");
  }
  let out = callers(&r, "src/b.rs::Opts::default");
  for f in ["by_crate", "by_module", "by_use"] {
    assert!(!out.contains(f), "{f}: {out}");
  }
}

#[test]
fn a_method_of_another_module_s_type_is_not_exact() {
  // `a::Opts` derives `Default`, so its `default` is in no source file.
  let r = Repo::new();
  two_opts_project(&r, "#[derive(Default)]\npub struct Opts;\n", BY_PATH);
  r.write("src/user.rs", BY_USE);
  let out = callers(&r, "src/b.rs::Opts::default");
  for f in ["by_crate", "by_module", "by_use"] {
    assert!(!out.contains(&format!("{f}  (Exact)")), "{f}: {out}");
  }
}

#[test]
fn a_type_re_exported_by_its_module_path_keeps_its_method() {
  let r = Repo::new();
  two_opts_project(&r, "pub use crate::inner::Opts;\n", "pub mod inner;\n");
  r.write(
    "src/inner.rs",
    "pub struct Opts;\n\
     impl Default for Opts {\n    fn default() -> Self {\n        Opts\n    }\n}\n",
  );
  r.write(
    "src/user.rs",
    "pub fn by_crate() {\n    let _o: crate::a::Opts = Default::default();\n}\n",
  );
  // `inner`'s `Opts` is not in module `a`, but the call is not ruled
  // outside the project for that, and it is not given to `b`'s `Opts`.
  let out = callees(&r, "by_crate");
  assert!(!out.contains("[external]"), "{out}");
  assert!(!out.contains("src/b.rs::Opts::default  (Exact)"), "{out}");
}

#[test]
fn a_type_through_a_dependency_named_like_a_project_module_is_not_exact() {
  // In `x.rs`, `vendor::Opts` is the dependency's: the project's module is
  // `crate::vendor`. Which one a path means needs the file's module, so a
  // root that both name gives the call no `Exact` target.
  let r = Repo::new();
  r.write(
    "Cargo.toml",
    "[package]\nname = \"x\"\nversion = \"0.1.0\"\n\n\
     [dependencies]\nvendor = { version = \"1\" } # outside\n",
  );
  r.write(
    "src/lib.rs",
    "pub mod vendor;\npub mod x;\n\
     pub fn at_root() {\n    let _o: vendor::Opts = Default::default();\n}\n",
  );
  r.write(
    "src/vendor.rs",
    "pub struct Opts;\n\
     impl Default for Opts {\n    fn default() -> Self {\n        Opts\n    }\n}\n",
  );
  r.write(
    "src/x.rs",
    "pub fn by_dependency() {\n    let _o: vendor::Opts = Default::default();\n}\n\
     pub fn by_crate() {\n    let _o: crate::vendor::Opts = Default::default();\n}\n",
  );
  let out = callers(&r, "src/vendor.rs::Opts::default");
  assert!(!out.contains("by_dependency  (Exact)"), "{out}");
  assert!(out.contains("src/x.rs::by_crate  (Exact)"), "{out}");
  // At the crate root the path names the project's module: pass C decides,
  // as on main.
  assert!(out.contains("src/lib.rs::at_root  (Inferred)"), "{out}");
  // The update reads the manifests again, as a cold build does.
  r.write("Cargo.toml", CARGO);
  let updated = callers(&r, "src/vendor.rs::Opts::default");
  let cold = r.run(&["callers", "src/vendor.rs::Opts::default", ".", "--rebuild"]);
  assert_eq!(updated, stdout(&cold));
  assert_ne!(updated, out);
}

#[test]
fn a_module_function_does_not_reach_the_expected_type_s_method() {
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
fn a_trait_through_a_module_path_reaches_the_expected_type_s_method() {
  let r = Repo::new();
  trait_project(
    &r,
    "pub fn spelled_out() -> u8 {\n    let o: Opts = std::default::Default::default();\n    o.a\n}\n\
     pub fn rooted() -> Opts {\n    ::core::convert::From::from(3u8)\n}\n",
  );
  let out = callers(&r, "Opts.default");
  assert!(out.contains("src/user.rs::spelled_out  (Exact)"), "{out}");
  let out = callers(&r, "Opts.from");
  assert!(out.contains("src/user.rs::rooted  (Exact)"), "{out}");
}

#[test]
fn a_type_named_without_its_module_is_not_another_module_s_type() {
  // `a::Opts` derives `Default`, so its `default` is in no source file,
  // and `b::Opts` has one. A single name with no `use` of it names a type
  // of the caller's own module, or one a glob brings in.
  let r = Repo::new();
  two_opts_project(
    &r,
    "#[derive(Default)]\npub struct Opts {\n    pub n: u8,\n}\n\
     pub fn same_file() -> Opts {\n    let o: Opts = Default::default();\n    o\n}\n\
     impl Opts {\n    pub fn fresh() -> Self {\n        Self { ..Default::default() }\n    }\n}\n",
    "pub mod glob;\npub mod two_hop;\n",
  );
  r.write(
    "src/glob.rs",
    "use crate::a::*;\n\
     pub fn globbed() -> u8 {\n    let o: Opts = Default::default();\n    o.n\n}\n",
  );
  r.write(
    "src/two_hop.rs",
    "use crate::a as x;\nuse x::Opts;\n\
     pub fn two_hop() -> u8 {\n    let o: Opts = Default::default();\n    o.n\n}\n",
  );
  let out = callers(&r, "src/b.rs::Opts::default");
  for f in ["same_file", "fresh", "globbed", "two_hop"] {
    assert!(!out.contains(&format!("{f}  (Exact)")), "{f}: {out}");
  }
  // A type of the caller's own file with its own `impl` keeps its method.
  r.write(
    "src/a.rs",
    "pub struct Opts;\n\
     impl Default for Opts {\n    fn default() -> Self {\n        Opts\n    }\n}\n\
     pub fn same_file() -> Opts {\n    let o: Opts = Default::default();\n    o\n}\n",
  );
  let out = callees(&r, "same_file");
  assert!(out.contains("src/a.rs::Opts::default  (Exact)"), "{out}");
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
  for f in ["through_facade", "through_use", "through_rename"] {
    let out = callees(&r, f);
    assert!(!out.contains("[external]"), "{f}: {out}");
  }
}

#[test]
fn an_impl_in_another_file_of_a_shared_type_name_is_not_exact() {
  // `imp.rs` implements `Default` for `b::Opts`, but the qn
  // `impl_Opts` does not say which `Opts`: with two types of the name,
  // the call through `a::Opts` is not `Exact` to it. Main left it
  // unresolved; pass C decides.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub mod a;\npub mod b;\npub mod imp;\n\
     pub fn third_file_impl() -> u8 {\n    let o: crate::a::Opts = Default::default();\n    o.n\n}\n",
  );
  r.write(
    "src/a.rs",
    "#[derive(Default)]\npub struct Opts {\n    pub n: u8,\n}\n",
  );
  r.write("src/b.rs", "pub struct Opts {\n    pub n: u8,\n}\n");
  r.write(
    "src/imp.rs",
    "use crate::b::Opts;\nimpl Default for Opts {\n    fn default() -> Self {\n        Opts { n: 1 }\n    }\n}\n",
  );
  let out = callees(&r, "third_file_impl");
  assert!(
    !out.contains("src/imp.rs::impl_Opts::default  (Exact)"),
    "{out}"
  );
}

#[test]
fn a_type_alias_as_the_expected_type_leaves_the_call_to_pass_c() {
  // `Settings` names `Config` through an alias, which the resolver does
  // not follow. The alias is no evidence that the call leaves the
  // project, so `Default::default()` keeps `Config::default` as a
  // possible callee, as on main, and is not `External`.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub struct Config;\nimpl Default for Config {\n    fn default() -> Self {\n        Config\n    }\n}\n\
     pub type Settings = Config;\n\
     pub fn through_alias() -> Settings {\n    Default::default()\n}\n",
  );
  let out = callees(&r, "through_alias");
  assert!(!out.contains("[external] Default::default"), "{out}");
  let out = callers(&r, "Config.default");
  assert!(out.contains("through_alias"), "{out}");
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
  for (caller, target) in [
    ("lock", "src/b.rs::impl_Mutex::new"),
    ("other", "src/b.rs::impl_Error::other"),
    ("used", "src/b.rs::impl_Error::other"),
  ] {
    let out = callees(&r, caller);
    assert!(
      !out.contains(&format!("{target}  (Exact)")),
      "{caller}: {out}"
    );
  }
}

#[test]
fn a_type_through_a_keyword_path_is_decided_like_a_bare_name() {
  // `crate::Opts`, `super::Opts` and `use crate::Opts;` name no module
  // beside the crate root, so the call is decided as for a bare `Opts`:
  // not `Exact` to another module's `Opts`.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub mod b;\npub mod c;\n#[derive(Default)]\npub struct Opts {\n    pub n: u8,\n}\n",
  );
  r.write(
    "src/b.rs",
    "pub struct Opts {\n    pub n: u8,\n}\nimpl Default for Opts {\n    fn default() -> Self {\n        Opts { n: 1 }\n    }\n}\n",
  );
  r.write(
    "src/c.rs",
    "use crate::Opts;\npub fn via_use() -> Opts {\n    Default::default()\n}\n\
     pub fn via_crate() -> u8 {\n    let o: crate::Opts = Default::default();\n    o.n\n}\n\
     pub fn via_super() -> u8 {\n    let o: super::Opts = Default::default();\n    o.n\n}\n",
  );
  for caller in ["via_use", "via_crate", "via_super"] {
    let out = callees(&r, caller);
    assert!(
      !out.contains("src/b.rs::Opts::default  (Exact)"),
      "{caller}: {out}"
    );
  }
}

#[test]
fn an_alias_reads_the_expected_type_for_a_trait_call_only() {
  // `Bytes` aliases `Vec<u8>`: `Vec::new()` is std's, as with `Vec<u8>`
  // written out. Only a call through a trait the project implements
  // (`Default::default()`) reads the alias as possibly a project type.
  let r = Repo::new();
  r.write("Cargo.toml", CARGO);
  r.write(
    "src/lib.rs",
    "pub mod config;\npub type Bytes = Vec<u8>;\n\
     pub fn tail() -> Bytes {\n    Vec::new()\n}\n\
     pub fn typed_let() -> usize {\n    let b: Bytes = Vec::new();\n    b.len()\n}\n",
  );
  r.write(
    "src/config.rs",
    "pub struct Config;\nimpl Config {\n    pub fn new() -> Self { Config }\n}\n",
  );
  for caller in ["tail", "typed_let"] {
    let out = callees(&r, caller);
    assert!(out.contains("[external] Vec::new"), "{caller}: {out}");
  }
}
