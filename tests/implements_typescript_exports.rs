mod common;

use common::{stderr, Repo};
use serde_json::Value;

fn children(repo: &Repo, target: &str, paths: &[&str]) -> Vec<String> {
  let mut args = vec!["implements", target, "--json"];
  args.extend_from_slice(paths);
  let out = repo.run(&args);
  assert!(out.status.success(), "{args:?}: {}", stderr(&out));
  let json: Value = serde_json::from_slice(&out.stdout).unwrap();
  let mut names: Vec<_> = json["matches"]
    .as_array()
    .unwrap()
    .iter()
    .map(|entry| entry["name"].as_str().unwrap().to_owned())
    .collect();
  names.sort();
  names
}

#[test]
fn a_named_export_alias_selects_the_local_type_it_names() {
  let repo = Repo::new();
  repo.write(
    "facade.ts",
    "export class Local {}\nclass Base {}\nexport { Local as Base };",
  );
  repo.write(
    "child.ts",
    "import { Base } from './facade';\nexport class Child extends Base {}",
  );

  assert_eq!(
    (
      children(&repo, "facade.Local", &["."]),
      children(&repo, "facade.Base", &["."])
    ),
    (vec![String::from("Child")], vec![])
  );
}

#[test]
fn a_named_reexport_selects_its_original_declaration() {
  let repo = Repo::new();
  repo.write("actual.ts", "export class Actual {}");
  repo.write("competing.ts", "export class Actual {}");
  repo.write(
    "facade.ts",
    "class Base {}\nexport { Actual as Base } from './actual';",
  );
  repo.write(
    "child.ts",
    "import { Base } from './facade';\nexport class Child extends Base {}",
  );

  assert_eq!(
    (
      children(&repo, "actual.Actual", &["."]),
      children(&repo, "facade.Base", &["."]),
      children(&repo, "competing.Actual", &["."])
    ),
    (vec![String::from("Child")], vec![], vec![])
  );
}

#[test]
fn a_namespace_import_can_select_an_exported_alias_through_two_modules() {
  let repo = Repo::new();
  repo.write("actual.ts", "class Actual {}\nexport { Actual as Inner };");
  repo.write("facade.ts", "export { Inner as Base } from './actual';");
  repo.write(
    "child.ts",
    "import * as facade from './facade';\nexport class Child extends facade.Base {}",
  );

  assert_eq!(children(&repo, "actual.Actual", &["."]), ["Child"]);
}

#[test]
fn a_default_reexport_identifies_the_same_declaration_for_both_import_forms() {
  let repo = Repo::new();
  repo.write("actual.ts", "export class Actual {}");
  repo.write("facade.ts", "export { Actual as default } from './actual';");
  repo.write(
    "child.ts",
    "import Parent from './facade';\n\
     import * as facade from './facade';\n\
     export class Ordinary extends Parent {}\n\
     export class Qualified extends facade.default {}",
  );

  assert_eq!(
    children(&repo, "actual.Actual", &["."]),
    ["Ordinary", "Qualified"]
  );
}

#[test]
fn a_local_export_can_forward_a_previously_imported_name() {
  let repo = Repo::new();
  repo.write("actual.ts", "export class Actual {}");
  repo.write(
    "facade.ts",
    "import { Actual as Incoming } from './actual';\nexport { Incoming as Base };",
  );
  repo.write(
    "child.ts",
    "import { Base } from './facade';\nexport class Child extends Base {}",
  );

  assert_eq!(children(&repo, "actual.Actual", &["."]), ["Child"]);
}

#[test]
fn a_reexport_does_not_replace_a_declaration_outside_the_walk() {
  let repo = Repo::new();
  repo.write("actual.ts", "export class Actual {}");
  repo.write("competing.ts", "export class Actual {}");
  repo.write("facade.ts", "export { Actual as Base } from './actual';");
  repo.write(
    "child.ts",
    "import { Base } from './facade';\nexport class Child extends Base {}",
  );

  assert_eq!(
    children(
      &repo,
      "competing.Actual",
      &["competing.ts", "facade.ts", "child.ts"],
    ),
    Vec::<String>::new()
  );
}

#[test]
fn a_barrel_outside_the_walk_does_not_supply_export_metadata() {
  let repo = Repo::new();
  repo.write("actual.ts", "export class Actual {}");
  repo.write("facade.ts", "export { Actual as Base } from './actual';");
  repo.write(
    "child.ts",
    "import { Base } from './facade';\nexport class Child extends Base {}",
  );

  assert_eq!(
    children(&repo, "actual.Actual", &["actual.ts", "child.ts"]),
    Vec::<String>::new()
  );
}

#[test]
fn a_reexport_cycle_has_no_local_declaration_to_match() {
  let repo = Repo::new();
  repo.write("facade.ts", "export { Base } from './cycle';");
  repo.write("cycle.ts", "export { Base } from './facade';");
  repo.write("competing.ts", "export class Base {}");
  repo.write(
    "child.ts",
    "import { Base } from './facade';\nexport class Child extends Base {}",
  );

  assert_eq!(
    children(&repo, "competing.Base", &["."]),
    Vec::<String>::new()
  );
}
