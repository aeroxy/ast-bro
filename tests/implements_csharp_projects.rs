use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn implementors(dir: &Path, files: &[&str]) -> std::io::Result<Output> {
  Command::new(env!("CARGO_BIN_EXE_ast-bro"))
    .args(["implements", "Root", "--json"])
    .args(files)
    .current_dir(dir)
    .output()
}

fn names(output: Output) -> Vec<String> {
  assert!(
    output.status.success(),
    "{}",
    String::from_utf8_lossy(&output.stderr)
  );
  let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
  let mut names: Vec<_> = report["matches"]
    .as_array()
    .unwrap()
    .iter()
    .map(|entry| entry["name"].as_str().unwrap().to_owned())
    .collect();
  names.sort_unstable();
  names
}

#[cfg(unix)]
#[test]
fn unreadable_csharp_project_directory_does_not_inherit_the_outer_project() {
  use std::os::unix::fs::PermissionsExt;

  let tree = tempfile::tempdir().unwrap();
  let nested = tree.path().join("nested");
  fs::create_dir(&nested).unwrap();
  for (path, content) in [
    ("A.csproj", "<Project />"),
    ("nested/B.csproj", "<Project />"),
    ("A.cs", "class Root {} partial class Joined : Root {}"),
    (
      "nested/B.cs",
      "partial class Joined {} class BChild : Joined {}",
    ),
  ] {
    fs::write(tree.path().join(path), content).unwrap();
  }
  let permissions = fs::metadata(&nested).unwrap().permissions();
  fs::set_permissions(&nested, fs::Permissions::from_mode(0o111)).unwrap();
  let listing = fs::read_dir(&nested);
  let restricted = implementors(tree.path(), &["A.cs", "nested/B.cs"]);
  fs::set_permissions(&nested, permissions).unwrap();

  let unrestricted = implementors(tree.path(), &["A.cs", "nested/B.cs"]).unwrap();
  assert_eq!(names(unrestricted), ["Joined"]);
  if let Err(error) = listing {
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    assert_eq!(names(restricted.unwrap()), ["Joined"]);
  }
}

#[test]
fn equivalent_directory_paths_share_the_csharp_project_identity() {
  let tree = tempfile::tempdir().unwrap();
  fs::create_dir(tree.path().join("nested")).unwrap();
  for (path, content) in [
    ("Application.csproj", "<Project />"),
    ("A.cs", "class Root {} partial class Joined : Root {}"),
    ("B.cs", "partial class Joined {} class Child : Joined {}"),
  ] {
    fs::write(tree.path().join(path), content).unwrap();
  }
  let output = implementors(tree.path(), &["A.cs", "nested/../B.cs"]).unwrap();
  assert_eq!(names(output), ["Child", "Joined"]);
}
