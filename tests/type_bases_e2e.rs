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

/// A base written through a generic outer type is matched by its own name,
/// not the outer one's (#212), in `implements` and in the call graph.
#[test]
fn a_base_through_a_generic_outer_type_is_the_inner_type() {
  let r = Repo::new();
  r.write(
    "Sub.java",
    "class Outer<T> { class Inner {} }\nclass Sub extends Outer<String>.Inner {}\n",
  );
  r.write(
    "box.hpp",
    "template <class T> struct Box { struct type {}; };\nstruct type {};\nstruct S : Box<int>::type {};\n",
  );
  r.write(
    "Sub2.kt",
    "class Wrap<T> { open inner class Part }\nclass Sub2 : Wrap<Int>.Part()\n",
  );
  let inner = ok(r.run(&["implements", "Inner", "."]));
  assert!(inner.contains("class Sub"), "{inner}");
  let outer = ok(r.run(&["implements", "Outer", "."]));
  assert!(outer.contains("# 0 match(es)"), "{outer}");
  let ty = ok(r.run(&["implements", "type", "."]));
  assert!(ty.contains("class S") || ty.contains("struct S"), "{ty}");
  let boxed = ok(r.run(&["implements", "Box", "."]));
  assert!(boxed.contains("# 0 match(es)"), "{boxed}");
  let part = ok(r.run(&["implements", "Part", "."]));
  assert!(part.contains("class Sub2"), "{part}");
  // The call graph keys bases the same way, and resolves the base to the
  // declared inner class rather than leaving it external.
  let ancestors = ok(r.run(&["callees", "Sub", ".", "--hide-external"]));
  assert!(ancestors.contains("class Inner"), "{ancestors}");
}

/// A Scala type projection is recorded as a base, by its inner type; a Rust
/// trait whose arguments hold a function arrow keeps its own name.
#[test]
fn projections_and_arrows_keep_the_base_they_name() {
  let r = Repo::new();
  r.write(
    "P.scala",
    "class Outer[T] { class Inner }\nclass Sub extends Outer[Int]#Inner\n",
  );
  r.write(
    "lib.rs",
    "pub trait Base<F> {}\npub struct Sub;\nimpl Base<fn() -> u32> for Sub {}\n",
  );
  let inner = ok(r.run(&["implements", "Inner", "."]));
  assert!(inner.contains("class Sub"), "{inner}");
  let base = ok(r.run(&["implements", "Base", "."]));
  assert!(base.contains("Sub"), "{base}");
}

/// A type meets its bases and implementors only in its language family, as
/// a bare call meets its target (#176): a TypeScript class extending a
/// package's `Base` does not meet a Python `Base`. Kotlin extending Java is
/// one family.
#[test]
fn bases_stay_in_their_language_family() {
  let r = Repo::new();
  r.write(
    "base.py",
    "class Base:\n    def save(self):\n        pass\n",
  );
  r.write(
    "child.ts",
    "import { Base } from \"some-lib\";\nexport class Child extends Base {\n  run() { return 1; }\n}\n",
  );
  r.write("sub.py", "class Sub(Base):\n    pass\n");
  r.write(
    "Animal.java",
    "public class Animal { public void eat() {} }\n",
  );
  r.write("Dog.kt", "class Dog : Animal()\n");

  let child = ok(r.run(&["callees", "Child", "."]));
  assert!(child.contains("[external] Base"), "{child}");
  assert!(!child.contains("base.py"), "{child}");
  let base = ok(r.run(&["callers", "Base", "."]));
  assert!(base.contains("sub.py"), "{base}");
  assert!(!base.contains("child.ts"), "{base}");
  let animal = ok(r.run(&["callers", "Animal", "."]));
  assert!(animal.contains("Dog.kt"), "{animal}");
}

#[test]
fn a_comment_inside_a_python_base_list_is_no_base() {
  // SQLAlchemy's `DeclarativeAttributeIntercept` carries a comment line
  // between its bases, which was recorded as a base and printed inside the
  // signature (#79).
  let r = Repo::new();
  r.write(
    "c.py",
    "class Base: ...\nclass Other: ...\n\n\nclass A(\n    Base,\n    # Inspectable is used only by the mypy plugin\n    Other,  # trailing note\n):\n    pass\n",
  );
  assert_eq!(bases(&r, "c.py", "A"), ["Base", "Other"]);
  let map = ok(r.run(&["map", "c.py"]));
  assert!(map.contains("class A(Base, Other)"), "{map}");
  assert!(!map.contains("Inspectable"), "{map}");
}

#[test]
fn direct_implements_does_not_claim_transitive_matches() {
  // The CLI header said "(incl. transitive)" under --direct too (#80); MCP
  // already said it only for a transitive walk.
  let r = Repo::new();
  r.write(
    "A.java",
    "interface Base {}\nclass Mid implements Base {}\nclass Leaf extends Mid {}\n",
  );
  let direct = ok(r.run(&["implements", "Base", ".", "--direct"]));
  assert!(
    direct.starts_with("# 1 match(es) for 'Base':\n"),
    "{direct}"
  );
  assert!(
    direct.contains("class Mid") && !direct.contains("Leaf"),
    "{direct}"
  );
  let all = ok(r.run(&["implements", "Base", "."]));
  assert!(
    all.starts_with("# 2 match(es) for 'Base' (incl. transitive):\n"),
    "{all}"
  );
}

#[test]
fn javascript_base_classes_are_recorded() {
  // The JavaScript grammar has no `extends_clause`: the base expression sits
  // directly under `class_heritage` (#304).
  let r = Repo::new();
  r.write(
    "shapes.js",
    "export class Base {}\nexport class Child extends Base {}\nexport class Spaced extends /* why */ ns.Base {}\nexport class Alone {}\n",
  );
  assert_eq!(bases(&r, "shapes.js", "Child"), ["Base"]);
  assert_eq!(bases(&r, "shapes.js", "Spaced"), ["ns.Base"]);
  assert!(bases(&r, "shapes.js", "Alone").is_empty());
  let implementors = ok(r.run(&["implements", "Base", "."]));
  assert!(implementors.contains("class Child"), "{implementors}");
}

#[test]
fn javascript_parenthesized_base_is_unwrapped() {
  let r = Repo::new();
  r.write("p.js", "class Base {}\nclass Child extends (Base) {}\n");
  assert_eq!(bases(&r, "p.js", "Child"), ["Base"]);
  let implementors = ok(r.run(&["implements", "Base", "."]));
  assert!(implementors.contains("class Child"), "{implementors}");
}

#[test]
fn javascript_base_expression_forms() {
  let r = Repo::new();
  r.write(
    "f.js",
    "class Nested extends (/* why */ (ns.Base)) {}\nclass Dotted extends ns./* why */Base {}\nclass Empty extends null {}\nclass Wrapped extends (null) {}\n",
  );
  assert_eq!(bases(&r, "f.js", "Nested"), ["ns.Base"]);
  assert_eq!(bases(&r, "f.js", "Dotted"), ["ns.Base"]);
  assert!(bases(&r, "f.js", "Empty").is_empty());
  assert!(bases(&r, "f.js", "Wrapped").is_empty());
}
