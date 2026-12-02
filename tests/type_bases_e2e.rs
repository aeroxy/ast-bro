//! A C++ or Kotlin type's base list reaches `implements` and the call graph's
//! type half (#178). Both adapters read every base list as empty: C++ looked
//! the `base_class_clause` up as a field, which it is not, and Kotlin looked for
//! a `delegation_specifiers` wrapper the bundled grammar does not have.

mod common;

use common::{stderr, stdout, Repo};
use std::process::Output;

fn ok(out: Output) -> String {
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  stdout(&out)
}

/// The type names a `map --json` declaration lists as its bases.
fn bases(r: &Repo, file: &str, name: &str) -> Vec<String> {
  let json: serde_json::Value = serde_json::from_str(&ok(r.run(&["map", file, "--json"]))).unwrap();
  let decl = json["files"][0]["declarations"]
    .as_array()
    .unwrap()
    .iter()
    .find(|d| d["name"] == name)
    .unwrap_or_else(|| panic!("no {name} in {json}"));
  decl["bases"]
    .as_array()
    .map(|b| b.iter().map(|t| t.as_str().unwrap().to_string()).collect())
    .unwrap_or_default()
}

#[test]
fn cpp_base_classes_are_recorded() {
  let r = Repo::new();
  r.write(
    "shapes.hpp",
    "class Shape { public: virtual double area() const = 0; };\n\
     class Circle : public Shape { public: double area() const override; };\n\
     template <typename T> class Base {};\n\
     class Derived : public Base<int> {};\n\
     namespace ns { struct Drawable {}; }\n\
     struct Sprite : public virtual ns::Drawable, private /* only */ Shape {};\n\
     class [[nodiscard]] Tagged : [[deprecated]] public Shape {};\n",
  );

  // The access specifiers, `virtual`, comments and attributes beside a base
  // are not bases.
  assert_eq!(bases(&r, "shapes.hpp", "Sprite"), ["ns::Drawable", "Shape"]);
  assert_eq!(bases(&r, "shapes.hpp", "Tagged"), ["Shape"]);
  let shape = ok(r.run(&["implements", "Shape", "."]));
  assert!(shape.contains("# 3 match(es)"), "{shape}");
  assert!(
    shape.contains("Circle") && shape.contains("Sprite"),
    "{shape}"
  );
  let base = ok(r.run(&["implements", "Base", "."]));
  assert!(base.contains("Derived"), "{base}");
  let drawable = ok(r.run(&["implements", "Drawable", "."]));
  assert!(drawable.contains("Sprite"), "{drawable}");

  let ancestors = ok(r.run(&["callees", "Circle", "."]));
  assert!(ancestors.contains("class Shape"), "{ancestors}");
  let implementors = ok(r.run(&["callers", "Shape", "."]));
  assert!(
    implementors.contains("3 implementation(s)"),
    "{implementors}"
  );
  for implementor in ["class Circle", "struct Sprite", "class Tagged"] {
    assert!(
      implementors.contains(implementor),
      "{implementor}: {implementors}"
    );
  }

  // A base the parser had to invent leaves no empty name behind.
  r.write("broken.hpp", "struct Broken : public {};\n");
  assert!(bases(&r, "broken.hpp", "Broken").is_empty());
}

#[test]
fn kotlin_supertypes_are_recorded() {
  let r = Repo::new();
  r.write(
    "Repo.kt",
    "interface Repo { fun load(): String }\n\
     open class BaseRepo\n\
     class RepoImpl : BaseRepo(), Repo { override fun load() = \"x\" }\n\
     class Cached(private val inner: Repo) : Repo by inner\n\
     interface Sub : Repo\n\
     object Single : BaseRepo(), Repo { override fun load() = \"y\" }\n",
  );

  assert_eq!(bases(&r, "Repo.kt", "RepoImpl"), ["BaseRepo", "Repo"]);
  let repo = ok(r.run(&["implements", "Repo", "."]));
  assert!(repo.contains("# 4 match(es)"), "{repo}");
  for implementor in ["RepoImpl", "Cached", "Sub", "Single"] {
    assert!(repo.contains(implementor), "{implementor}: {repo}");
  }
  let base = ok(r.run(&["implements", "BaseRepo", "."]));
  assert!(base.contains("# 2 match(es)"), "{base}");

  let ancestors = ok(r.run(&["callees", "RepoImpl", "."]));
  assert!(ancestors.contains("BaseRepo"), "{ancestors}");
}
