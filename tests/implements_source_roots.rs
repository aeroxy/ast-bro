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
    assert!(
      output.status.success(),
      "{}",
      String::from_utf8_lossy(&output.stderr)
    );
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
  assert!(
    all.status.success(),
    "{}",
    String::from_utf8_lossy(&all.stderr)
  );
  let matches = String::from_utf8(all.stdout).unwrap();
  assert!(
    matches.contains("DeskChild") && matches.contains("MobileChild"),
    "{matches}"
  );
  let notes = String::from_utf8(all.stderr).unwrap();
  assert!(notes.contains("Narrow the search paths"), "{notes}");
}

#[test]
fn partial_types_share_their_children_within_each_csharp_project() {
  let tree = tempfile::tempdir().unwrap();
  for (project, base, child) in [
    ("desktop", "Desktop", "DeskChild"),
    ("desktop/mobile", "Mobile", "MobileChild"),
  ] {
    let dir = tree.path().join(project);
    fs::create_dir_all(dir.join("model")).unwrap();
    fs::create_dir_all(dir.join("consumer")).unwrap();
    fs::write(dir.join(format!("{base}.csproj")), "<Project />").unwrap();
    fs::write(
      dir.join("model/Part.cs"),
      format!("namespace p {{ public class {base} {{}} public partial class Root : {base} {{}} }}"),
    )
    .unwrap();
    fs::write(
      dir.join("model/OtherPart.cs"),
      "namespace p { public partial class Root {} }",
    )
    .unwrap();
    fs::write(
      dir.join("consumer/Child.cs"),
      format!("namespace p {{ public class {child} : Root {{}} }}"),
    )
    .unwrap();
  }
  fs::write(
    tree.path().join("Shared.cs"),
    "namespace p { public class Shared : Root {} }",
  )
  .unwrap();
  for (base, child, other) in [
    ("Desktop", "DeskChild", "MobileChild"),
    ("Mobile", "MobileChild", "DeskChild"),
  ] {
    let output = Command::new(env!("CARGO_BIN_EXE_ast-bro"))
      .args(["implements", base, "--json"])
      .arg(tree.path())
      .output()
      .unwrap();
    assert!(
      output.status.success(),
      "{}",
      String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let matches = report["matches"].as_array().unwrap();
    assert!(matches.iter().any(|m| m["name"] == child), "{report}");
    assert!(
      !matches
        .iter()
        .any(|m| m["name"] == other || m["name"] == "Shared"),
      "{report}"
    );
    let dropped = report["ambiguous"].as_array().unwrap();
    assert_eq!(dropped.len(), 1, "{report}");
    assert_eq!(dropped[0]["name"], "Shared");
  }
}

#[test]
fn partial_types_without_a_unique_csharp_project_remain_ambiguous() {
  let tree = tempfile::tempdir().unwrap();
  for manifest in ["Desktop.csproj", "Mobile.csproj"] {
    fs::write(tree.path().join(manifest), "<Project />").unwrap();
  }
  for file in ["First.cs", "Second.cs"] {
    fs::write(tree.path().join(file), "public partial class Root {}").unwrap();
  }
  fs::write(tree.path().join("Child.cs"), "public class Child : Root {}").unwrap();
  let output = Command::new(env!("CARGO_BIN_EXE_ast-bro"))
    .args(["implements", "Root", "--json"])
    .arg(tree.path())
    .output()
    .unwrap();
  assert!(
    output.status.success(),
    "{}",
    String::from_utf8_lossy(&output.stderr)
  );
  let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
  assert!(report["matches"].as_array().unwrap().is_empty(), "{report}");
  assert_eq!(report["ambiguous"][0]["name"], "Child", "{report}");
}
