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
    "val <T> A.a: T where T : Any  L4-6",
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
  for variable in ["t.kts::a ", "t.kts::b "] {
    assert!(!callers.contains(variable), "{callers}");
  }
}

/// A `fun interface` is an interface (#326), and hides nothing of the class around it.
#[test]
fn a_fun_interface_is_outlined() {
  let r = Repo::new();
  let text = "\
package p

fun interface Sam {
  fun go(x: Int): Int
}

abstract class Listener {
  open fun start() {
  }

  fun interface Factory {
    fun create(): Listener
  }
}

class Impl : Sam {
  override fun go(x: Int) = x
}
";
  r.write("S.kt", text);
  let outline = map(&r, &["map", "S.kt"]);
  for line in [
    "    fun interface Sam  L3-5",
    "        fun go(x: Int): Int  L4",
    "    abstract class Listener  L7-14",
    "        open fun start()  L8-9",
    "        fun interface Factory  L11-13",
    "            fun create(): Listener  L12",
  ] {
    assert!(outline.lines().any(|l| l == line), "{line}: {outline}");
  }
  assert!(!outline.contains("parse error"), "{outline}");
  let found = map(&r, &["implements", "Sam", "."]);
  assert!(found.contains("Impl"), "{found}");
}

#[test]
fn a_body_on_one_line_is_outlined() {
  let r = Repo::new();
  let text = "\
object Single { val levy = make() }
interface Plain { fun go() }
class Cart { fun total() {} }
class Shop(val name: String) { companion object { fun open() = 1 } }
enum class Mode { ON, OFF; fun flip() {} }
fun make() = listOf(1).map { it }
data object Empty { override fun toString() = \"}\" }
fun run() = each(object : Plain { override fun go() { make() } })
";
  r.write("one.kt", text);
  let outline = map(&r, &["map", "one.kt"]);
  for line in [
    "object Single  L1",
    "    val levy = make()  L1",
    "interface Plain  L2",
    "    fun go()  L2",
    "class Cart  L3",
    "    fun total()  L3",
    "        fun open()  L4",
    "enum class Mode  L5",
    "    fun flip()  L5",
    "fun make()  L6",
    "data object Empty  L7",
    "    override fun toString()  L7",
    "fun run()  L8",
  ] {
    assert!(outline.lines().any(|l| l == line), "{line}: {outline}");
  }
  assert!(!outline.contains("parse error"), "{outline}");
  let callers = map(&r, &["callers", "make", "."]);
  assert!(callers.contains("one.kt::Single::levy"), "{callers}");
  let callees = map(&r, &["callees", "run", "."]);
  assert!(callees.starts_with("# 1 callee(s)"), "{callees}");
  // The lines are right behind blank ones and a byte order mark.
  for head in ["\n\n\n", "\u{feff}", "\u{feff}\n\n\n", "// é\n\n\n"] {
    r.write("one.kt", &format!("{head}{text}"));
    let moved = head.matches('\n').count();
    let found = map(&r, &["map", "one.kt"]);
    let line = |row: &str| {
      let (text, line) = row.rsplit_once("  L")?;
      Some(format!("{text}  L{}", line.parse::<usize>().ok()? + moved))
    };
    let want: Vec<_> = outline.lines().skip(1).filter_map(line).collect();
    let rows = found.lines().skip(1).filter(|l| !l.is_empty());
    assert_eq!(rows.collect::<Vec<_>>(), want, "{head:?}");
  }
}

/// What a string or a comment holds stays as it is, and so does the line above.
#[test]
fn what_is_read_again_changes_nothing_else() {
  let r = Repo::new();
  let text = "\
@Dsl
internal abstract class Config {
  private val dot = value
  /** All. */
  public fun allow() { make() }

  // Keep internal
  public fun more() { make() }

  @A
  @B(\"b\")
  private data class Held(val a: Int) {
    public companion object {
      public fun one(): Int = 1
    }
  }

  public companion object {
    public fun all(): Int = 1
  }
}

object Single { val text = \"${make() }, a }\" }
private val two = object : Plain { val text = \"${make() }\" } to 1

@Dsl
public enum class Mode {
  ON, OFF;

  public companion object {
    public fun one(): Int = 1
  }
  public fun flip() {}
}

fun make() = 1
";
  r.write("one.kt", text);
  let outline = map(&r, &["map", "one.kt"]);
  for line in [
    "@Dsl internal abstract class Config  L1-21",
    "    private val dot = value  L3",
    "    /** All. */",
    "    public fun allow()  L5",
    "    public fun more()  L8",
    "    @A @B(\"b\") private data class Held(val a: Int)  L10-16",
    "object Single  L23",
    "    val text = \"${make() }, a }\"  L23",
    "private val two = object : Plain { val text = \"${make() }\" } to 1  L24",
    "@Dsl public enum class Mode  L26-34",
    "    ON  L28",
    "    public fun flip()  L33",
  ] {
    assert!(outline.lines().any(|l| l == line), "{line}: {outline}");
  }
  assert!(!outline.contains("parse error"), "{outline}");
}

/// Modifiers alone can be enough for the parser to take a declaration for a call.
#[test]
fn a_declaration_with_many_modifiers_is_outlined() {
  let r = Repo::new();
  let text = "\
package p

internal external interface Console {
    fun error(s: String)
}

internal actual abstract external class Window {
    fun clear(handle: Int)
}

fun make() = 1
";
  r.write("one.kt", text);
  let outline = map(&r, &["map", "one.kt"]);
  for line in [
    "    internal external interface Console  L3-5",
    "        fun error(s: String)  L4",
    "    internal actual abstract external class Window  L7-9",
    "    fun make()  L11",
  ] {
    assert!(outline.lines().any(|l| l == line), "{line}: {outline}");
  }
}

/// A comment in a head is no part of it, whatever it holds.
#[test]
fn a_comment_stands_in_a_head() {
  let r = Repo::new();
  let text = "\
@Table(
  name = \"a\", // user's (table
)
class A

@Serializable
// The empty state.
private data object Empty

/* One /* in */ a { */ private data object Own {
  val a = 1
}

object B { val c = 1 }
fun make() = 1

// This one is not private
data object List {
  val a = 1
}
@Query(\"\"\"
  select \")\" from a
\"\"\") private data object Rows {
  val a = 1
}
object Tab {\tval c = 1\t}
/** One /* in */ a doc. */
fun take() = 1
";
  r.write("one.kt", text);
  let outline = map(&r, &["map", "one.kt"]);
  for line in [
    "@Serializable private data object Empty  L6-8",
    "private data object Own  L10-12",
    "object B  L14",
    "fun make()  L15",
    "data object List  L18-20",
    "object Tab  L26",
    "/** One /* in */ a doc. */",
  ] {
    assert!(outline.lines().any(|l| l == line), "{line}: {outline}");
  }
  assert!(outline.contains(") class A  L1-4"), "{outline}");
  assert!(
    outline.contains(") private data object Rows  L21-25"),
    "{outline}"
  );
}

/// A line above that ends in a modifier's name can belong to an expression or an annotation.
#[test]
fn a_head_ends_where_a_statement_does() {
  let r = Repo::new();
  let text = "\
import kotlin.io.println
/** Own doc. */
@Of<Int>(\"a b\") internal
data object Own {
  val a = 1
}

@[A B(\"a b\")]
private data object List {
  private val dot =
    value
  val b = 1
}

@Dsl
internal abstract class Config {
  private val dot =
    value
  public fun allow() { make() }

  public companion object {
    public fun all(): Int = 1
  }
}
fun make() = 1
";
  r.write("one.kt", text);
  let outline = map(&r, &["map", "one.kt"]);
  for line in [
    "/** Own doc. */",
    "@Of<Int>(\"a b\") internal data object Own  L3-6",
    "@[A B(\"a b\")] private data object List  L8-13",
    "@Dsl internal abstract class Config  L15-24",
    "    private val dot = value  L17-18",
    "    public fun allow()  L19",
  ] {
    assert!(outline.lines().any(|l| l == line), "{line}: {outline}");
  }
  assert!(!outline.contains("parse error"), "{outline}");
}

/// The head of a file's first declaration is taken out as any other.
#[test]
fn the_first_declaration_keeps_its_head() {
  let r = Repo::new();
  for head in ["", "\n\n", "\u{feff}", "// é\n"] {
    let text = "private data object Own {\n  val levy = 1\n}\nfun make() = 1\n";
    r.write("one.kt", &format!("{head}{text}"));
    let outline = map(&r, &["map", "one.kt"]);
    let first = 1 + head.matches('\n').count();
    let want = format!("private data object Own  L{first}-{}", first + 2);
    assert!(outline.lines().any(|l| l == want), "{head:?}: {outline}");
    let shown = map(&r, &["show", "one.kt", "Own"]);
    assert!(
      shown.contains("private data object Own {"),
      "{head:?}: {shown}"
    );
    let public = map(&r, &["map", "one.kt", "--no-private"]);
    assert!(!public.contains("Own"), "{head:?}: {public}");
  }
}

/// Lines broken in a body change no value.
#[test]
fn a_body_in_more_lines_is_the_same() {
  let r = Repo::new();
  r.write(
    "one.kt",
    "object Single { val levy = make() }\nfun make() = 1\n",
  );
  r.commit("one");
  let text = "object Single {\n  val levy = make()\n}\nfun make() = 1\n";
  r.write("one.kt", text);
  let diff = map(&r, &["diff"]);
  assert!(diff.contains("0 change(s)"), "{diff}");
}

/// A `data object` at the top of a file reads as a value, with something behind it.
#[test]
fn a_data_object_is_outlined() {
  let r = Repo::new();
  let text = "\
/** Nothing. */
data object Empty {
  override fun toString() = make()
}

private data object Own {
  val levy = 1
}

internal
data object Late { val late = 1 }

object None

private object Nothing
class Box {
  val size = 1
}

fun make() = \"\"
";
  r.write("one.kt", text);
  let outline = map(&r, &["map", "one.kt"]);
  for line in [
    "/** Nothing. */",
    "data object Empty  L2-4",
    "    override fun toString()  L3",
    "private data object Own  L6-8",
    "    val levy = 1  L7",
    "internal data object Late  L10-11",
    "    val late = 1  L11",
    "object None  L13",
    "private object Nothing  L15",
    "class Box  L16-18",
    "    val size = 1  L17",
    "fun make()  L20",
  ] {
    assert!(outline.lines().any(|l| l == line), "{line}: {outline}");
  }
  let callers = map(&r, &["callers", "make", "."]);
  assert!(callers.contains("one.kt::Empty::toString"), "{callers}");
}

/// The grammar reads an annotated class with modifiers as an expression where it holds a
/// companion with modifiers.
#[test]
fn a_class_with_a_public_companion_is_outlined() {
  let r = Repo::new();
  let text = "\
package p

@Dsl
internal abstract class Config {
    private val dot = \"*.\"

    public companion object {
        public fun all(): Int = 1
    }

    public fun allow() { make() }
}

public fun Config.more() { make() }

fun make() {}

@Dsl(\"a\")
class Plain {
    public companion object {
        public fun one(): Int = 1
    }
}
";
  r.write("C.kt", text);
  let outline = map(&r, &["map", "C.kt"]);
  for line in [
    "    @Dsl internal abstract class Config  L3-12",
    "        private val dot = \"*.\"  L5",
    "        public fun allow()  L11",
    "            public fun all(): Int  L8",
    "    @Dsl(\"a\") class Plain  L18-23",
  ] {
    assert!(outline.lines().any(|l| l == line), "{line}: {outline}");
  }
  let public = map(&r, &["map", "C.kt", "--json", "--compact"]);
  assert!(public.contains(r#""name":"Config""#), "{public}");
  assert!(public.contains(r#""visibility":"internal""#), "{public}");
  let callers = map(&r, &["callers", "make", "."]);
  for caller in ["C.kt::p::Config::allow", "C.kt::p::more"] {
    assert!(callers.contains(caller), "{caller}: {callers}");
  }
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
