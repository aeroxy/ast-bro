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
fn an_accessor_on_its_own_line_is_its_property_s() {
  let r = Repo::new();
  let source = "\
fun label(): String = \"x\"
fun store(v: Int) {}
val top: String
    get() = label()

class Cart {
    val name: String
        // the label
        get() = label()
    var level: Int = 0
        get() { return field }
        private set(v) { store(v) }
    val plain = 1
}
";
  // With and without a package, which holds the declarations then.
  for (file, text) in [
    ("C.kt", source.to_string()),
    ("P.kt", format!("package p\n{source}")),
  ] {
    r.write(file, &text);
    let lines = text.lines().count() - source.lines().count();
    let json = map(&r, &["map", file, "--json", "--compact"]);
    let doc: serde_json::Value = serde_json::from_str(&json).unwrap();
    let mut found = Vec::new();
    let mut walk = vec![doc["files"][0]["declarations"].clone()];
    while let Some(decls) = walk.pop() {
      for d in decls.as_array().into_iter().flatten() {
        let line = |key: &str| d[key].as_u64().unwrap() as usize - lines;
        let name = d["name"].as_str().unwrap().to_string();
        if ["top", "name", "level", "plain"].contains(&name.as_str()) {
          let kind = d["kind"].as_str().unwrap().to_string();
          found.push((name, kind, line("start_line"), line("end_line")));
        }
        walk.push(d["children"].clone());
      }
    }
    found.sort();
    let found: Vec<_> = found
      .iter()
      .map(|(n, k, a, b)| (&**n, &**k, *a, *b))
      .collect();
    let want = [
      ("level", "property", 10, 12),
      ("name", "property", 7, 9),
      ("plain", "field", 13, 13),
      ("top", "property", 3, 4),
    ];
    assert_eq!(found, want, "{file}");
  }
  let callers = map(&r, &["callers", "C.kt:label", "."]);
  for caller in ["C.kt::top", "C.kt::Cart::name"] {
    assert!(callers.contains(caller), "{caller}: {callers}");
  }
  let callers = map(&r, &["callers", "C.kt:store", "."]);
  assert!(callers.contains("C.kt::Cart::level"), "{callers}");
}

#[test]
fn an_accessor_is_found_past_an_annotation_or_a_where() {
  let r = Repo::new();
  let source = "\
val A.k: Int
    @Suppress(\"X\")
    get() = first()
val <T> A.a: T
    where T : Any
    get() = second()
val flush: Int
get() = third()
class K { val beside: Int; get() = fourth() }
val late: Int
// a note

get() = fifth()
class L {
    var noted = 1
    // a note
    set(v) { sixth() }
}
fun first() = 1
fun second() = 2
fun third() = 3
fun fourth() = 4
fun fifth() = 5
fun sixth() = 6
";
  r.write("a.kt", source);
  let outline = map(&r, &["map", "a.kt"]);
  for line in [
    "val A.k: Int  L1-3",
    "val <T> A.a: T  L4-6",
    "val flush: Int  L7-8",
    "val late: Int  L10-13",
    "var noted = 1  L15-17",
  ] {
    assert!(outline.contains(line), "{line}: {outline}");
  }
  for (target, caller) in [
    ("first", "a.kt::k"),
    ("second", "a.kt::a"),
    ("third", "a.kt::flush"),
    ("fourth", "a.kt::K::beside"),
    ("fifth", "a.kt::late"),
    ("sixth", "a.kt::L::noted"),
  ] {
    let callers = map(&r, &["callers", target, "."]);
    assert!(callers.contains(caller), "{target}: {callers}");
  }
}

/// A line of a script that reads like an accessor is a call.
#[test]
fn a_function_has_no_accessor() {
  let r = Repo::new();
  r.write("s.kts", "fun prev() = 1\nset(x) { f1() }\n");
  let broken = "class Foo {\n    val a = 1\n    init { a }\n    get() = 2\n}\nget() = label()\n";
  r.write("b.kt", broken);
  r.write("u.kt", "fun user() = prev()\n");
  r.write(
    "t.kts",
    "val a = 1\n@Suppress(\"X\")\nbar()\nset(x) { far() }\nwhere = 2\nset(y) { far() }\n\
     for (x in a)\n    set(x) { far() }\nval b = 1; bar(); set(x) { far() }\nfun far() {}\n",
  );
  let outline = map(&r, &["map", "s.kts"]);
  assert!(outline.contains("fun prev()  L1\n"), "{outline}");
  let outline = map(&r, &["map", "b.kt"]);
  assert!(
    outline.contains("class Foo  L1-5\n    val a = 1  L2\n"),
    "{outline}"
  );
  let outline = map(&r, &["map", "t.kts"]);
  assert!(outline.contains("val a = 1  L1\n"), "{outline}");
  let callers = map(&r, &["callers", "prev", "."]);
  assert!(callers.contains("u.kt::user"), "{callers}");
  let callers = map(&r, &["callers", "far", "."]);
  assert!(callers.starts_with("# 0 caller(s)"), "{callers}");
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
