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

#[test]
fn an_inherited_alias_hides_an_enclosing_alias() {
  let repo = Repo::new();
  repo.write(
    "types.cpp",
    r#"
namespace Real { struct Base {}; }
namespace Other { struct Base {}; }
using Alias = Other::Base;
struct Ancestor { using Alias = Real::Base; };
struct Enclosing : Ancestor {
  struct Bare : Alias {};
  struct Rooted : ::Alias {};
};
struct Qualified : Enclosing::Alias {};
"#,
  );
  assert_eq!(
    (children(&repo, "Real.Base"), children(&repo, "Other.Base")),
    (
      vec![String::from("Bare"), String::from("Qualified")],
      vec![String::from("Rooted")]
    )
  );
}

#[test]
fn a_qualifier_resolves_each_inherited_owner_before_its_next_name() {
  let repo = Repo::new();
  repo.write(
    "types.cpp",
    r#"
namespace Real { struct Base {}; }
namespace Other { struct Base {}; }
namespace Model {
  struct Ancestor { struct Owner { using Alias = Real::Base; struct Declared {}; }; };
  struct Enclosing : Ancestor {
    using Export = Owner::Alias;
    struct FromDeclaration : Export {};
  };
  struct Overriding : Ancestor { struct Owner { using Alias = Other::Base; }; };
}
namespace View = Model;
using Export = Model::Enclosing;
struct FromNamespaceAlias : View::Enclosing::Owner::Alias {};
struct FromTypeAlias : Export::Owner::Alias {};
struct FromDeclarationMember : Export::Owner::Declared {};
struct Hidden : View::Overriding::Owner::Alias {};
"#,
  );
  assert_eq!(
    (
      children(&repo, "Real.Base"),
      children(&repo, "Other.Base"),
      children(&repo, "Model.Ancestor.Owner.Declared"),
    ),
    (
      vec![
        String::from("FromDeclaration"),
        String::from("FromNamespaceAlias"),
        String::from("FromTypeAlias"),
      ],
      vec![String::from("Hidden")],
      vec![String::from("FromDeclarationMember")]
    )
  );
}

#[test]
fn an_inherited_alias_uses_its_defining_files_scope() {
  let repo = Repo::new();
  repo.write(
    "parents.hpp",
    r#"
namespace Real { struct Base {}; }
namespace Models {
  using Target = Real::Base;
  struct Ancestor { using Alias = Target; };
}
"#,
  );
  repo.write(
    "children.cpp",
    r#"
#include "parents.hpp"
namespace Other { struct Base {}; }
using Target = Other::Base;
struct Owner : Models::Ancestor { struct Child : Alias {}; };
struct Qualified : Owner::Alias {};
struct Control : Target {};
"#,
  );
  assert_eq!(
    (children(&repo, "Real.Base"), children(&repo, "Other.Base")),
    (
      vec![String::from("Child"), String::from("Qualified")],
      vec![String::from("Control")]
    )
  );
}

#[test]
fn a_forward_declared_alias_target_uses_the_definition_at_the_use_site() {
  let repo = Repo::new();
  repo.write(
    "types.cpp",
    r#"
struct Owner;
using View = Owner;
struct Owner {
  struct Base {};
};
struct Direct : Owner::Base {};
struct ThroughAlias : View::Base {};
"#,
  );
  assert_eq!(
    children(&repo, "Owner.Base"),
    vec![String::from("Direct"), String::from("ThroughAlias")]
  );
}

#[test]
fn aliases_in_two_bases_can_name_the_same_type() {
  let repo = Repo::new();
  repo.write(
    "types.cpp",
    r#"
struct Base {};
struct Left { using Alias = Base; };
struct Right { using Alias = Base; };
struct Owner : Left, Right { struct Child : Alias {}; };
"#,
  );
  assert_eq!(children(&repo, "Base"), vec![String::from("Child")]);
}

#[test]
fn conflicting_inherited_type_and_alias_are_reported_as_ambiguous() {
  let repo = Repo::new();
  repo.write(
    "types.cpp",
    r#"
struct Base {};
struct Left { struct Alias {}; };
struct Right { using Alias = Base; };
struct Owner : Left, Right { struct Child : Alias {}; };
"#,
  );
  for target in ["Base", "Left.Alias"] {
    let output = repo.run(&["implements", target, ".", "--json"]);
    assert!(output.status.success(), "{target}: {}", stderr(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let matches = report["matches"].as_array().unwrap();
    assert_eq!(matches.len(), 1, "{target}: {report}");
    assert_eq!(matches[0]["name"], "Child", "{target}: {report}");
    assert_eq!(matches[0]["ambiguous"], true, "{target}: {report}");
    let entries = report["ambiguous"]
      .as_array()
      .unwrap_or_else(|| panic!("{target}: {report}"));
    assert_eq!(entries.len(), 1, "{target}: {report}");
    assert_eq!(entries[0]["name"], "Child", "{target}: {report}");
    let candidates: Vec<_> = entries[0]["candidates"]
      .as_array()
      .unwrap()
      .iter()
      .map(|entry| entry["qname"].as_str().unwrap())
      .collect();
    assert_eq!(candidates, ["Base", "Left.Alias"], "{target}: {report}");
  }
}

#[test]
fn owner_definitions_in_included_headers_complete_forward_declarations() {
  let repo = Repo::new();
  repo.write("forward.hpp", "struct Owner;\n");
  repo.write(
    "owner.hpp",
    "#include \"forward.hpp\"\nstruct IncludedTag {};\n\
     struct Owner { struct Base : IncludedTag {}; };\n",
  );
  repo.write(
    "types.cpp",
    "#include \"owner.hpp\"\nusing View = Owner;\n\
     struct Direct : Owner::Base {};\n\
     struct ThroughAlias : View::Base {};\n",
  );
  repo.write(
    "unrelated.cpp",
    "struct UnrelatedTag {}; struct Owner { struct Base : UnrelatedTag {}; };\n",
  );

  assert_eq!(
    (
      children(&repo, "IncludedTag"),
      children(&repo, "UnrelatedTag")
    ),
    (
      vec![
        String::from("Base"),
        String::from("Direct"),
        String::from("ThroughAlias")
      ],
      vec![String::from("Base")]
    )
  );
}

#[test]
fn a_same_file_cpp_definition_wins_over_a_homonym() {
  let repo = Repo::new();
  repo.write(
    "types.cpp",
    "struct LocalTag {}; struct Base : LocalTag {}; struct Child : Base {};\n",
  );
  repo.write(
    "other.cpp",
    "struct OtherTag {}; struct Base : OtherTag {};\n",
  );

  assert_eq!(
    (children(&repo, "LocalTag"), children(&repo, "OtherTag")),
    (
      vec![String::from("Base"), String::from("Child")],
      vec![String::from("Base")]
    )
  );
}

#[test]
fn repeated_equivalent_aliases_share_their_remaining_qualifier() {
  let repo = Repo::new();
  let repeated = "View::".repeat(24);
  repo.write(
    "types.cpp",
    &format!(
      "struct Owner;\n\
       struct Left {{ using View = Owner; }};\n\
       struct Right {{ using View = Owner; }};\n\
       struct Owner : Left, Right {{ struct Base {{}}; }};\n\
       struct Child : Owner::{repeated}Base {{}};\n"
    ),
  );
  let out = output_within(
    isolated(&mut Command::new(bin()))
      .current_dir(repo.path())
      .args(["implements", "Owner.Base", ".", "--json"]),
    b"",
    Duration::from_secs(5),
  );
  assert_eq!(
    matched_children(out, "Owner.Base"),
    vec![String::from("Child")]
  );
}

#[test]
fn an_inactive_if_include_does_not_displace_cpp_source_root_lookup() {
  assert_conditional_include_uses_source_root(DISABLED_INCLUDE);
}

#[test]
fn an_inactive_else_include_does_not_displace_cpp_source_root_lookup() {
  assert_conditional_include_uses_source_root(
    "#if 1\n#else\n#include \"../other/other.hpp\"\n#endif\n",
  );
}

#[test]
fn an_inactive_include_in_a_quoted_header_does_not_displace_cpp_source_root_lookup() {
  assert_conditional_include_uses_source_root("#include \"bridge.hpp\"\n");
}

const DISABLED_INCLUDE: &str = "#if 0\n#include \"../other/other.hpp\"\n#endif\n";

fn assert_conditional_include_uses_source_root(include: &str) {
  let repo = Repo::new();
  repo.write(
    "real/real.hpp",
    "struct RealTag {}; struct Root : RealTag {};\n",
  );
  repo.write(
    "other/other.hpp",
    "struct OtherTag {}; struct Root : OtherTag {};\n",
  );
  repo.write("real/bridge.hpp", DISABLED_INCLUDE);
  repo.write(
    "real/use.cpp",
    &format!("{include}#include <real.hpp>\nstruct Child : Root {{}};\n"),
  );
  assert_eq!(
    (children(&repo, "RealTag"), children(&repo, "OtherTag")),
    (
      vec![String::from("Child"), String::from("Root")],
      vec![String::from("Root")],
    ),
    "include directive {include:?}"
  );
}

#[test]
fn an_included_record_under_ifndef_does_not_displace_cpp_source_root_lookup() {
  assert_conditional_definition_uses_source_root("#ifndef SKIP_OTHER");
}

#[test]
fn an_included_record_under_if_defined_does_not_displace_cpp_source_root_lookup() {
  assert_conditional_definition_uses_source_root("#if defined(BUILD_OTHER)");
}

fn assert_conditional_definition_uses_source_root(condition: &str) {
  let repo = Repo::new();
  repo.write(
    "real/real.hpp",
    "struct RealTag {}; struct Root : RealTag {};\n",
  );
  repo.write(
    "other/other.hpp",
    &format!("{condition}\nstruct OtherTag {{}}; struct Root : OtherTag {{}};\n#endif\n"),
  );
  repo.write(
    "real/use.cpp",
    "#include <real.hpp>\n#define SKIP_OTHER\n#include \"../other/other.hpp\"\n\
     struct Child : Root {};\n",
  );
  assert_eq!(
    (children(&repo, "RealTag"), children(&repo, "OtherTag")),
    (
      vec![String::from("Child"), String::from("Root")],
      vec![String::from("Root")],
    ),
    "record directive {condition:?}"
  );
}
