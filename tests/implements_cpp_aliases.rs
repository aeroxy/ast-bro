mod common;

use common::{bin, isolated, output_within, stderr, Repo};
use serde_json::Value;
use std::process::{Command, Output};
use std::time::Duration;

fn children(repo: &Repo, target: &str) -> Vec<String> {
  let out = repo.run(&["implements", target, ".", "--json"]);
  matched_children(out, target)
}

fn matched_children(out: Output, target: &str) -> Vec<String> {
  assert!(out.status.success(), "{target}: {}", stderr(&out));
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
fn a_using_alias_selects_its_qualified_base() {
  let repo = Repo::new();
  repo.write(
    "types.cpp",
    "namespace ns { struct Base {}; }\n\
     namespace competing { struct Base {}; }\n\
     using Alias = ns :: /* target */ Base;\n\
     struct Child : Alias {};\n",
  );

  assert_eq!(
    (
      children(&repo, "ns.Base"),
      children(&repo, "competing.Base")
    ),
    (vec![String::from("Child")], vec![])
  );
}

#[test]
fn sibling_namespaces_keep_separate_aliases_across_reopened_blocks() {
  let repo = Repo::new();
  repo.write(
    "types.cpp",
    "namespace ns { struct Base {}; }\n\
     namespace competing { struct Base {}; }\n\
     namespace first { using Alias = ns::Base; }\n\
     namespace second { using Alias = competing::Base; struct Other : Alias {}; }\n\
     namespace first { struct Child : Alias {}; }\n",
  );

  assert_eq!(
    (
      children(&repo, "ns.Base"),
      children(&repo, "competing.Base")
    ),
    (vec![String::from("Child")], vec![String::from("Other")])
  );
}

#[test]
fn a_type_alias_shadows_an_outer_alias_after_its_declaration() {
  let repo = Repo::new();
  repo.write(
    "types.cpp",
    "namespace ns { struct Base {}; }\n\
     namespace competing { struct Base {}; }\n\
     using Alias = ns::Base;\n\
     namespace app { struct Before : Alias {}; using Alias = competing::Base; struct After : Alias {}; }\n",
  );

  assert_eq!(
    (
      children(&repo, "ns.Base"),
      children(&repo, "competing.Base")
    ),
    (vec![String::from("Before")], vec![String::from("After")])
  );
}

#[test]
fn an_alias_target_uses_the_namespace_that_declares_it() {
  let repo = Repo::new();
  repo.write(
    "types.cpp",
    "namespace model { struct RootPath {}; struct Base : RootPath {}; }\n\
     namespace app {\n\
       namespace model { struct NearPath {}; struct Base : NearPath {}; }\n\
       using Nearby = model::Base;\n\
       using Rooted = ::model::Base;\n\
       namespace inner {\n\
         namespace model { struct InnerPath {}; struct Base : InnerPath {}; }\n\
         struct NearChild : Nearby {};\n\
         struct RootChild : Rooted {};\n\
       }\n\
     }\n",
  );

  let nearby = children(&repo, "NearPath");
  let inner = children(&repo, "InnerPath");
  let rooted = children(&repo, "RootPath");
  assert_eq!(
    (nearby, inner, rooted),
    (
      vec![String::from("Base"), String::from("NearChild")],
      vec![String::from("Base")],
      vec![String::from("Base"), String::from("RootChild")]
    )
  );
}

#[test]
fn each_alias_in_a_chain_uses_its_own_scope() {
  let repo = Repo::new();
  repo.write(
    "types.cpp",
    "namespace ns { struct Base {}; }\n\
     namespace competing { struct Base {}; }\n\
     namespace aliases { using First = ns::Base; using Chain = First; }\n\
     namespace app { using First = competing::Base; struct Child : aliases::Chain {}; }\n",
  );

  assert_eq!(
    (
      children(&repo, "ns.Base"),
      children(&repo, "competing.Base")
    ),
    (vec![String::from("Child")], vec![])
  );
}

#[test]
fn a_record_member_alias_is_visible_to_a_nested_class() {
  let repo = Repo::new();
  repo.write(
    "types.cpp",
    "namespace ns { struct Base {}; }\n\
     namespace competing { struct Base {}; }\n\
     struct Outer { using Member = ns::Base; struct Child : Member {}; };\n\
     struct OtherOuter { using Member = competing::Base; struct OtherChild : Member {}; };\n",
  );

  assert_eq!(
    (
      children(&repo, "ns.Base"),
      children(&repo, "competing.Base")
    ),
    (
      vec![String::from("Child")],
      vec![String::from("OtherChild")]
    )
  );
}

#[test]
fn a_rooted_alias_reference_ignores_a_nearer_alias() {
  let repo = Repo::new();
  repo.write(
    "types.cpp",
    "namespace ns { struct Base {}; }\n\
     namespace competing { struct Base {}; }\n\
     using Alias = ns::Base;\n\
     namespace app { using Alias = competing::Base; struct Child : ::Alias {}; }\n",
  );

  assert_eq!(
    (
      children(&repo, "ns.Base"),
      children(&repo, "competing.Base")
    ),
    (vec![String::from("Child")], vec![])
  );
}

#[test]
fn a_nearer_class_declaration_takes_precedence_over_an_outer_alias() {
  let repo = Repo::new();
  repo.write(
    "types.cpp",
    "namespace ns { struct Base {}; }\n\
     using Alias = ns::Base;\n\
     namespace app { struct Alias {}; struct Child : Alias {}; }\n",
  );

  assert_eq!(
    (children(&repo, "app.Alias"), children(&repo, "ns.Base")),
    (vec![String::from("Child")], vec![])
  );
}

#[test]
fn an_unresolved_alias_target_cannot_expand_itself() {
  let repo = Repo::new();
  repo.write(
    "types.cpp",
    "struct Base {};\n\
     using Alias = Alias::Missing;\n\
     struct Plain : Alias {};\n\
     struct Qualified : Alias::Other {};\n\
     struct Control : Base {};\n",
  );

  let out = output_within(
    isolated(&mut Command::new(bin()))
      .current_dir(repo.path())
      .args(["implements", "Base", ".", "--json"]),
    b"",
    Duration::from_secs(5),
  );
  assert_eq!(matched_children(out, "Base"), vec![String::from("Control")]);
}

#[test]
fn repeated_namespace_aliases_can_consume_more_of_the_qualifier() {
  let repo = Repo::new();
  repo.write(
    "types.cpp",
    "namespace Model { namespace View = Model; struct Base {}; }\n\
     struct Child : Model::View::View::Base {};\n",
  );

  assert_eq!(children(&repo, "Model.Base"), vec![String::from("Child")]);
}
