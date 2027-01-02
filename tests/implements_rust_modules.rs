use std::{fs, path::Path, process::Command};

fn write(root: &Path, path: &str, source: &str) {
  let path = root.join(path);
  fs::create_dir_all(path.parent().unwrap()).unwrap();
  fs::write(path, source).unwrap();
}

fn query_json(root: &Path, target: &str) -> serde_json::Value {
  let out = Command::new(env!("CARGO_BIN_EXE_ast-bro"))
    .args(["implements", target, "--json"])
    .arg(root)
    .output()
    .unwrap();
  assert!(
    out.status.success(),
    "{target}: {}",
    String::from_utf8_lossy(&out.stderr)
  );
  serde_json::from_slice(&out.stdout).unwrap()
}

fn definite_children(root: &Path, target: &str) -> Vec<String> {
  let json = query_json(root, target);
  let mut names: Vec<_> = json["matches"]
    .as_array()
    .unwrap()
    .iter()
    .filter(|m| !m["ambiguous"].as_bool().unwrap_or(false))
    .map(|m| m["name"].as_str().unwrap().to_string())
    .collect();
  names.sort_unstable();
  names
}

fn ambiguous_children(root: &Path, target: &str) -> Vec<String> {
  let json = query_json(root, target);
  let mut names: Vec<_> = json["matches"]
    .as_array()
    .unwrap()
    .iter()
    .filter(|m| m["ambiguous"].as_bool().unwrap_or(false))
    .map(|m| m["name"].as_str().unwrap().to_string())
    .collect();
  names.sort_unstable();
  names
}

fn children(root: &Path, target: &str) -> Vec<String> {
  let json = query_json(root, target);
  let mut names: Vec<_> = json["matches"]
    .as_array()
    .unwrap()
    .iter()
    .map(|m| m["name"].as_str().unwrap().to_string())
    .collect();
  names.sort_unstable();
  names
}

#[test]
fn rust_anchors_select_the_current_parent_or_crate_module() {
  let d = tempfile::tempdir().unwrap();
  write(
    d.path(),
    "lib.rs",
    r"
pub trait Base {}
use super::Base as AboveRoot;
pub struct InvalidImport; impl AboveRoot for InvalidImport {}
pub struct InvalidDirect; impl super::Base for InvalidDirect {}
mod right { pub trait Base {} }
mod left {
  pub trait Base {}
  mod child {
    pub trait Base {}
    use super::Base as Parent;
    use self::Base as Here;
    pub struct BySelfImport; impl Here for BySelfImport {}
    pub struct ByImport; impl Parent for ByImport {}
    pub struct ByParent; impl super::Base for ByParent {}
    pub struct BySelf; impl self::Base for BySelf {}
    pub struct ByCrate; impl crate::right::Base for ByCrate {}
    pub struct ByGrandparent; impl super::super::Base for ByGrandparent {}
  }
}
",
  );
  assert_eq!(children(d.path(), "left.Base"), ["ByImport", "ByParent"]);
  assert_eq!(
    children(d.path(), "left.child.Base"),
    ["BySelf", "BySelfImport"]
  );
  assert_eq!(children(d.path(), "right.Base"), ["ByCrate"]);
  assert_eq!(children(d.path(), "crate::Base"), ["ByGrandparent"]);
}

#[test]
fn rust_anchors_cross_split_modules_only_inside_the_referring_crate() {
  let d = tempfile::tempdir().unwrap();
  for (dir, marker, leaf) in [
    ("server", "ServerOnly", "ServerChild"),
    ("client", "ClientOnly", "ClientChild"),
  ] {
    write(
      d.path(),
      &format!("{dir}/src/lib.rs"),
      "pub mod api; pub mod app;",
    );
    write(
      d.path(),
      &format!("{dir}/src/api/mod.rs"),
      &format!("pub trait Contract {{}}\npub trait {marker} {{}}"),
    );
    write(d.path(), &format!("{dir}/src/app.rs"), "mod inner;");
    let missing = if dir == "server" {
      "pub struct Wrong; impl crate::api::ClientOnly for Wrong {}"
    } else {
      ""
    };
    write(d.path(), &format!("{dir}/src/app/inner.rs"), &format!("use super::super::api::Contract as Selected;\npub struct {leaf}; impl Selected for {leaf} {{}}\n{missing}"));
  }
  assert_eq!(
    children(d.path(), "server.src.api.Contract"),
    ["ServerChild"]
  );
  assert_eq!(
    children(d.path(), "client.src.api.Contract"),
    ["ClientChild"]
  );
  assert_eq!(children(d.path(), "ClientOnly"), Vec::<String>::new());
}

#[test]
fn rust_same_line_imports_keep_their_declaring_module() {
  let d = tempfile::tempdir().unwrap();
  write(d.path(), "lib.rs", "mod left { pub trait Base {} use self::Base as Pick; struct Left; impl Pick for Left {} } mod right { pub trait Base {} use self::Base as Pick; struct Right; impl Pick for Right {} }");
  assert_eq!(children(d.path(), "left.Base"), ["Left"]);
  assert_eq!(children(d.path(), "right.Base"), ["Right"]);
}

#[test]
fn rust_module_paths_follow_a_renamed_module_file_and_its_children() {
  let d = tempfile::tempdir().unwrap();
  write(
    d.path(),
    "lib.rs",
    r#"#[path="storage/contract.rs"] mod api;"#,
  );
  write(
    d.path(),
    "storage/contract.rs",
    "pub trait Base {} mod clients;",
  );
  write(
    d.path(),
    "storage/clients.rs",
    "use super::Base as Parent; struct Client; impl Parent for Client {}",
  );
  assert_eq!(children(d.path(), "crate::api::Base"), ["Client"]);
}

#[test]
fn rust_module_overrides_use_the_directory_of_the_declaring_module() {
  let d = tempfile::tempdir().unwrap();
  for (path, source) in [
    ("lib.rs", "pub mod flat;"),
    (
      "flat.rs",
      r#"
      #[path = "sibling.rs"] pub mod renamed;
      pub mod inline { #[path = "api.rs"] pub mod renamed; }
      #[path = "custom"] pub mod explicit_inline { pub mod api; }
      pub struct Sibling; impl crate::flat::renamed::Contract for Sibling {}
      pub struct Inline; impl crate::flat::inline::renamed::Contract for Inline {}
      pub struct ExplicitInline; impl crate::flat::explicit_inline::api::Contract for ExplicitInline {}
    "#,
    ),
    ("sibling.rs", "pub trait Contract {}"),
    ("flat/inline/api.rs", "pub trait Contract {}"),
    ("custom/api.rs", "pub trait Contract {}"),
  ] {
    write(d.path(), path, source);
  }
  assert_eq!(children(d.path(), "sibling.Contract"), ["Sibling"]);
  assert_eq!(children(d.path(), "flat.inline.api.Contract"), ["Inline"]);
  assert_eq!(
    children(d.path(), "custom.api.Contract"),
    ["ExplicitInline"]
  );
}

#[test]
fn rust_path_literals_resolve_to_the_walked_file_and_keep_its_child_modules() {
  let d = tempfile::tempdir().unwrap();
  for (path, source) in [
    (
      "lib.rs",
      r##"
      //! Crate-level documentation.
      /*! More crate documentation. */
      /// Module-level documentation.
      #[allow(dead_code)]
      #[path = r#"raw  dir/api.rs"#] pub mod raw;
      #[path = "esc\x61ped/api.rs"] pub mod escaped;
      #[path = "raw  dir/../normalized/api.rs"] pub mod normalized;
      pub struct Raw; impl crate::raw::child::Contract for Raw {}
      pub struct Escaped; impl crate::escaped::child::Contract for Escaped {}
      pub struct Normalized; impl crate::normalized::child::Contract for Normalized {}
    "##,
    ),
    ("raw  dir/api.rs", "pub mod child;"),
    ("raw  dir/child.rs", "pub trait Contract {}"),
    ("escaped/api.rs", "pub mod child;"),
    ("escaped/child.rs", "pub trait Contract {}"),
    ("normalized/api.rs", "pub mod child;"),
    ("normalized/child.rs", "pub trait Contract {}"),
  ] {
    write(d.path(), path, source);
  }
  assert_eq!(
    children(d.path(), "Contract"),
    ["Escaped", "Normalized", "Raw"]
  );
  assert_eq!(children(d.path(), "escaped.child.Contract"), ["Escaped"]);
  assert_eq!(
    children(d.path(), "normalized.child.Contract"),
    ["Normalized"]
  );
}

#[cfg(unix)]
#[test]
fn rust_symlinked_modules_resolve_children_from_the_declared_module_directory() {
  let d = tempfile::tempdir().unwrap();
  for (path, source) in [
    (
      "lib.rs",
      r"
      pub mod flat;
      pub mod nested;
      pub struct Flat; impl crate::flat::Base for Flat {}
      pub struct Nested; impl crate::nested::Base for Nested {}
      pub struct FlatChild; impl crate::flat::child::Contract for FlatChild {}
      pub struct NestedChild; impl crate::nested::child::Contract for NestedChild {}
    ",
    ),
    ("shared/flat_source.rs", "pub trait Base {} pub mod child;"),
    (
      "shared/nested_source.rs",
      "pub trait Base {} pub mod child;",
    ),
    ("flat/child.rs", "pub trait Contract {}"),
    ("nested/child.rs", "pub trait Contract {}"),
  ] {
    write(d.path(), path, source);
  }
  std::os::unix::fs::symlink("shared/flat_source.rs", d.path().join("flat.rs")).unwrap();
  std::os::unix::fs::symlink("../shared/nested_source.rs", d.path().join("nested/mod.rs")).unwrap();
  assert_eq!(children(d.path(), "Base"), ["Flat", "Nested"]);
  assert_eq!(children(d.path(), "shared.flat_source.Base"), ["Flat"]);
  assert_eq!(children(d.path(), "shared.nested_source.Base"), ["Nested"]);
  assert_eq!(children(d.path(), "Contract"), ["FlatChild", "NestedChild"]);
  assert_eq!(
    children(d.path(), "crate::flat::child::Contract"),
    ["FlatChild"]
  );
  assert_eq!(
    children(d.path(), "crate::nested::child::Contract"),
    ["NestedChild"]
  );
}

#[test]
fn rust_library_uses_the_configured_crate_root() {
  let d = tempfile::tempdir().unwrap();
  for (path, source) in [
    (
      "Cargo.toml",
      "[package]\nname = 'probe'\nversion = '0.1.0'\n[lib]\npath = 'code/start.rs'\n",
    ),
    (
      "code/start.rs",
      "#[path = \"api_impl.rs\"] pub mod api; pub mod consumer;",
    ),
    ("code/api_impl.rs", "pub trait Base {}"),
    (
      "code/consumer.rs",
      "pub struct Child; impl crate::api::Base for Child {}",
    ),
  ] {
    write(d.path(), path, source);
  }
  assert_eq!(children(d.path(), "Base"), ["Child"]);
}

#[test]
fn rust_configured_binary_keeps_its_own_crate_root_beside_a_library() {
  let d = tempfile::tempdir().unwrap();
  for (path, source) in [
    ("Cargo.toml", "[package]\nname = 'probe'\nversion = '0.1.0'\n[[bin]]\nname = 'other'\npath = 'code/start.rs'\n"),
    ("src/lib.rs", "pub mod api { pub trait Base {} } pub struct Library; impl crate::api::Base for Library {}"),
    ("code/start.rs", "#[path = \"api_impl.rs\"] mod api; mod consumer; fn main() {}"),
    ("code/api_impl.rs", "pub trait Base {}"),
    ("code/consumer.rs", "pub struct Binary; impl crate::api::Base for Binary {}"),
  ] {
    write(d.path(), path, source);
  }
  assert_eq!(children(d.path(), "api_impl.Base"), ["Binary"]);
  assert_eq!(children(d.path(), "lib.api.Base"), ["Library"]);
}

#[test]
fn rust_module_named_lib_belongs_to_the_crate_that_declares_it() {
  let d = tempfile::tempdir().unwrap();
  for (path, source) in [
    (
      "Cargo.toml",
      "[package]\nname = 'probe'\nversion = '0.1.0'\n",
    ),
    ("src/lib.rs", "#[path = \"storage/lib.rs\"] mod api;"),
    (
      "src/storage/lib.rs",
      "pub trait Root {} pub struct Child; impl crate::api::Root for Child {}",
    ),
  ] {
    write(d.path(), path, source);
  }
  assert_eq!(children(d.path(), "Root"), ["Child"]);
}

#[test]
fn rust_disabled_binary_discovery_keeps_bin_files_in_the_library() {
  let d = tempfile::tempdir().unwrap();
  for (path, source) in [
    (
      "Cargo.toml",
      "[package]\nname = 'probe'\nversion = '0.1.0'\nautobins = false\n",
    ),
    ("src/lib.rs", "mod bin;"),
    (
      "src/bin/mod.rs",
      "pub trait Base {} pub struct Child; impl crate::bin::Base for Child {}",
    ),
  ] {
    write(d.path(), path, source);
  }
  assert_eq!(children(d.path(), "Base"), ["Child"]);
}

#[test]
fn rust_named_binary_without_path_still_uses_its_conventional_root() {
  let d = tempfile::tempdir().unwrap();
  for (path, source) in [
    ("Cargo.toml", "[package]\nname = 'probe'\nversion = '0.1.0'\nautobins = false\n[[bin]]\nname = 'chosen'\n"),
    ("src/bin/chosen/main.rs", "#[path = \"api_impl.rs\"] mod api; struct Child; impl crate::api::Base for Child {} fn main() {}"),
    ("src/bin/chosen/api_impl.rs", "pub trait Base {}"),
  ] {
    write(d.path(), path, source);
  }
  assert_eq!(children(d.path(), "Base"), ["Child"]);
}

#[test]
fn rust_disabled_library_discovery_keeps_lib_files_in_the_binary() {
  let d = tempfile::tempdir().unwrap();
  for (path, source) in [
    (
      "Cargo.toml",
      "[package]\nname = 'probe'\nversion = '0.1.0'\nautolib = false\n",
    ),
    (
      "src/main.rs",
      "#[path = \"lib.rs\"] mod library_code; fn main() {}",
    ),
    (
      "src/lib.rs",
      "pub trait Base {} pub struct Child; impl crate::library_code::Base for Child {}",
    ),
  ] {
    write(d.path(), path, source);
  }
  assert_eq!(children(d.path(), "Base"), ["Child"]);
}

#[test]
fn rust_rooted_reference_from_a_shared_file_is_marked_ambiguous() {
  let d = tempfile::tempdir().unwrap();
  for (root, subtype) in [("a", "OnlyA"), ("b", "OnlyB"), ("c", "OnlyC")] {
    write(
      d.path(),
      &format!("{root}/lib.rs"),
      &format!(
        "#[path = \"../shared.rs\"] mod shared; pub trait Contract {{}} \
         pub struct {subtype}; impl crate::Contract for {subtype} {{}}"
      ),
    );
  }
  write(
    d.path(),
    "shared.rs",
    "pub struct Shared; impl crate::Contract for Shared {}",
  );
  assert_eq!(
    definite_children(d.path(), "crate::Contract"),
    ["OnlyA", "OnlyB", "OnlyC"]
  );
  assert_eq!(ambiguous_children(d.path(), "crate::Contract"), ["Shared"]);
}

fn assert_rust_library_path_with_hash(manifest: &str) {
  let d = tempfile::tempdir().unwrap();
  for (path, source) in [
    ("Cargo.toml", manifest),
    ("code/a#b.rs", "#[path = \"real.rs\"] mod api; mod child;"),
    ("code/real.rs", "pub trait Base {}"),
    (
      "code/child.rs",
      "pub struct Child; impl crate::api::Base for Child {}",
    ),
  ] {
    write(d.path(), path, source);
  }
  assert_eq!(children(d.path(), "Base"), ["Child"]);
}

#[test]
fn rust_library_path_preserves_hashes_in_toml_strings() {
  assert_rust_library_path_with_hash(
    "[package]\nname = 'probe'\nversion = '0.1.0'\n[lib]\npath = 'code/a#b.rs' # root\n",
  );
}

#[test]
fn rust_library_path_decodes_basic_toml_string_escapes() {
  assert_rust_library_path_with_hash(
    "[package]\nname = 'probe'\nversion = '0.1.0'\n[lib]\npath = \"code/a\\u0023b.rs\"\n",
  );
}

#[test]
fn rust_cfg_duplicate_mod_declaration_keeps_module_identity() {
  let d = tempfile::tempdir().unwrap();
  write(
    d.path(),
    "src/lib.rs",
    "#[cfg(feature = \"a\")]\npub mod api;\n#[cfg(not(feature = \"a\"))]\nmod api;\nmod child;\n",
  );
  write(d.path(), "src/api.rs", "pub trait Base {}\n");
  write(
    d.path(),
    "src/child.rs",
    "use crate::api::Base;\npub struct Child;\nimpl Base for Child {}\n",
  );
  assert_eq!(definite_children(d.path(), "Base"), ["Child"]);
  assert_eq!(definite_children(d.path(), "crate::api::Base"), ["Child"]);
}

#[test]
fn rust_shared_module_across_lib_and_main_resolves_when_crates_agree() {
  let d = tempfile::tempdir().unwrap();
  write(
    d.path(),
    "Cargo.toml",
    "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
  );
  write(d.path(), "src/lib.rs", "pub mod api;\nmod c;\n");
  write(d.path(), "src/main.rs", "mod api;\nmod c;\nfn main() {}\n");
  write(d.path(), "src/api.rs", "pub trait Base {}\n");
  write(
    d.path(),
    "src/c.rs",
    "use crate::api::Base;\npub struct K;\nimpl Base for K {}\npub struct K2;\nimpl crate::api::Base for K2 {}\n",
  );
  assert_eq!(definite_children(d.path(), "Base"), ["K", "K2"]);
  assert_eq!(definite_children(d.path(), "crate::api::Base"), ["K", "K2"]);
}

#[test]
fn rust_tests_and_examples_targets_act_as_crate_roots() {
  let d = tempfile::tempdir().unwrap();
  write(
    d.path(),
    "Cargo.toml",
    "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
  );
  write(d.path(), "src/lib.rs", "pub fn ok() {}\n");
  write(d.path(), "tests/common.rs", "pub trait Helper {}\n");
  write(
    d.path(),
    "tests/integration.rs",
    "mod common;\nuse crate::common::Helper;\nstruct T;\nimpl Helper for T {}\n",
  );
  write(
    d.path(),
    "examples/demo.rs",
    "pub trait Ex {}\nstruct A;\nimpl self::Ex for A {}\nmod sub {\n  struct B;\n  impl super::Ex for B {}\n}\n",
  );
  assert_eq!(definite_children(d.path(), "Helper"), ["T"]);
  assert_eq!(definite_children(d.path(), "Ex"), ["A", "B"]);
}

#[test]
fn rust_explicit_test_bench_and_build_targets_act_as_crate_roots() {
  let d = tempfile::tempdir().unwrap();
  write(
    d.path(),
    "Cargo.toml",
    "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nautotests = false\nautobenches = false\n\n[[test]]\nname = \"it\"\n\n[[bench]]\nname = \"custom_bench\"\npath = \"custom/b.rs\"\n",
  );
  write(d.path(), "src/lib.rs", "pub fn ok() {}\n");
  write(d.path(), "tests/helper.rs", "pub trait TestBase {}\n");
  write(
    d.path(),
    "tests/it.rs",
    "mod helper;\nuse crate::helper::TestBase;\nstruct FromTest;\nimpl TestBase for FromTest {}\n",
  );
  write(d.path(), "custom/h.rs", "pub trait BenchBase {}\n");
  write(
    d.path(),
    "custom/b.rs",
    "mod h;\nuse crate::h::BenchBase;\nstruct FromBench;\nimpl BenchBase for FromBench {}\n",
  );
  write(d.path(), "build_dep.rs", "pub trait BuildBase {}\n");
  write(
    d.path(),
    "build.rs",
    "mod build_dep;\nuse crate::build_dep::BuildBase;\nstruct FromBuild;\nimpl BuildBase for FromBuild {}\nfn main() {}\n",
  );
  assert_eq!(definite_children(d.path(), "TestBase"), ["FromTest"]);
  assert_eq!(definite_children(d.path(), "BenchBase"), ["FromBench"]);
  assert_eq!(definite_children(d.path(), "BuildBase"), ["FromBuild"]);
}

#[test]
fn rust_derive_macro_reexport_does_not_hide_local_trait_and_child_mod_path_resolves() {
  let d = tempfile::tempdir().unwrap();
  write(
    d.path(),
    "Cargo.toml",
    "[package]\nname = \"zero\"\nversion = \"0.1.0\"\n",
  );
  write(
    d.path(),
    "src/lib.rs",
    "pub use base_derive::Base;\npub trait Base {}\npub struct U;\nimpl Base for U {}\nmod a;\nmod b;\n",
  );
  write(
    d.path(),
    "src/a.rs",
    "mod private { pub trait Sealed {} }\npub struct A;\nimpl private::Sealed for A {}\n",
  );
  write(
    d.path(),
    "src/b.rs",
    "mod private { pub trait Sealed {} }\npub struct B;\nimpl private::Sealed for B {}\n",
  );
  assert_eq!(definite_children(d.path(), "Base"), ["U"]);
  assert_eq!(definite_children(d.path(), "Sealed"), ["A", "B"]);
}

#[test]
fn rust_foreign_impl_placeholder_and_opposite_cfg_traits_and_cfg_attr_path_resolve() {
  let d = tempfile::tempdir().unwrap();
  write(
    d.path(),
    "Cargo.toml",
    "[package]\nname = \"probe\"\nversion = \"0.1.0\"\n",
  );
  write(
    d.path(),
    "src/lib.rs",
    "pub trait Value {}\npub struct A;\nimpl Value for A {}\nimpl Value for u8 {}\nimpl Value for ext::Value {}\n\n#[cfg(unix)]\npub trait Dual {}\n#[cfg(not(unix))]\npub trait Dual: Send {}\npub struct K;\nimpl Dual for K {}\n\n#[cfg_attr(unix, path = \"unix_imp.rs\")]\n#[cfg_attr(not(unix), path = \"other_imp.rs\")]\nmod imp;\nmod user;\n",
  );
  write(d.path(), "src/unix_imp.rs", "pub trait Platform {}\n");
  write(
    d.path(),
    "src/other_imp.rs",
    "pub trait Platform: Send {}\n",
  );
  write(
    d.path(),
    "src/user.rs",
    "use crate::imp::Platform;\npub struct P;\nimpl Platform for P {}\n",
  );
  assert_eq!(
    definite_children(d.path(), "Value"),
    ["A", "impl_ext::Value", "impl_u8"]
  );
  assert_eq!(definite_children(d.path(), "Dual"), ["K"]);
  assert_eq!(definite_children(d.path(), "Platform"), ["P"]);
  assert_eq!(definite_children(d.path(), "crate::imp::Platform"), ["P"]);
  assert_eq!(ambiguous_children(d.path(), "Dual"), Vec::<String>::new());
  assert_eq!(
    ambiguous_children(d.path(), "Platform"),
    Vec::<String>::new()
  );
  // Narrowing to one `#[cfg_attr]` file leaves only a subset of the SameType
  // pair in `roots`, so `P` is surfaced as Ambiguous rather than definite or dropped.
  assert_eq!(
    definite_children(d.path(), "unix_imp.Platform"),
    Vec::<String>::new()
  );
  assert_eq!(ambiguous_children(d.path(), "unix_imp.Platform"), ["P"]);
}

#[test]
fn rust_single_cfg_attr_path_keeps_default_module_and_raw_ident_mod_finds_file() {
  let d = tempfile::tempdir().unwrap();
  write(
    d.path(),
    "Cargo.toml",
    "[package]\nname = \"probe\"\nversion = \"0.1.0\"\n",
  );
  write(
    d.path(),
    "src/lib.rs",
    "pub trait Base {}\n#[cfg_attr(windows, path = \"win.rs\")]\nmod imp;\nmod r#impl;\npub struct User;\nimpl crate::imp::OnlyDefault for User {}\npub struct RawUser;\nimpl crate::r#impl::RawTrait for RawUser {}\n",
  );
  write(
    d.path(),
    "src/imp.rs",
    "use crate::Base;\npub trait OnlyDefault {}\npub struct UnixImp;\nimpl Base for UnixImp {}\n",
  );
  write(
    d.path(),
    "src/win.rs",
    "use crate::Base;\npub struct WinImp;\nimpl Base for WinImp {}\n",
  );
  write(d.path(), "src/impl.rs", "pub trait RawTrait {}\n");
  assert_eq!(definite_children(d.path(), "Base"), ["UnixImp", "WinImp"]);
  assert_eq!(definite_children(d.path(), "OnlyDefault"), ["User"]);
  assert_eq!(definite_children(d.path(), "RawTrait"), ["RawUser"]);
}

// ---- PR #348 review regressions: pub use re-exports, own-crate / workspace imports,
//      macro-declared mod (Ambiguous), and stdlib/external isolation ----

#[test]
fn rust_pub_use_reexports_resolve_direct_aliased_glob_module_and_chained() {
  let d = tempfile::tempdir().unwrap();
  write(
    d.path(),
    "Cargo.toml",
    "[package]\nname = \"mini-tokio\"\nversion = \"0.1.0\"\n",
  );
  write(
    d.path(),
    "src/lib.rs",
    r"
pub mod io;
pub mod prelude;
pub mod aliased;
pub mod globbed;
pub mod chained;
pub mod consumer;
pub mod private_hop;
pub mod cycle_a;
pub mod cycle_b;
",
  );
  write(d.path(), "src/io/async_read.rs", "pub trait AsyncRead {}\n");
  write(
    d.path(),
    "src/io/mod.rs",
    "mod async_read;\npub use self::async_read::AsyncRead;\n",
  );
  write(d.path(), "src/prelude.rs", "pub use crate::io::*;\n");
  write(
    d.path(),
    "src/aliased.rs",
    "pub(crate) use crate::io::AsyncRead as ReadAlias;\n",
  );
  write(
    d.path(),
    "src/globbed.rs",
    "pub use crate::io as public_io;\n",
  );
  write(
    d.path(),
    "src/chained.rs",
    "pub(super) use crate::aliased::ReadAlias as DeepRead;\n",
  );
  write(
    d.path(),
    "src/private_hop.rs",
    "use crate::io::AsyncRead;\n",
  );
  write(d.path(), "src/cycle_a.rs", "pub use crate::cycle_b::*;\n");
  write(d.path(), "src/cycle_b.rs", "pub use crate::cycle_a::*;\n");
  write(
    d.path(),
    "src/consumer.rs",
    r"
use crate::io::{self, AsyncRead};
use crate::aliased::ReadAlias;
use crate::chained::DeepRead;
use crate::globbed::public_io;

pub struct Direct;
impl AsyncRead for Direct {}

pub struct ViaSelfUse;
impl io::AsyncRead for ViaSelfUse {}

pub struct ViaAlias;
impl ReadAlias for ViaAlias {}

pub struct ViaModuleReexport;
impl public_io::AsyncRead for ViaModuleReexport {}

pub struct ViaChain;
impl DeepRead for ViaChain {}

pub struct ViaInlineGlob;
mod inner_glob {
  use crate::prelude::*;
  pub struct FromGlob;
  impl AsyncRead for FromGlob {}
}

// Private `use` in `private_hop` is NOT a re-export and must not match.
pub struct NotReexported;
impl crate::private_hop::AsyncRead for NotReexported {}

// Cycle in `pub use` must terminate cleanly without false matches.
pub struct ThroughCycle;
impl crate::cycle_a::AsyncRead for ThroughCycle {}
",
  );

  let expected = [
    "Direct",
    "FromGlob",
    "ViaAlias",
    "ViaChain",
    "ViaModuleReexport",
    "ViaSelfUse",
  ];
  for target in [
    "AsyncRead",
    "crate::io::AsyncRead",
    "crate::io::async_read::AsyncRead",
    "crate::prelude::AsyncRead",
    "crate::aliased::ReadAlias",
    "crate::chained::DeepRead",
    "crate::globbed::public_io::AsyncRead",
    "mini_tokio::io::AsyncRead",
    "io::AsyncRead",
  ] {
    assert_eq!(definite_children(d.path(), target), expected, "{target}");
    assert_eq!(
      ambiguous_children(d.path(), target),
      Vec::<String>::new(),
      "{target}"
    );
  }
}

#[test]
fn rust_own_library_and_workspace_crate_imports_resolve_across_targets() {
  let d = tempfile::tempdir().unwrap();
  write(
    d.path(),
    "Cargo.toml",
    "[workspace]\nmembers = [\"crates/my-core\", \"crates/my-app\"]\n",
  );
  write(
    d.path(),
    "crates/my-core/Cargo.toml",
    "[package]\nname = \"my-core\"\nversion = \"0.1.0\"\n",
  );
  write(
    d.path(),
    "crates/my-core/src/lib.rs",
    "mod io;\npub use io::AsyncRead;\npub mod prelude { pub use crate::io::AsyncRead; }\n",
  );
  write(
    d.path(),
    "crates/my-core/src/io.rs",
    "pub trait AsyncRead {}\n",
  );
  write(
    d.path(),
    "crates/my-core/src/main.rs",
    "use my_core::AsyncRead;\nstruct BinReader;\nimpl AsyncRead for BinReader {}\nfn main() {}\n",
  );
  write(
    d.path(),
    "crates/my-core/tests/it.rs",
    "use my_core::AsyncRead;\nstruct TestReader;\nimpl AsyncRead for TestReader {}\n",
  );
  write(
    d.path(),
    "crates/my-core/examples/ex.rs",
    "use my_core::prelude::*;\nstruct ExReader;\nimpl AsyncRead for ExReader {}\nfn main() {}\n",
  );
  write(
    d.path(),
    "crates/my-core/benches/b.rs",
    "struct BenchReader;\nimpl my_core::AsyncRead for BenchReader {}\nfn main() {}\n",
  );
  write(
    d.path(),
    "crates/my-app/Cargo.toml",
    "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n[lib]\nname = \"custom_app_lib\"\n",
  );
  write(
    d.path(),
    "crates/my-app/src/lib.rs",
    "pub use ::my_core::AsyncRead;\npub struct WorkspaceReader;\nimpl my_core::AsyncRead for WorkspaceReader {}\n",
  );
  write(
    d.path(),
    "crates/my-app/tests/reexported.rs",
    "use custom_app_lib::AsyncRead;\nstruct ViaCustomLibName;\nimpl AsyncRead for ViaCustomLibName {}\n",
  );

  let expected = [
    "BenchReader",
    "BinReader",
    "ExReader",
    "TestReader",
    "ViaCustomLibName",
    "WorkspaceReader",
  ];
  assert_eq!(definite_children(d.path(), "AsyncRead"), expected);
  assert_eq!(definite_children(d.path(), "my_core::AsyncRead"), expected);
  assert_eq!(
    definite_children(d.path(), "custom_app_lib::AsyncRead"),
    expected
  );
  assert_eq!(
    ambiguous_children(d.path(), "AsyncRead"),
    Vec::<String>::new()
  );
}

#[test]
fn rust_macro_declared_mod_and_macro_reexport_surface_as_ambiguous_instead_of_dropping() {
  let d = tempfile::tempdir().unwrap();
  write(
    d.path(),
    "Cargo.toml",
    "[package]\nname = \"macro-tokio\"\nversion = \"0.1.0\"\n",
  );
  // Tokio-style `cfg_io! { pub mod io; }` hides `io` from static `mod` walking.
  write(
    d.path(),
    "src/lib.rs",
    "cfg_io! {\n  pub mod io;\n}\npub mod net;\npub mod facade;\n",
  );
  write(
    d.path(),
    "src/io/mod.rs",
    "mod async_read;\npub use self::async_read::AsyncRead;\n",
  );
  write(
    d.path(),
    "src/io/async_read.rs",
    "pub trait AsyncRead {}\npub struct LocalReader;\nimpl AsyncRead for LocalReader {}\n",
  );
  write(
    d.path(),
    "src/io/util/buf_reader.rs",
    "use crate::io::AsyncRead;\npub struct BufReader;\nimpl AsyncRead for BufReader {}\n",
  );
  write(
    d.path(),
    "src/net.rs",
    "use crate::io::AsyncRead;\npub struct TcpStream;\nimpl AsyncRead for TcpStream {}\n",
  );
  write(
    d.path(),
    "src/facade.rs",
    "cfg_io! { pub use crate::io::AsyncRead; }\n",
  );
  write(
    d.path(),
    "tests/t.rs",
    "use macro_tokio::io::AsyncRead;\nstruct IntegrationReader;\nimpl AsyncRead for IntegrationReader {}\nstruct FacadeReader;\nimpl macro_tokio::facade::AsyncRead for FacadeReader {}\n",
  );

  // `LocalReader` is in the same file/module as `pub trait AsyncRead`, so it stays definite.
  assert_eq!(definite_children(d.path(), "AsyncRead"), ["LocalReader"]);
  // None of the macro-hidden implementors are silently dropped: all appear as Ambiguous.
  assert_eq!(
    ambiguous_children(d.path(), "AsyncRead"),
    [
      "BufReader",
      "FacadeReader",
      "IntegrationReader",
      "TcpStream"
    ]
  );
}

#[test]
fn rust_stdlib_and_external_crates_do_not_falsely_collide_with_local_traits() {
  let d = tempfile::tempdir().unwrap();
  write(
    d.path(),
    "Cargo.toml",
    "[package]\nname = \"isolated\"\nversion = \"0.1.0\"\n",
  );
  write(
    d.path(),
    "src/lib.rs",
    r"
pub mod local;
pub mod consumer;
",
  );
  write(
    d.path(),
    "src/local.rs",
    "pub trait Index {}\npub trait Clone {}\npub trait Serialize {}\n",
  );
  write(
    d.path(),
    "src/consumer.rs",
    r"
use std::ops::Index;
use serde::Serialize;

pub struct StdIndex;
impl Index<usize> for StdIndex {}

pub struct StdQualIndex;
impl std::ops::Index<usize> for StdQualIndex {}

pub struct CoreClone;
impl core::clone::Clone for CoreClone {}

pub struct PreludeClone;
impl Clone for PreludeClone {}

pub struct ExtSerde;
impl Serialize for ExtSerde {}

pub struct LocalImpl;
impl crate::local::Index for LocalImpl {}
",
  );

  assert_eq!(definite_children(d.path(), "Index"), ["LocalImpl"]);
  assert_eq!(ambiguous_children(d.path(), "Index"), Vec::<String>::new());
  assert_eq!(definite_children(d.path(), "Clone"), Vec::<String>::new());
  assert_eq!(ambiguous_children(d.path(), "Clone"), Vec::<String>::new());
  assert_eq!(
    definite_children(d.path(), "Serialize"),
    Vec::<String>::new()
  );
  assert_eq!(
    ambiguous_children(d.path(), "Serialize"),
    Vec::<String>::new()
  );
  assert_eq!(
    definite_children(d.path(), "std::ops::Index"),
    ["StdIndex", "StdQualIndex"]
  );
}
