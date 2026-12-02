use std::fs;
use std::process::Command;

#[test]
fn a_python_relative_binding_uses_the_same_identity_for_mixed_input_spellings() {
  let dir = tempfile::tempdir().unwrap();
  fs::write(dir.path().join("base.py"), "class Base: pass\n").unwrap();
  fs::write(
    dir.path().join("child.py"),
    "from .base import Base\nclass Child(Base): pass\n",
  )
  .unwrap();
  let absolute = dir.path().join("child.py");
  let mut queries = Vec::new();
  for child in ["child.py", "./child.py", absolute.to_str().unwrap()] {
    let output = Command::new(env!("CARGO_BIN_EXE_ast-bro"))
      .current_dir(dir.path())
      .args(["implements", "base.Base", "--json", "base.py", child])
      .output()
      .unwrap();
    let result: serde_json::Value =
      serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
          "{child}: {error}: {}",
          String::from_utf8_lossy(&output.stderr)
        )
      });
    queries.push((output.status.code(), result["matches"][0]["name"].clone()));
  }
  assert_eq!(queries, vec![(Some(0), serde_json::json!("Child")); 3]);
}
