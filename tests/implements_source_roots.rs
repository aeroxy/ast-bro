use std::fs;
use std::process::Command;

fn assert_nearest_base_with_mixed_paths(relative_input: &str) {
  let tree = tempfile::tempdir().unwrap();
  for (path, source) in [
    (
      "desktop/p/Base.java",
      "package p; class DesktopRoot {} public class Base extends DesktopRoot {}",
    ),
    (
      "desktop/p/Child.java",
      "package p; public class Child extends Base {}",
    ),
    (
      "mobile/p/Base.java",
      "package p; class MobileRoot {} public class Base extends MobileRoot {}",
    ),
  ] {
    let file = tree.path().join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, source).unwrap();
  }
  let paths = [
    "desktop/p/Base.java",
    "desktop/p/Child.java",
    "mobile/p/Base.java",
  ];
  let mixed = paths.map(|path| {
    if path == relative_input {
      std::path::PathBuf::from(path)
    } else {
      tree.path().join(path)
    }
  });
  let query = |args: &[&std::path::Path]| {
    ["p.DesktopRoot", "p.MobileRoot"].map(|target| {
      let output = Command::new(env!("CARGO_BIN_EXE_ast-bro"))
        .current_dir(tree.path())
        .args(["implements", target, "--json"])
        .args(args)
        .output()
        .unwrap();
      assert!(
        output.status.success(),
        "{args:?} {target}: {}",
        String::from_utf8_lossy(&output.stderr)
      );
      serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    })
  };
  let shape = |reports: &[serde_json::Value; 2]| {
    reports.each_ref().map(|report| {
      let matches: Vec<String> = report["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["name"].as_str().unwrap().to_owned())
        .collect();
      (matches, report["ambiguous"].as_array().map_or(0, Vec::len))
    })
  };
  let all_relative = query(&paths.map(std::path::Path::new));
  let mixed_report = query(&mixed.each_ref().map(std::path::PathBuf::as_path));
  assert_eq!(
    shape(&all_relative),
    [
      (vec![String::from("Base"), String::from("Child")], 0),
      (vec![String::from("Base")], 0)
    ]
  );
  assert_eq!(
    shape(&mixed_report),
    shape(&all_relative),
    "{mixed:?}: {mixed_report:#?}"
  );
  let child = mixed_report[0]["matches"]
    .as_array()
    .unwrap()
    .iter()
    .find(|m| m["name"] == "Child")
    .unwrap();
  assert_eq!(
    child["path"],
    mixed[1].to_string_lossy().as_ref(),
    "{mixed_report:#?}"
  );
}

#[test]
fn a_relative_base_path_preserves_source_root_proximity() {
  assert_nearest_base_with_mixed_paths("desktop/p/Base.java");
}

#[test]
fn a_relative_child_path_preserves_source_root_proximity() {
  assert_nearest_base_with_mixed_paths("desktop/p/Child.java");
}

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
      matches
        .iter()
        .any(|m| m["name"] == child && m.get("ambiguous").is_none()),
      "{target}: {doc}"
    );
    assert!(
      !matches.iter().any(|m| m["name"] == other),
      "{target}: {doc}"
    );
    // Unpinned sits outside both trees, so only one of the two copies of
    // `p.Root` reaches `target`; it is listed as ambiguous rather than
    // definite or dropped.
    assert!(
      matches
        .iter()
        .any(|m| m["name"] == "Unpinned" && m["ambiguous"] == true),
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
  // Under `implements p.Root`, both copies share the same qualified name and
  // are roots, so Unpinned resolves definitely alongside DeskChild and MobileChild.
  assert!(
    matches.contains("DeskChild")
      && matches.contains("MobileChild")
      && matches.contains("Unpinned")
      && !matches.contains("(Ambiguous)"),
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
    assert!(
      matches
        .iter()
        .any(|m| m["name"] == child && !m["ambiguous"].as_bool().unwrap_or(false)),
      "{report}"
    );
    assert!(!matches.iter().any(|m| m["name"] == other), "{report}");
    assert!(
      matches
        .iter()
        .any(|m| m["name"] == "Shared" && m["ambiguous"].as_bool().unwrap_or(false)),
      "{report}"
    );
    let dropped = report["ambiguous"].as_array().unwrap();
    assert_eq!(dropped.len(), 1, "{report}");
    assert_eq!(dropped[0]["name"], "Shared");
  }

  // Querying `p.Root` directly covers all same-qname copies as one type.
  let root_out = Command::new(env!("CARGO_BIN_EXE_ast-bro"))
    .args(["implements", "p.Root", "--json"])
    .arg(tree.path())
    .output()
    .unwrap();
  assert!(root_out.status.success());
  let root_report: serde_json::Value = serde_json::from_slice(&root_out.stdout).unwrap();
  let mut root_definite: Vec<_> = root_report["matches"]
    .as_array()
    .unwrap()
    .iter()
    .filter(|m| !m["ambiguous"].as_bool().unwrap_or(false))
    .map(|m| m["name"].as_str().unwrap())
    .collect();
  root_definite.sort_unstable();
  assert_eq!(
    root_definite,
    ["DeskChild", "MobileChild", "Shared"],
    "{root_report}"
  );
  assert!(root_report["ambiguous"].is_null(), "{root_report}");
}

#[test]
fn non_partial_type_prefers_its_own_csharp_project_over_nested_project_copy() {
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
      dir.join("model/Root.cs"),
      format!("namespace p {{ public class {base} {{}} public class Root : {base} {{}} }}"),
    )
    .unwrap();
    fs::write(
      dir.join("consumer/Child.cs"),
      format!("namespace p {{ public class {child} : Root {{}} }}"),
    )
    .unwrap();
  }
  for (base, child, other) in [
    ("Desktop", "DeskChild", "MobileChild"),
    ("Mobile", "MobileChild", "DeskChild"),
  ] {
    let output = Command::new(env!("CARGO_BIN_EXE_ast-bro"))
      .args(["implements", base, "--json"])
      .arg(tree.path())
      .output()
      .unwrap();
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let matches = report["matches"].as_array().unwrap();
    assert!(
      matches
        .iter()
        .any(|m| m["name"] == child && !m["ambiguous"].as_bool().unwrap_or(false)),
      "{report}"
    );
    assert!(!matches.iter().any(|m| m["name"] == other), "{report}");
    assert!(report["ambiguous"].is_null(), "{report}");
  }
}

#[test]
fn partial_types_without_a_unique_csharp_project_do_not_merge_their_base_clauses() {
  let tree = tempfile::tempdir().unwrap();
  for manifest in ["Desktop.csproj", "Mobile.csproj"] {
    fs::write(tree.path().join(manifest), "<Project />").unwrap();
  }
  fs::write(
    tree.path().join("First.cs"),
    "public interface IBase {}\npublic partial class Root : IBase {}",
  )
  .unwrap();
  fs::write(
    tree.path().join("Second.cs"),
    "public partial class Root {}",
  )
  .unwrap();
  fs::write(tree.path().join("Child.cs"), "public class Child : Root {}").unwrap();

  // Querying `Root` itself still resolves `Child` definitely (same qualified name = same type).
  let root_out = Command::new(env!("CARGO_BIN_EXE_ast-bro"))
    .args(["implements", "Root", "--json"])
    .arg(tree.path())
    .output()
    .unwrap();
  assert!(root_out.status.success());
  let root_report: serde_json::Value = serde_json::from_slice(&root_out.stdout).unwrap();
  assert_eq!(root_report["matches"][0]["name"], "Child", "{root_report}");
  assert!(
    !root_report["matches"][0]["ambiguous"]
      .as_bool()
      .unwrap_or(false),
    "{root_report}"
  );
  assert!(root_report["ambiguous"].is_null(), "{root_report}");

  // Querying `IBase` keeps the two partial declarations separate under multi-.csproj,
  // so `Child` is marked Ambiguous instead of inheriting `First.cs`'s `: IBase` as definite.
  let base_out = Command::new(env!("CARGO_BIN_EXE_ast-bro"))
    .args(["implements", "IBase", "--json"])
    .arg(tree.path())
    .output()
    .unwrap();
  assert!(base_out.status.success());
  let base_report: serde_json::Value = serde_json::from_slice(&base_out.stdout).unwrap();
  let matches = base_report["matches"].as_array().unwrap();
  assert!(
    matches
      .iter()
      .any(|m| m["name"] == "Root" && !m["ambiguous"].as_bool().unwrap_or(false)),
    "{base_report}"
  );
  assert!(
    matches
      .iter()
      .any(|m| m["name"] == "Child" && m["ambiguous"].as_bool().unwrap_or(false)),
    "{base_report}"
  );
  assert_eq!(
    base_report["ambiguous"][0]["name"], "Child",
    "{base_report}"
  );
}
