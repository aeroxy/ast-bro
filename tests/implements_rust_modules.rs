use std::{fs, path::Path, process::Command};

fn write(root: &Path, path: &str, source: &str) {
  let path = root.join(path);
  fs::create_dir_all(path.parent().unwrap()).unwrap();
  fs::write(path, source).unwrap();
}

fn children(root: &Path, target: &str) -> Vec<String> {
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
  let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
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
