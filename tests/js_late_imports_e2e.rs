//! Every `require('…')` and `import('…')` of a JavaScript or TypeScript file is an edge, and a
//! text that looks like one is none (#342). One that runs later is no part of an import cycle.

mod common;

use common::{stderr, stdout, Repo};

/// The files that `file` imports, each with `late` where it is marked so.
fn deps(r: &Repo, file: &str) -> Vec<String> {
  let out = r.run(&["deps", file]);
  assert!(out.status.success(), "{file}: {}", stderr(&out));
  let text = stdout(&out);
  let rows = text.lines().skip(1).filter_map(|l| {
    let (path, kind) = l.trim().split_once(" (")?;
    let late = if kind.contains("late") { " late" } else { "" };
    Some(format!("{path}{late}"))
  });
  let mut rows: Vec<String> = rows.filter(|row| !row.starts_with("no imports")).collect();
  rows.sort();
  rows
}

#[test]
fn each_call_that_imports_is_an_edge() {
  let r = Repo::new();
  for name in 'a'..='j' {
    r.write(&format!("{name}.js"), "module.exports = 1;\n");
  }
  for (file, text, want) in [
    (
      "index.js",
      "module.exports = {\n  a: require('./a'),\n  b: require('./b'),\n};\n",
      &["a.js", "b.js"][..],
    ),
    ("member.js", "const c = require('./c').c;\n", &["c.js"]),
    (
      "later.js",
      "export async function open() {\n  const { d } = await import('./d');\n  return d();\n}\n\
       export const Page = lazy(() => import(`./e`));\n",
      &["d.js late", "e.js late"],
    ),
    (
      "text.js",
      "log(\"run require('./g') first\");\ntest('x', () => { /* require('./h') */ });\n\
       myrequire('./g');\nrequire(`./${name}`);\nrequire.resolve('./h');\n",
      &[],
    ),
    (
      "wrapped.js",
      "(function () { require('./f'); function go() { require('./g'); } })();\n\
       (() => { require('./h'); }).call(this);\nrun(function () { require('./i'); });\n",
      &["f.js", "g.js late", "h.js", "i.js late"],
    ),
    (
      "types.ts",
      "import cart = require('./a');\nlet x: import('./b').B;\ntype T = typeof import('./c');\n",
      &["a.js", "b.js late", "c.js late"],
    ),
    // Once late and once not.
    (
      "both.js",
      "const go = () => require('./j');\nconst j = require('./j');\n",
      &["j.js"],
    ),
  ] {
    r.write(file, text);
    assert_eq!(deps(&r, file), want, "{file}");
  }
}

#[test]
fn one_that_runs_later_closes_no_cycle() {
  for (b, by_default) in [
    ("exports.go = () => require('./a');\n", false),
    ("import('./a').then((a) => a.go());\n", false),
    (
      "exports.go = (function () { return require('./a'); }).bind(this);\n",
      false,
    ),
    ("exports.go = require('./a').go;\n", true),
    ("exports.B = class B { a = require('./a'); };\n", false),
    (
      "exports.B = class B { static a = require('./a'); };\n",
      true,
    ),
  ] {
    let r = Repo::new();
    r.write("a.js", "const b = require('./b');\n");
    r.write("b.js", b);
    let code = |args: &[&str]| r.run(args).status.code();
    assert_eq!(code(&["cycles", "."]) == Some(3), by_default, "{b}");
    assert_eq!(code(&["cycles", ".", "--include-refs"]), Some(3), "{b}");
  }
}
