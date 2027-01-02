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

#[test]
fn a_nested_tsconfig_extending_a_parent_resolves_root_base_url_and_sibling_paths() {
  let repo = Repo::new();
  repo.write(
    "tsconfig.json",
    r#"{ "compilerOptions": { "baseUrl": ".", "paths": { "@shared/*": ["packages/shared/src/*"] } } }"#,
  );
  repo.write(
    "packages/app/tsconfig.json",
    r#"{ "extends": "../../tsconfig.json" }"#,
  );
  repo.write(
    "packages/sibling_app/tsconfig.json",
    r#"{ "compilerOptions": { "paths": { "@sibling/*": ["../shared/src/*"] } } }"#,
  );
  repo.write("packages/shared/src/base.ts", "export class Base {}");
  repo.write("packages/other/src/base.ts", "export class Base {}");
  repo.write(
    "packages/app/src/by_base_url.ts",
    "import { Base } from 'packages/shared/src/base'; export class ByBaseUrl extends Base {}",
  );
  repo.write(
    "packages/app/src/by_shared.ts",
    "import { Base } from '@shared/base'; export class ByShared extends Base {}",
  );
  repo.write(
    "packages/sibling_app/src/by_sibling.ts",
    "import { Base } from '@sibling/base'; export class BySibling extends Base {}",
  );
  assert_eq!(
    (
      children(&repo, "shared.src.base.Base", &["."]),
      children(&repo, "other.src.base.Base", &["."])
    ),
    (
      vec![
        String::from("ByBaseUrl"),
        String::from("ByShared"),
        String::from("BySibling"),
      ],
      vec![]
    ),
  );
}

fn report(repo: &Repo, target: &str, paths: &[&str]) -> Value {
  let mut args = vec!["implements", target, "--json"];
  args.extend_from_slice(paths);
  let out = repo.run(&args);
  assert!(out.status.success(), "{args:?}: {}", stderr(&out));
  serde_json::from_slice(&out.stdout).unwrap()
}

fn definite_names(doc: &Value) -> Vec<String> {
  let mut names: Vec<_> = doc["matches"]
    .as_array()
    .unwrap()
    .iter()
    .filter(|m| !m["ambiguous"].as_bool().unwrap_or(false))
    .map(|m| m["name"].as_str().unwrap().to_owned())
    .collect();
  names.sort();
  names
}

fn ambiguous_names(doc: &Value) -> Vec<String> {
  let mut names: Vec<_> = doc["matches"]
    .as_array()
    .unwrap()
    .iter()
    .filter(|m| m["ambiguous"].as_bool().unwrap_or(false))
    .map(|m| m["name"].as_str().unwrap().to_owned())
    .collect();
  names.sort();
  names
}

#[test]
fn package_json_workspaces_resolve_dist_fallback_and_barrel_reexports() {
  let repo = Repo::new();
  repo.write("package.json", r#"{ "workspaces": ["packages/*"] }"#);
  repo.write(
    "packages/common/package.json",
    r#"{ "name": "@nestjs/common", "main": "./dist/index.js" }"#,
  );
  repo.write(
    "packages/common/src/exceptions.ts",
    "export class HttpException {}",
  );
  repo.write(
    "packages/common/src/index.ts",
    "export * from './exceptions';",
  );
  repo.write(
    "packages/other/src/exceptions.ts",
    "export class HttpException {}",
  );
  repo.write(
    "packages/core/src/not_found.ts",
    "import { HttpException } from '@nestjs/common';\nexport class NotFoundException extends HttpException {}",
  );

  let real = report(&repo, "common.src.exceptions.HttpException", &["."]);
  let other = report(&repo, "other.src.exceptions.HttpException", &["."]);
  assert_eq!(
    (
      definite_names(&real),
      ambiguous_names(&real),
      definite_names(&other),
      ambiguous_names(&other),
    ),
    (
      vec![String::from("NotFoundException")],
      vec![],
      vec![],
      vec![]
    ),
    "real={real}\nother={other}"
  );
}

#[test]
fn pnpm_workspace_yaml_exports_map_and_build_subdir_fallback_resolve_exact() {
  let repo = Repo::new();
  repo.write("pnpm-workspace.yaml", "packages:\n  - \"packages/*\"\n");
  repo.write(
    "packages/query-core/package.json",
    r#"{
      "name": "@tanstack/query-core",
      "exports": {
        ".": {
          "import": {
            "types": "./build/modern/index.d.ts",
            "default": "./build/modern/index.js"
          }
        },
        "./sub": "./dist/sub.js"
      }
    }"#,
  );
  repo.write(
    "packages/query-core/src/queryObserver.ts",
    "export class QueryObserver {}",
  );
  repo.write(
    "packages/query-core/src/index.ts",
    "export { QueryObserver } from './queryObserver';",
  );
  repo.write("packages/query-core/src/sub.ts", "export class SubBase {}");
  repo.write(
    "packages/unrelated/src/queryObserver.ts",
    "export class QueryObserver {}",
  );
  repo.write(
    "packages/react-query/src/child.ts",
    "import { QueryObserver } from '@tanstack/query-core';\n\
     import { SubBase } from '@tanstack/query-core/sub';\n\
     import { QueryObserver as Blocked } from '@tanstack/query-core/queryObserver';\n\
     export class UseQuery extends QueryObserver {}\n\
     export class SubChild extends SubBase {}\n\
     export class BlockedChild extends Blocked {}",
  );

  let obs = report(&repo, "query-core.src.queryObserver.QueryObserver", &["."]);
  let sub = report(&repo, "query-core.src.sub.SubBase", &["."]);
  let other = report(&repo, "unrelated.src.queryObserver.QueryObserver", &["."]);
  assert_eq!(
    (
      definite_names(&obs),
      ambiguous_names(&obs),
      definite_names(&sub),
      definite_names(&other),
    ),
    (
      vec![String::from("UseQuery")],
      vec![],
      vec![String::from("SubChild")],
      vec![]
    ),
    "obs={obs}\nsub={sub}\nother={other}"
  );
}

#[test]
fn workspace_package_prefers_walked_src_over_gitignored_dist_output() {
  let repo = Repo::new();
  std::fs::create_dir_all(repo.path().join(".git")).unwrap();
  repo.write(".gitignore", "dist/\n");
  repo.write("package.json", r#"{ "workspaces": ["packages/*"] }"#);
  repo.write(
    "packages/lib/package.json",
    r#"{ "name": "@acme/lib", "main": "./dist/index.js" }"#,
  );
  repo.write(
    "packages/lib/dist/index.js",
    "exports.Base = class Base {};\n",
  );
  repo.write("packages/lib/src/index.ts", "export class Base {}");
  repo.write(
    "packages/app/src/child.ts",
    "import { Base } from '@acme/lib';\nexport class Child extends Base {}",
  );

  let doc = report(&repo, "lib.src.Base", &["."]);
  assert_eq!(
    (definite_names(&doc), ambiguous_names(&doc)),
    (vec![String::from("Child")], vec![]),
    "{doc}"
  );
}

#[test]
fn workspace_package_respects_import_versus_require_conditional_exports() {
  let repo = Repo::new();
  repo.write("package.json", r#"{ "workspaces": ["packages/*"] }"#);
  repo.write(
    "packages/dual/package.json",
    r#"{
      "name": "@acme/dual",
      "exports": {
        ".": {
          "import": "./src/esm.ts",
          "require": "./src/cjs.js"
        }
      }
    }"#,
  );
  repo.write(
    "packages/dual/src/esm.ts",
    "export class EsmBase {}\nexport { EsmBase as Base };",
  );
  repo.write(
    "packages/dual/src/cjs.js",
    "class CjsBase {}\nmodule.exports = { Base: CjsBase };",
  );
  repo.write(
    "packages/app/esm_child.ts",
    "import { Base } from '@acme/dual';\nexport class EsmChild extends Base {}",
  );
  repo.write(
    "packages/app/cjs_child.js",
    "const { Base } = require('@acme/dual');\nclass CjsChild extends Base {}",
  );

  assert_eq!(
    (
      definite_names(&report(&repo, "EsmBase", &["."])),
      definite_names(&report(&repo, "CjsBase", &["."]))
    ),
    (
      vec![String::from("EsmChild")],
      vec![String::from("CjsChild")]
    )
  );
}

#[test]
fn nested_tsconfig_without_paths_falls_back_to_root_tsconfig_aliases() {
  let repo = Repo::new();
  repo.write(
    "tsconfig.json",
    r#"{ "compilerOptions": { "paths": { "@shared/*": ["packages/shared/src/*"] } } }"#,
  );
  repo.write(
    "packages/app/tsconfig.json",
    r#"{ "compilerOptions": { "strict": true } }"#,
  );
  repo.write("packages/shared/src/base.ts", "export class Base {}");
  repo.write("packages/other/src/base.ts", "export class Base {}");
  repo.write(
    "packages/app/src/child.ts",
    "import { Base } from '@shared/base';\nexport class Child extends Base {}",
  );

  assert_eq!(
    (
      definite_names(&report(&repo, "shared.src.base.Base", &["."])),
      definite_names(&report(&repo, "other.src.base.Base", &["."]))
    ),
    (vec![String::from("Child")], vec![])
  );
}

#[test]
fn tsconfig_base_json_without_git_anchors_sibling_package_extends() {
  let repo = Repo::new();
  repo.write(
    "tsconfig.base.json",
    r#"{ "compilerOptions": { "paths": { "@acme/shared": ["packages/shared/src/index.ts"] } } }"#,
  );
  repo.write(
    "packages/app/tsconfig.json",
    r#"{ "extends": "../../tsconfig.base.json" }"#,
  );
  repo.write("packages/shared/src/index.ts", "export class Base {}");
  repo.write("packages/other/src/index.ts", "export class Base {}");
  repo.write(
    "packages/app/src/child.ts",
    "import { Base } from '@acme/shared';\nexport class Child extends Base {}",
  );

  assert_eq!(
    (
      definite_names(&report(&repo, "shared.src.Base", &["."])),
      definite_names(&report(&repo, "other.src.Base", &["."]))
    ),
    (vec![String::from("Child")], vec![])
  );
}
