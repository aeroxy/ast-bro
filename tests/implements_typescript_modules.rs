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
fn an_extensionless_import_finds_the_declaration_file() {
  let repo = Repo::new();
  repo.write(
    "foo.d.ts",
    "export declare class DeclaredRoot {}\nexport declare class Base extends DeclaredRoot {}",
  );
  repo.write(
    "other.ts",
    "export class OtherRoot {}\nexport class Base extends OtherRoot {}",
  );
  repo.write(
    "child.ts",
    "import { Base } from './foo';\nexport class Child extends Base {}",
  );

  assert_eq!(
    (
      children(&repo, "DeclaredRoot", &["."]),
      children(&repo, "OtherRoot", &["."])
    ),
    (
      vec![String::from("Base"), String::from("Child")],
      vec![String::from("Base")]
    )
  );
}

#[test]
fn a_module_file_takes_precedence_over_the_directory_index() {
  let repo = Repo::new();
  repo.write(
    "base.ts",
    "export class FileRoot {}\nexport class Base extends FileRoot {}",
  );
  repo.write(
    "base/index.ts",
    "export class IndexRoot {}\nexport class Base extends IndexRoot {}",
  );
  repo.write(
    "child.ts",
    "import { Base } from './base';\nexport class Child extends Base {}",
  );

  assert_eq!(
    (
      children(&repo, "FileRoot", &["."]),
      children(&repo, "IndexRoot", &["."])
    ),
    (
      vec![String::from("Base"), String::from("Child")],
      vec![String::from("Base")]
    )
  );
}

#[test]
fn a_default_import_uses_the_export_in_the_selected_module() {
  let repo = Repo::new();
  repo.write(
    "base.ts",
    "export class FileRoot {}\nexport default class FileBase extends FileRoot {}",
  );
  repo.write(
    "base/index.ts",
    "export class IndexRoot {}\nexport default class IndexBase extends IndexRoot {}",
  );
  repo.write(
    "child.ts",
    "import Base from './base';\nexport class Child extends Base {}",
  );

  assert_eq!(
    (
      children(&repo, "FileRoot", &["."]),
      children(&repo, "IndexRoot", &["."])
    ),
    (
      vec![String::from("Child"), String::from("FileBase")],
      vec![String::from("IndexBase")]
    )
  );
}

#[test]
fn a_package_import_cannot_bind_by_a_local_path_suffix() {
  let repo = Repo::new();
  repo.write(
    "lib/base.ts",
    "export class LocalRoot {}\nexport class Base extends LocalRoot {}",
  );
  repo.write(
    "child.ts",
    "import { Base } from 'lib/base';\nexport class Child extends Base {}",
  );

  assert_eq!(children(&repo, "LocalRoot", &["."]), ["Base"]);
}

#[test]
fn a_paths_mapping_selects_its_configured_module() {
  let repo = Repo::new();
  repo.write(
    "configs/shared.json",
    r#"{ "compilerOptions": { "paths": { "@shared/*": ["../src/*"] } } }"#,
  );
  repo.write("tsconfig.json", r#"{ "extends": "./configs/shared.json" }"#);
  repo.write(
    "src/base.ts",
    "export class ConfiguredRoot {}\nexport class Base extends ConfiguredRoot {}",
  );
  repo.write(
    "other/@shared/base.ts",
    "export class SuffixRoot {}\nexport class Base extends SuffixRoot {}",
  );
  repo.write(
    "app/child.ts",
    "import { Base } from '@shared/base';\nexport class Child extends Base {}",
  );

  assert_eq!(
    (
      children(&repo, "ConfiguredRoot", &["."]),
      children(&repo, "SuffixRoot", &["."])
    ),
    (
      vec![String::from("Base"), String::from("Child")],
      vec![String::from("Base")]
    )
  );
}

#[test]
fn base_url_is_relative_to_the_importers_nearest_config() {
  let repo = Repo::new();
  repo.write(
    "tsconfig.json",
    r#"{ "compilerOptions": { "baseUrl": "outer" } }"#,
  );
  repo.write(
    "app/tsconfig.json",
    r#"{ "compilerOptions": { "baseUrl": "src/deep" } }"#,
  );
  repo.write(
    "app/src/deep/lib/base.ts",
    "export class InnerRoot {}\nexport class Base extends InnerRoot {}",
  );
  repo.write(
    "app/lib/base.ts",
    "export class NearRoot {}\nexport class Base extends NearRoot {}",
  );
  repo.write(
    "outer/lib/base.ts",
    "export class OuterRoot {}\nexport class Base extends OuterRoot {}",
  );
  repo.write(
    "app/child.ts",
    "import { Base } from 'lib/base';\nexport class Child extends Base {}",
  );

  assert_eq!(
    (
      children(&repo, "InnerRoot", &["."]),
      children(&repo, "NearRoot", &["."]),
      children(&repo, "OuterRoot", &["."])
    ),
    (
      vec![String::from("Base"), String::from("Child")],
      vec![String::from("Base")],
      vec![String::from("Base")]
    )
  );
}

#[test]
fn import_lookup_uses_the_same_file_identity_for_each_input_spelling() {
  let repo = Repo::new();
  repo.write("base.ts", "export class Base {}");
  repo.write(
    "child.ts",
    "import { Base } from './base';\nexport class Child extends Base {}",
  );
  let absolute = repo.path().join("child.ts");
  let absolute = absolute.to_str().unwrap();

  let uniform = children(&repo, "Base", &["base.ts", "child.ts"]);
  let relative = children(&repo, "Base", &["base.ts", "./child.ts"]);
  let mixed = children(&repo, "Base", &["base.ts", absolute]);
  let expected = vec![String::from("Child")];
  assert_eq!(
    (uniform, relative, mixed),
    (expected.clone(), expected.clone(), expected)
  );
}

#[test]
fn an_out_of_walk_file_still_takes_precedence_over_a_walked_index() {
  let repo = Repo::new();
  repo.write("base.ts", "export class Base {}");
  repo.write(
    "base/index.ts",
    "export class IndexRoot {}\nexport class Base extends IndexRoot {}",
  );
  repo.write(
    "child.ts",
    "import { Base } from './base';\nexport class Child extends Base {}",
  );

  assert_eq!(
    children(&repo, "IndexRoot", &["base/index.ts", "child.ts"]),
    ["Base"]
  );
}

#[test]
fn a_node_next_import_reaches_its_source_when_it_names_the_emitted_file() {
  let repo = Repo::new();
  repo.write("base.mts", "export class Base {}");
  repo.write(
    "child.mts",
    "import { Base } from './base.mjs';\nexport class Child extends Base {}",
  );

  assert_eq!(children(&repo, "Base", &["."]), ["Child"]);
}

#[test]
fn deps_follows_a_parent_relative_import_to_a_declaration_file() {
  let repo = Repo::new();
  repo.write("app/main.ts", "import { Base } from '../library/base';");
  repo.write(
    "library/base.ts",
    "import { Detail } from './detail.js';\nexport class Base extends Detail {};",
  );
  repo.write("library/detail.d.ts", "export declare class Detail {}");

  let out = repo.run(&["deps", "app/main.ts", "--depth", "2", "--json"]);
  assert!(out.status.success(), "{}", stderr(&out));
  let json: Value = serde_json::from_slice(&out.stdout).unwrap();
  let files: Vec<_> = json["hits"]
    .as_array()
    .unwrap()
    .iter()
    .map(|hit| hit["file"].as_str().unwrap())
    .collect();
  assert_eq!(files, ["library/base.ts", "library/detail.d.ts"]);
}

#[test]
fn typescript_source_takes_precedence_over_the_emitted_file() {
  let repo = Repo::new();
  repo.write(
    "base.ts",
    "export class SourceBase {} export { SourceBase as Base };",
  );
  repo.write(
    "base.js",
    "export class RuntimeBase {} export { RuntimeBase as Base };",
  );
  for (file, name) in [("typed.ts", "TypedChild"), ("runtime.js", "RuntimeChild")] {
    repo.write(
      file,
      &format!("import {{ Base }} from './base.js'; export class {name} extends Base {{}}"),
    );
  }
  assert_eq!(
    (
      children(&repo, "SourceBase", &["."]),
      children(&repo, "RuntimeBase", &["."])
    ),
    (
      vec![String::from("TypedChild")],
      vec![String::from("RuntimeChild")]
    ),
  );
}

#[test]
fn an_exact_paths_key_tries_its_targets_before_a_wildcard_key() {
  let repo = Repo::new();
  repo.write(
    "tsconfig.json",
    r#"{ "compilerOptions": { "paths": { "@scope/exact": ["./missing.ts", "./real/base.ts"], "@scope/*": ["./fallback/*"] } } }"#,
  );
  repo.write(
    "real/base.ts",
    "export class ExactBase {} export { ExactBase as Base };",
  );
  repo.write(
    "fallback/exact.ts",
    "export class WildcardBase {} export { WildcardBase as Base };",
  );
  repo.write(
    "child.ts",
    "import { Base } from '@scope/exact'; export class Child extends Base {}",
  );
  assert_eq!(
    (
      children(&repo, "ExactBase", &["."]),
      children(&repo, "WildcardBase", &["."])
    ),
    (vec![String::from("Child")], vec![]),
  );
}
