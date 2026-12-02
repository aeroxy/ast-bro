use std::path::Path;
use std::process::Command;

fn assert_hierarchy(source: &str, script_name: &str, competitor: (&str, &str), imported: &str) {
  let dir = tempfile::tempdir().unwrap();
  let script = dir.path().join(script_name);
  std::fs::create_dir_all(script.parent().unwrap()).unwrap();
  std::fs::write(&script, source).unwrap();
  std::fs::write(dir.path().join(competitor.0), competitor.1).unwrap();

  let imported_matches = query(dir.path(), imported, [competitor.0, script_name]);
  let local_matches = query(dir.path(), "local.Base", [competitor.0, script_name]);
  assert_eq!(
    (imported_matches, local_matches),
    (Ok(vec!["Child".to_string()]), Ok(Vec::new())),
    "The import of {imported} from {script_name} owns the base reference"
  );
}

fn query(dir: &Path, target: &str, paths: [&str; 2]) -> Result<Vec<String>, String> {
  let output = Command::new(env!("CARGO_BIN_EXE_ast-bro"))
    .current_dir(dir)
    .args(["implements", target, "--json"])
    .args(paths)
    .output()
    .unwrap();
  if !output.status.success() {
    return Err(format!(
      "{target}: {}",
      String::from_utf8_lossy(&output.stderr)
    ));
  }
  let document: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
  Ok(
    document["matches"]
      .as_array()
      .unwrap()
      .iter()
      .map(|hit| hit["name"].as_str().unwrap().to_string())
      .collect(),
  )
}

const PYTHON_BASE: (&str, &str) = ("local.py", "class Base: pass\n");
const JAVASCRIPT_BASE: (&str, &str) = ("local.js", "export class Base {}\n");
const PYTHON_SCRIPT: &str =
  "#!/usr/bin/env python3\nfrom dep import Base\nclass Child(Base): pass\n";
const NODE_SCRIPT: &str =
  "#!/usr/bin/env node\nimport { Base } from 'dep';\nclass Child extends Base {}\n";

#[test]
fn an_explicit_python_shebang_selects_the_imported_base() {
  assert_hierarchy(PYTHON_SCRIPT, "script", PYTHON_BASE, "dep.Base");
}

#[test]
fn a_python_extension_selects_the_imported_base() {
  assert_hierarchy(PYTHON_SCRIPT, "script.py", PYTHON_BASE, "dep.Base");
}

#[test]
fn a_nested_python_shebang_selects_the_imported_module() {
  assert_hierarchy(
    "#!/usr/bin/env python3\nfrom dep.api import Base\nclass Child(Base): pass\n",
    "bin/script",
    PYTHON_BASE,
    "dep.api.Base",
  );
}

#[test]
fn an_explicit_node_shebang_selects_the_imported_base() {
  assert_hierarchy(NODE_SCRIPT, "script", JAVASCRIPT_BASE, "dep.Base");
}

#[test]
fn a_javascript_extension_selects_the_imported_base() {
  assert_hierarchy(NODE_SCRIPT, "script.js", JAVASCRIPT_BASE, "dep.Base");
}
