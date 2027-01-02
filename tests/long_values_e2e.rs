//! An outline shows a short value of a constant, a variable or a field, and the beginning of
//! a long one (#383).

mod common;

use common::{stderr, stdout, Repo};

fn ok(r: &Repo, args: &[&str]) -> String {
  let out = r.run(args);
  assert!(out.status.success(), "{args:?}: {}", stderr(&out));
  stdout(&out)
}

/// `{v}` stands for a list of forty strings.
const FILES: &[(&str, &str, &str)] = &[
  (
    "a.rs",
    "pub const TABLE: &[&str] = &[{v}];\n",
    "pub const TABLE: &[&str] = &[\"item 0\", ",
  ),
  (
    "b.rs",
    "pub static b: [Option<&'static str>; 1 << 8] = [{v}];\n",
    "pub static b: [Option<&'static str>; 1 << 8] = [\"item 0\", ",
  ),
  (
    "b.ts",
    "export const type: Set<'read' | 'write it'> = [{v}];\n",
    "export const type: Set<'read' | 'write it'> = [\"item 0\", ",
  ),
  (
    "a.go",
    "package p\n\nvar Table = []string{{v}}\n",
    "var Table = []string{\"item 0\", ",
  ),
  (
    "A.java",
    "class A {\n  Prototype TABLE = Prototype.of({v});\n  enum E { ONE({v}) }\n}\n",
    "Prototype TABLE = Prototype.of(\"item 0\", ",
  ),
  (
    "A.cs",
    "class A {\n  static string[] Table = {{v}};\n}\n",
    "static string[] Table = {\"item 0\", ",
  ),
  (
    "a.kt",
    "val table = listOf({v})\nval later by lazy { listOf({v}) }\n",
    "val table = listOf(\"item 0\", ",
  ),
  (
    "a.scala",
    "object A { val table = Seq({v}) }\n",
    "val table = Seq(\"item 0\", ",
  ),
  (
    "a.ts",
    "export const table = [{v}];\nexport const Page = memo((p: P) => { show({v}); });\n",
    "export const table = [\"item 0\", ",
  ),
  (
    "c.ts",
    "export const table:Array<string>=[{v}];\n",
    "export const table:Array<string>=[\"item 0\", ",
  ),
];

fn repo() -> Repo {
  let items: Vec<String> = (0..40).map(|i| format!("\"item {i}\"")).collect();
  let r = Repo::new();
  for (file, text, _) in FILES {
    r.write(file, &text.replace("{v}", &items.join(", ")));
  }
  r
}

#[test]
fn a_long_value_ends_early() {
  let r = repo();
  for (file, _, head) in FILES {
    let map = ok(&r, &["map", file]);
    let row = map.lines().find(|l| l.trim_start().starts_with(head));
    let row = row.unwrap_or_else(|| panic!("{file}: {map}"));
    assert!(row.contains("...  L"), "{file}: {row}");
    for row in map.lines().filter(|l| !l.starts_with('#')) {
      assert!(row.len() < 130, "{file}: {row}");
    }
    let json = ok(&r, &["map", file, "--json", "--compact"]);
    assert!(!json.contains("item 30"), "{file}: {json}");
  }
}

/// So is a long type: only a value ends early.
#[test]
fn a_short_value_and_a_type_are_whole() {
  let r = Repo::new();
  r.write("a.rs", "pub const DEPTH: usize = 16;\n");
  let take =
    "(event: KeyboardEvent, state: AppState, elements: readonly Element[], app: App) => void";
  let order =
    r"'sorted by name' | 'sorted by date' | 'it\'s sorted by size' | 'sorted by owner' | 'by kind'";
  let label = "`sorted by ${string} = ${string}, and what else there is to say of the order of it`";
  let wide = "界".repeat(60);
  let state =
    "{ name: string; items: Item[]; total: number; isOpen: boolean; onClose: () => void }";
  r.write(
    "a.ts",
    &format!(
      "export const url = 'https://example.com/a/b/c';\nexport interface Keys {{\n  take: {take};\n}}\n\
       type State = {state};\nconst first: {state} = {{ name: 'the first one of them', items: [] }};\n\
       export type port = {state};\ninterface Sort {{\n  order: {order};\n  label: {label};\n}}\nconst wide = '{wide}';\n"
    ),
  );
  let hook =
    "int (*open)(struct inode *inode, struct file *file, unsigned int flags, void *private_data)";
  r.write("a.h", &format!("struct ops {{\n  {hook};\n}};\n"));
  r.write(
    "A.cs",
    "class A {\n  int Total => Enumerable.Range(1, 100).Select(n => n * 2).Where(n => n % 3 == 0).Sum() + 1 + 2 + 3;\n}\n",
  );
  let case =
    "Request(path: String = \"/\", uri: Uri, headers: Headers, body: EntityBody[IO], attributes: Vault)";
  r.write(
    "a.scala",
    &format!("enum Message:\n  case {case}\n  case Empty\n"),
  );
  let map = ok(&r, &["map", "."]);
  for row in [
    &format!("{case}  L2"),
    "pub const DEPTH: usize = 16  L1",
    "export const url = 'https://example.com/a/b/c'  L1",
    &format!("take: {take}  L3"),
    &format!("type State = {state}  L5"),
    &format!("export type port = {state}  L7"),
    &format!("order: {order}  L9"),
    &format!("label: {label}  L10"),
    &format!("const wide = '{wide}'  L12"),
    &format!("const first: {state} = {{ name: 'the first...  L6"),
    &format!("{hook}  L2"),
    "int Total => Enumerable.Range(1, 100).Select(n => n * 2).Where(n => n % 3 == 0).Sum() ...  L2",
  ] {
    assert!(map.contains(row), "{row}: {map}");
  }
}

#[test]
fn surface_shows_the_same() {
  let r = repo();
  r.write(
    "Cargo.toml",
    "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[lib]\npath = \"a.rs\"\n",
  );
  let surface = ok(&r, &["surface", ".", "--json"]);
  assert!(surface.contains("&[\\\"item 0\\\""), "{surface}");
  assert!(!surface.contains("item 30"), "{surface}");
}

#[test]
fn a_change_behind_the_cut_is_one() {
  let r = repo();
  r.commit("one");
  for (file, text, _) in FILES {
    let items: Vec<String> = (0..40).map(|i| format!("\"item {i}\"")).collect();
    let items = items.join(", ").replace("item 30", "item thirty");
    r.write(file, &text.replace("{v}", &items));
  }
  let diff = ok(&r, &["diff"]).to_lowercase();
  let names = ["table  l", "field b  l", "field type  l"];
  let is_one = |l: &&str| names.iter().any(|name| l.contains(name));
  let changed = diff.lines().filter(is_one);
  assert_eq!(changed.count(), FILES.len(), "{diff}");
}
