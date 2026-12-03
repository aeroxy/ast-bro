//! A TypeScript import that names the emitted file, `./x.js` for `x.ts`,
//! resolves to the TS source as tsc resolves it (#134). That spelling is what
//! `"module": "nodenext"` / `"node16"` asks for, so an ESM package written
//! that way (ky writes every relative import so) lost most of its edges.

mod common;

use common::{stderr, stdout, Repo};

fn deps(r: &Repo, file: &str) -> String {
  let out = r.run(&["deps", file]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  stdout(&out)
}

#[test]
fn a_js_specifier_resolves_to_its_typescript_source() {
  let r = Repo::new();
  r.write("src/lib/rel.ts", "export function r() {}\n");
  r.write("src/lib/mod.mts", "export function m() {}\n");
  r.write("src/lib/Button.tsx", "export const B = 1;\n");
  r.write("src/lib/types.d.ts", "export type T = number;\n");
  r.write("src/lib/plain.js", "export function j() {}\n");
  r.write(
    "src/main.ts",
    "import { r } from \"./lib/rel.js\"\n\
     import { m } from \"./lib/mod.mjs\"\n\
     import { B } from \"./lib/Button.jsx\"\n\
     import type { T } from \"./lib/types.js\"\n\
     import { j } from \"./lib/plain.js\"\n\
     export function go(): T { r(); m(); j(); return B }\n",
  );
  let out = deps(&r, "src/main.ts");
  for file in [
    "src/lib/rel.ts",
    "src/lib/mod.mts",
    "src/lib/Button.tsx",
    "src/lib/types.d.ts",
    "src/lib/plain.js",
  ] {
    assert!(out.contains(file), "{file}: {out}");
  }
  assert!(!out.contains("[external]"), "{out}");
}

#[test]
fn the_typescript_source_wins_over_a_js_file_beside_it() {
  // tsc substitutes its own extensions before it looks for the JS file.
  let r = Repo::new();
  r.write("src/both.ts", "export function both() {}\n");
  r.write("src/both.js", "export function both() {}\n");
  r.write(
    "src/main.ts",
    "import { both } from \"./both.js\"\nexport function go() { both() }\n",
  );
  let out = deps(&r, "src/main.ts");
  assert!(out.contains("src/both.ts"), "{out}");
  assert!(!out.contains("src/both.js"), "{out}");
}

#[test]
fn a_js_specifier_reaches_a_declaration_file_through_base_url_and_jsx() {
  // `baseUrl` candidates pass a cheap index check before the probe, which
  // missed the key a declaration file has (`types.d`); and tsc tries
  // `.d.ts` for a `.jsx` specifier as well as `.tsx`.
  let r = Repo::new();
  r.write(
    "tsconfig.json",
    "{ \"compilerOptions\": { \"baseUrl\": \"src\" } }\n",
  );
  r.write("src/types.d.ts", "export type T = number;\n");
  r.write("src/widget.d.ts", "export declare const W: number;\n");
  r.write(
    "src/main.ts",
    "import type { T } from \"types.js\"\n\
     import { W } from \"./widget.jsx\"\n\
     export function go(): T { return W }\n",
  );
  let out = deps(&r, "src/main.ts");
  for file in ["src/types.d.ts", "src/widget.d.ts"] {
    assert!(out.contains(file), "{file}: {out}");
  }
  assert!(!out.contains("[external]"), "{out}");
}
