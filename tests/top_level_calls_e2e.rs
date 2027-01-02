//! A call in no declaration has its file as the caller (#345). Most of the tests in
//! JavaScript and TypeScript are such calls, in the callback of a `describe`.

mod common;

use common::{stderr, stdout, Repo};

fn ok(r: &Repo, args: &[&str]) -> String {
  let out = r.run(args);
  assert!(out.status.success(), "{args:?}: {}", stderr(&out));
  stdout(&out).replace('\\', "/")
}

fn cart() -> Repo {
  let r = Repo::new();
  r.write(
    "src/cart.ts",
    "export function total(xs: number[]) {\n  return xs.length;\n}\nexport class Cart {\n  add() { return total([]); }\n}\n",
  );
  r.write(
    "src/cart.test.ts",
    "\
import { Cart, total } from './cart';

describe('cart', () => {
  let cart: Cart;
  it('adds up', () => {
    expect(total([1, 2])).toBe(3);
    cart = new Cart();
    cart.add();
  });
  it('is empty', () => { expect(total([])).toBe(0); });
});
",
  );
  r
}

#[test]
fn a_test_is_a_caller() {
  let r = cart();
  let callers = ok(&r, &["callers", "total", ".", "--tests"]);
  let rows: Vec<&str> = callers.lines().skip(1).collect();
  assert_eq!(
    rows,
    ["src/cart.test.ts:6, 10 depth=1 src/cart.test.ts::<module>  (Exact)"]
  );
  let callers = ok(&r, &["callers", "Cart.add", "."]);
  assert!(
    callers.contains("src/cart.test.ts:8     depth=1 src/cart.test.ts::<module>  (Exact)"),
    "{callers}"
  );
  let impact = ok(&r, &["impact", "total", "."]);
  assert!(
    impact.contains("module <module>  (src/cart.test.ts)"),
    "{impact}"
  );
  r.commit("one");
  r.write(
    "src/cart.ts",
    "export function total(xs: number[]) {\n  return 1;\n}\n",
  );
  let review = ok(&r, &["review"]);
  assert!(
    review.contains("depth 2: 1 of 1 changed function(s)"),
    "{review}"
  );
  // A line of the file that changed with the function is none that it left behind.
  r.commit("two");
  r.write(
    "src/cart.ts",
    "export function total(xs: number[], tax: number) {\n  return tax;\n}\n",
  );
  let test = std::fs::read_to_string(r.path().join("src/cart.test.ts")).unwrap();
  r.write(
    "src/cart.test.ts",
    &test.replace("total([1, 2])", "total([1, 2], 3)"),
  );
  let review = ok(&r, &["review"]);
  let site = |line: u32| {
    let at = format!("src/cart.test.ts:{line} ");
    let row = review.lines().find(|l| l.contains(&at));
    row
      .unwrap_or_else(|| panic!("{line}: {review}"))
      .to_string()
  };
  assert!(!site(6).contains("(unchanged)"), "{review}");
  assert!(site(10).contains("(unchanged)"), "{review}");
  let context = ok(&r, &["context", "total", "."]);
  assert!(
    context.contains("module <module> (src/cart.test.ts:6,")
      && context.contains("expect(total([1, 2], 3)).toBe(3);"),
    "{context}"
  );
  // An update gives what a rebuild does.
  let updated = ok(&r, &["callees", "<module>", "."]);
  assert_eq!(updated, ok(&r, &["callees", "<module>", ".", "--rebuild"]));
  let context = ok(&r, &["context", "src/cart.test.ts::<module>", "."]);
  assert!(!context.contains("parse failure"), "{context}");
}

/// `review` marks a call in no declaration as unchanged when no line of it changed, whatever
/// did around it or in a callback.
#[test]
fn a_call_of_a_file_is_unchanged_by_its_lines() {
  let r = Repo::new();
  r.write(
    "cart.ts",
    "export function total(xs: number[]) {\n  return xs;\n}\n",
  );
  let base = "\
import { total } from './cart';

test('total', () => total(
  ['(', \"it's\"],
));
test('comments', () => {
  total(
    [1, 2], // step 1)
  );
  total([3], // see foo(
  );
  const last = 1;
});
test('beside', () => { const x = subtotal(1) + total(
    [4]); });
test('removed', () => {
  total(
    [5],
    1,
  );
});
total(() => {
  return [6];
}, 7);
total(() => {
  return [8];
}, 9);
test('sum', () => { expect(total([10])).toEqual({
  sum: 10,
}); });
";
  r.write("cart.test.ts", base);
  r.commit("one");
  r.write(
    "cart.ts",
    "export function total(xs: number[], tax: number) {\n  return tax;\n}\n",
  );
  let head = base
    .replace("it's\"],\n", "it's\"],\n  3,\n")
    .replace("step 1)\n", "step 1)\n    3,\n")
    .replace("last = 1", "last = 2")
    .replace("[4])", "[4],\n    3)")
    .replace("    1,\n", "")
    .replace("return [6]", "return [66]")
    .replace("}, 9)", "}, 99)")
    .replace("sum: 10", "sum: 11");
  r.write("cart.test.ts", &head);
  let review = ok(&r, &["review"]);
  let rows = review.lines().filter_map(|row| {
    let line = row.split("cart.test.ts:").nth(1)?.split(' ').next()?;
    Some((line.parse().ok()?, row.contains("(unchanged)")))
  });
  let mut found: Vec<(usize, bool)> = rows.collect();
  found.sort_unstable();
  let want = [
    (3, false),
    (8, false),
    (12, true),
    (16, false),
    (20, false),
    (24, true),
    (27, false),
    (30, true),
  ];
  assert_eq!(found, want, "{review}");
}

#[test]
fn a_script_is_a_caller() {
  let r = Repo::new();
  for (file, text, target) in [
    (
      "app.py",
      "def build():\n    return 1\n\n\nif __name__ == '__main__':\n    build()\n",
      "build",
    ),
    (
      "cart_spec.rb",
      "def calc\n  1\nend\n\ndescribe 'cart' do\n  it('adds up') { calc() }\nend\n",
      "calc",
    ),
    (
      "index.php",
      "<?php\nnamespace App;\nfunction boot() { return 1; }\nif (true) { boot(); }\nboot();\n",
      "boot",
    ),
    (
      "Program.cs",
      "Setup.Run();\nclass Setup { public static void Run() {} }\n",
      "Setup.Run",
    ),
    ("build.kts", "fun wire() = 1\nwire()\n", "wire"),
    (
      "CartTest.php",
      "<?php\nfunction sum() { return 1; }\nit('adds', function () { sum(); });\n",
      "sum",
    ),
    (
      "lib.js",
      "function helper() {}\nmodule.exports = { run: () => helper() };\n",
      "helper",
    ),
  ] {
    r.write(file, text);
    let callers = ok(&r, &["callers", target, "."]);
    let row = format!("{file}::<module>  (Exact)");
    assert!(callers.contains(&row), "{file}: {callers}");
  }
}

/// A function that is called where it is written has no name, and the last statement of a
/// file needs no line end.
#[test]
fn a_file_of_one_statement_has_its_calls() {
  let r = Repo::new();
  r.write("lib.ts", "export function total() { return 1; }\n");
  r.write("a.ts", "total()");
  r.write("b.ts", "(async () => {\n  await wait((total)());\n})();\n");
  r.write("c.ts", "(async () => { await total(); })();\n");
  let rows = |file: &str| {
    let out = ok(&r, &["callees", &format!("{file}::<module>"), "."]);
    let rows = out.lines().skip(1).map(str::to_string);
    rows.collect::<Vec<_>>()
  };
  assert_eq!(rows("a.ts"), ["a.ts:1     lib.ts::total  (Exact)"]);
  assert_eq!(rows("c.ts"), ["c.ts:1     lib.ts::total  (Exact)"]);
  assert_eq!(
    rows("b.ts"),
    [
      "b.ts:2     lib.ts::total  (Exact)",
      "b.ts:2     [unresolved] wait  (Ambiguous)"
    ]
  );
}

/// What `#if false` switches off calls nothing, also beside a declaration.
#[test]
fn a_call_that_is_never_built_is_none() {
  let r = Repo::new();
  r.write(
    "Setup.cs",
    "class Setup { public static void Run() {} public static void Dead() {} }\n",
  );
  r.write(
    "A.cs",
    "#if false\nSetup.Dead();\n#else\nSetup.Run();\nclass A {}\n#endif\n",
  );
  r.write(
    "B.cs",
    "#if true\nclass B {}\n#else\nSetup.Dead();\n#endif\n",
  );
  assert!(ok(&r, &["callers", "Setup.Run", "."]).contains("A.cs:4 "));
  let dead = ok(&r, &["callers", "Setup.Dead", "."]);
  assert!(!dead.contains(".cs:"), "{dead}");
}
