mod common;

use common::{stderr, Repo};
use serde_json::Value;

fn children(repo: &Repo, target: &str, paths: &[&str]) -> Vec<String> {
  let json = hierarchy(repo, target, paths);
  let mut names: Vec<_> = json["matches"]
    .as_array()
    .unwrap()
    .iter()
    .map(|entry| entry["name"].as_str().unwrap().to_owned())
    .collect();
  names.sort();
  names
}

fn hierarchy(repo: &Repo, target: &str, paths: &[&str]) -> Value {
  let mut args = vec!["implements", target, "--json"];
  args.extend_from_slice(paths);
  let out = repo.run(&args);
  assert!(out.status.success(), "{args:?}: {}", stderr(&out));
  serde_json::from_slice(&out.stdout).unwrap()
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

#[test]
fn a_star_export_reaches_the_original_declaration() {
  let repo = Repo::new();
  repo.write("actual.ts", "export class Base {}");
  repo.write("competing.ts", "export class Base {}");
  repo.write("facade.ts", "export * from './actual';");
  repo.write(
    "child.ts",
    "import { Base } from './facade';\nexport class Child extends Base {}",
  );

  assert_eq!(
    (
      children(&repo, "actual.Base", &["."]),
      children(&repo, "competing.Base", &["."])
    ),
    (vec![String::from("Child")], vec![])
  );
}

#[test]
fn an_explicit_export_takes_precedence_over_star_exports() {
  let repo = Repo::new();
  for file in ["left.ts", "right.ts", "chosen.ts"] {
    repo.write(file, "export class Base {}");
  }
  repo.write(
    "facade.ts",
    "export * from './left';\n\
     export { Base } from './chosen';\n\
     export * from './right';",
  );
  repo.write(
    "child.ts",
    "import { Base } from './facade';\nexport class Child extends Base {}",
  );

  assert_eq!(
    (
      children(&repo, "chosen.Base", &["."]),
      children(&repo, "left.Base", &["."]),
      children(&repo, "right.Base", &["."])
    ),
    (vec![String::from("Child")], vec![], vec![])
  );
}

#[test]
fn a_star_export_excludes_default_unless_it_is_renamed() {
  let repo = Repo::new();
  repo.write("actual.ts", "export default class Actual {}");
  repo.write("bridge.ts", "export { default as Named } from './actual';");
  repo.write(
    "facade.ts",
    "export * from './actual';\nexport * from './bridge';",
  );
  repo.write(
    "child.ts",
    "import Missing, { Named } from './facade';\n\
     export class Ordinary extends Missing {}\n\
     export class Renamed extends Named {}",
  );

  assert_eq!(children(&repo, "actual.Actual", &["."]), ["Renamed"]);
}

#[test]
fn star_paths_to_the_same_declaration_agree() {
  let repo = Repo::new();
  repo.write(
    "actual.ts",
    "export class Actual {}\nexport { Actual as Base };",
  );
  repo.write("left.ts", "export * from './actual';");
  repo.write("right.ts", "export { Actual as Base } from './actual.js';");
  repo.write(
    "facade.ts",
    "export * from './left';\nexport * from './right';",
  );
  repo.write(
    "child.ts",
    "import { Base } from './facade';\nexport class Child extends Base {}",
  );

  assert_eq!(children(&repo, "actual.Actual", &["."]), ["Child"]);
}

#[test]
fn distinct_star_exports_do_not_choose_a_declaration() {
  let repo = Repo::new();
  repo.write("left.ts", "export class Base {}");
  repo.write("right.ts", "export class Base {}");
  repo.write(
    "facade.ts",
    "export * from './left';\nexport * from './right';",
  );
  repo.write(
    "child.ts",
    "import { Base } from './facade';\nexport class Child extends Base {}",
  );

  for target in ["left.Base", "right.Base"] {
    let report = hierarchy(&repo, target, &["."]);
    let entry = &report["ambiguous"][0];
    let mut paths: Vec<_> = entry["candidates"]
      .as_array()
      .unwrap_or_else(|| panic!("{target}: {report}"))
      .iter()
      .map(|candidate| candidate["path"].as_str().unwrap())
      .collect();
    paths.sort_unstable();
    assert_eq!(
      (&report["matches"], &entry["outside_walk"], paths.as_slice()),
      (
        &serde_json::json!([]),
        &Value::Null,
        &["./left.ts", "./right.ts"][..]
      ),
      "{target}: {report}"
    );
  }
}

#[test]
fn a_star_export_cycle_can_still_reach_a_declaration() {
  let repo = Repo::new();
  repo.write("actual.ts", "export class Base {}");
  repo.write("cycle.ts", "export * from './facade';");
  repo.write(
    "facade.ts",
    "export * from './cycle';\nexport * from './actual';",
  );
  repo.write(
    "child.ts",
    "import { Base } from './facade';\nexport class Child extends Base {}",
  );

  assert_eq!(children(&repo, "actual.Base", &["."]), ["Child"]);
}

#[test]
fn an_unwalked_star_export_leaves_other_star_bindings_unconfirmed() {
  assert_partial_star_export(
    "export * from './actual'; export * from './unwalked';",
    "import { Base } from './facade'; export class Child extends Base {}",
  );
}

#[test]
fn an_unwalked_star_export_preserves_namespace_member_candidates() {
  assert_partial_star_export(
    "export * from './unwalked'; export * from './actual';",
    "import * as facade from './facade'; export class Child extends facade.Base {}",
  );
}

#[test]
fn a_missing_star_export_preserves_walked_candidates() {
  let repo = Repo::new();
  repo.write("actual.ts", "export class Base {}");
  repo.write(
    "facade.ts",
    "export * from './actual'; export * from './missing';",
  );
  repo.write(
    "child.ts",
    "import { Base } from './facade'; export class Child extends Base {}",
  );

  assert_known_candidate_outside_walk(&hierarchy(&repo, "actual.Base", &["."]), "./actual.ts");
}

fn assert_partial_star_export(barrel: &str, child: &str) {
  let repo = Repo::new();
  repo.write("actual.ts", "export class Base {}");
  repo.write("unwalked.ts", "export class Other {}");
  repo.write("facade.ts", barrel);
  repo.write("child.ts", child);

  let paths = ["actual.ts", "facade.ts", "child.ts"];
  let partial = hierarchy(&repo, "actual.Base", &paths);
  assert_known_candidate_outside_walk(&partial, "actual.ts");
  let full = hierarchy(&repo, "actual.Base", &["."]);
  assert_eq!(full["matches"][0]["name"], "Child", "{full}");
  assert_eq!(
    full["ambiguous"].as_array().map_or(0, Vec::len),
    0,
    "{full}"
  );
}

fn assert_known_candidate_outside_walk(partial: &Value, path: &str) {
  let ambiguity = &partial["ambiguous"][0];
  assert_eq!(
    (
      &partial["matches"],
      &ambiguity["name"],
      &ambiguity["outside_walk"],
      ambiguity["candidates"].as_array().map(Vec::len),
      &ambiguity["candidates"][0]["qname"],
      &ambiguity["candidates"][0]["path"],
    ),
    (
      &serde_json::json!([]),
      &serde_json::json!("Child"),
      &serde_json::json!(true),
      Some(1),
      &serde_json::json!("Base"),
      &serde_json::json!(path)
    ),
    "{partial}"
  );
}

#[test]
fn an_explicit_export_resolves_beside_an_unwalked_star() {
  let repo = Repo::new();
  repo.write("actual.ts", "export class Base {}");
  repo.write("unwalked.ts", "export class Base {}");
  repo.write(
    "facade.ts",
    "export * from './unwalked'; export { Base } from './actual';",
  );
  repo.write(
    "child.ts",
    "import { Base } from './facade'; export class Child extends Base {}",
  );
  let paths = ["actual.ts", "facade.ts", "child.ts"];
  assert_eq!(children(&repo, "actual.Base", &paths), ["Child"]);
}

#[test]
fn a_namespace_reexport_resolves_an_exported_member() {
  let repo = Repo::new();
  repo.write("actual.ts", "export class Base {}");
  repo.write("facade.ts", "export * as api from './actual';");
  repo.write(
    "child.ts",
    "import { api } from './facade';\nexport class Child extends api.Base {}",
  );

  assert_eq!(children(&repo, "actual.Base", &["."]), ["Child"]);
}

#[test]
fn conflicting_namespace_exports_stay_ambiguous_when_the_member_agrees() {
  let repo = Repo::new();
  repo.write("actual.ts", "export class Base {}");
  repo.write("left.ts", "export { Base } from './actual';");
  repo.write("right.ts", "export { Base } from './actual';");
  repo.write("first.ts", "export * as api from './left';");
  repo.write("second.ts", "export * as api from './right';");
  repo.write(
    "facade.ts",
    "export * from './first'; export * from './second';",
  );
  repo.write(
    "child.ts",
    "import { api } from './facade'; export class Child extends api.Base {}",
  );

  let report = hierarchy(&repo, "actual.Base", &["."]);
  let entry = &report["ambiguous"][0];
  assert_eq!(
    (
      &report["matches"],
      &entry["name"],
      &entry["outside_walk"],
      entry["candidates"].as_array().map(Vec::len)
    ),
    (
      &serde_json::json!([]),
      &serde_json::json!("Child"),
      &Value::Null,
      Some(1)
    ),
    "{report}"
  );
}

#[test]
fn a_locally_reexported_namespace_resolves_an_exported_member() {
  let repo = Repo::new();
  repo.write("actual.ts", "export class Base {}");
  repo.write(
    "facade.ts",
    "import * as actual from './actual';\nexport { actual as api };",
  );
  repo.write(
    "child.ts",
    "import * as facade from './facade';\nexport class Child extends facade.api.Base {}",
  );

  assert_eq!(children(&repo, "actual.Base", &["."]), ["Child"]);
}

#[test]
fn nested_namespace_reexports_reach_the_type_after_each_module_head() {
  let repo = Repo::new();
  repo.write("actual.ts", "export class Base {}");
  repo.write(
    "bridge.ts",
    "import * as actual from './actual';\nexport { actual as inner };",
  );
  repo.write("facade.ts", "export * as outer from './bridge';");
  repo.write(
    "child.ts",
    "import { outer } from './facade';\nexport class Child extends outer.inner.Base {}",
  );

  assert_eq!(children(&repo, "actual.Base", &["."]), ["Child"]);
}

#[test]
fn an_unwalked_declaration_cannot_turn_a_star_conflict_into_a_unique_binding() {
  let repo = Repo::new();
  repo.write("actual.ts", "export class Base {}");
  repo.write("hidden.ts", "export class Base {}");
  repo.write(
    "facade.ts",
    "export * from './actual';\nexport * from './hidden';",
  );
  repo.write(
    "child.ts",
    "import { Base } from './facade';\nexport class Child extends Base {}",
  );

  assert_eq!(
    children(
      &repo,
      "actual.Base",
      &["actual.ts", "facade.ts", "child.ts"]
    ),
    Vec::<String>::new()
  );
}
