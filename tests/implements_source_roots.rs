use std::fs;
use std::process::Command;

#[test]
fn duplicate_qualified_names_prefer_the_closest_source_root() {
  let tree = tempfile::tempdir().unwrap();
  for (dir, file, source) in [
    ("desktop/p", "Root", "interface Root extends Desktop {}"),
    ("desktop/p", "Desktop", "interface Desktop {}"),
    ("mobile/p", "Root", "interface Root extends Mobile {}"),
    ("mobile/p", "Mobile", "interface Mobile {}"),
    (
      "desktop/p",
      "DeskChild",
      "class DeskChild implements Root {}",
    ),
    (
      "mobile/p",
      "MobileChild",
      "class MobileChild implements Root {}",
    ),
    ("shared/p", "Unpinned", "class Unpinned implements Root {}"),
  ] {
    let dir = tree.path().join(dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
      dir.join(format!("{file}.java")),
      format!("package p;\n{source}\n"),
    )
    .unwrap();
  }
  for (target, child, other) in [
    ("p.Desktop", "DeskChild", "MobileChild"),
    ("p.Mobile", "MobileChild", "DeskChild"),
  ] {
    let output = Command::new(env!("CARGO_BIN_EXE_ast-bro"))
      .args(["implements", target, "--json"])
      .arg(tree.path())
      .output()
      .unwrap();
    assert!(output.status.success());
    let doc: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let matches = doc["matches"].as_array().unwrap();
    assert!(
      matches.iter().any(|m| m["name"] == child),
      "{target}: {doc}"
    );
    assert!(
      !matches
        .iter()
        .any(|m| m["name"] == other || m["name"] == "Unpinned"),
      "{target}: {doc}"
    );
    let dropped = doc["ambiguous"].as_array().unwrap();
    assert_eq!(dropped.len(), 1, "{target}: {doc}");
    assert_eq!(dropped[0]["name"], "Unpinned");
    assert_eq!(dropped[0]["candidates"].as_array().unwrap().len(), 2);
  }
  let all = Command::new(env!("CARGO_BIN_EXE_ast-bro"))
    .args(["implements", "p.Root"])
    .arg(tree.path())
    .output()
    .unwrap();
  assert!(all.status.success());
  let matches = String::from_utf8(all.stdout).unwrap();
  assert!(
    matches.contains("DeskChild") && matches.contains("MobileChild"),
    "{matches}"
  );
  let notes = String::from_utf8(all.stderr).unwrap();
  assert!(notes.contains("Narrow the search paths"), "{notes}");
}
