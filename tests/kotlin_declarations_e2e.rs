//! A Kotlin property, a constructor `val`, an enum entry and a type alias
//! are outlined (#66). The adapter looked them up by node names another
//! Kotlin grammar uses (`identifier`, `class_parameters`, a bare `val`),
//! which the bundled one spells `simple_identifier`, `type_identifier` and
//! `binding_pattern_kind`, so `map` showed a class with methods only and an
//! enum with no entries.

mod common;

use common::{stderr, stdout, Repo};

const SOURCE: &str = "enum class Color { RED, GREEN }\n\n\
class Widget(val id: Int, private var name: String, plain: Int) {\n    \
val computed: Int get() = 1\n    var count: Int = 0\n    @JvmField val flag = true\n    \
fun go() {}\n}\n\ntypealias Ids = List<Int>\n\nobject Registry {\n    \
val items = mutableListOf<Int>()\n}\n\nval top = 1\n";

fn map(r: &Repo, args: &[&str]) -> String {
  let out = r.run(args);
  assert!(out.status.success(), "{args:?}: stderr: {}", stderr(&out));
  stdout(&out)
}

#[test]
fn properties_entries_and_aliases_are_outlined() {
  let r = Repo::new();
  r.write("W.kt", SOURCE);
  let out = map(&r, &["map", "W.kt", "--include-fields"]);
  for line in [
    "    RED  L1",
    "    GREEN  L1",
    "    val id: Int  L3",
    "    private var name: String  L3",
    "    val computed: Int  L4",
    "    var count: Int = 0  L5",
    "    @JvmField val flag = true  L6",
    "typealias Ids = List<Int>  L10",
    "    val items = mutableListOf<Int>()  L13",
    "val top = 1  L16",
  ] {
    assert!(out.contains(line), "missing {line:?}:\n{out}");
  }
  // A constructor parameter without `val` or `var` is no property.
  assert!(!out.contains("plain: Int  L"), "{out}");
}

#[test]
fn a_property_with_an_accessor_is_a_property_and_one_without_a_field() {
  let r = Repo::new();
  r.write("W.kt", SOURCE);
  let doc: serde_json::Value =
    serde_json::from_str(&map(&r, &["map", "W.kt", "--json", "--include-fields"])).unwrap();
  let widget = doc["files"][0]["declarations"]
    .as_array()
    .unwrap()
    .iter()
    .find(|d| d["name"] == "Widget")
    .expect("Widget");
  let kind = |name: &str| {
    widget["children"]
      .as_array()
      .unwrap()
      .iter()
      .find(|c| c["name"] == name)
      .map(|c| c["kind"].as_str().unwrap_or_default().to_string())
  };
  assert_eq!(kind("computed").as_deref(), Some("property"), "{widget}");
  assert_eq!(kind("count").as_deref(), Some("field"), "{widget}");
  assert_eq!(kind("id").as_deref(), Some("field"), "{widget}");
}

#[test]
fn an_enum_class_is_an_enum() {
  let r = Repo::new();
  r.write(
    "E.kt",
    "interface HasLabel\nenum class Suit : HasLabel { A, B }\nclass Tag\n",
  );
  let doc = map(&r, &["map", "E.kt", "--json", "--compact"]);
  let doc: serde_json::Value = serde_json::from_str(&doc).unwrap();
  let decls = doc["files"][0]["declarations"].as_array().unwrap();
  let kinds: Vec<_> = decls.iter().map(|d| d["kind"].as_str().unwrap()).collect();
  assert_eq!(kinds, ["interface", "enum", "class"]);
}
