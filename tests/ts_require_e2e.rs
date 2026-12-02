//! `const x = require('./m')`, the common CommonJS form, is an import (#153):
//! a dep edge, and bindings like the ES import it stands for. Only a bare
//! `require('./m')` statement was read, so `deps` listed nothing and a call
//! through `x` stayed unresolved.

mod common;

use common::{stderr, stdout, Repo};

fn ok(r: &Repo, args: &[&str]) -> String {
  let out = r.run(args);
  assert!(out.status.success(), "{args:?}: stderr: {}", stderr(&out));
  stdout(&out)
}

fn repo() -> Repo {
  let r = Repo::new();
  r.write("package.json", "{\"name\":\"app\"}\n");
  r.write(
    "lib/utils.js",
    "function format(){}\nfunction parse(){}\nmodule.exports = { format, parse };\n",
  );
  // Homonyms, so only the import can pick `utils`.
  r.write("lib/other.js", "function format(){}\nfunction parse(){}\n");
  r.write(
    "lib/more.js",
    "function more(){}\nmodule.exports = { more };\n",
  );
  r.write(
    "app.js",
    "const helpers = require('./lib/utils');\n\
     const { parse: p } = require('./lib/utils');\n\
     const x = myrequire('./lib/other');\n\
     const { \"more\": m } = require(/* local */ './lib/more');\n\
     function run(){ helpers.format(); p(); }\n\
     function quoted(){ m(); }\n",
  );
  r
}

#[test]
fn an_assigned_require_is_a_dep_edge() {
  let r = repo();
  let deps = ok(&r, &["deps", "app.js"]);
  assert!(deps.contains("lib/utils.js"), "{deps}");
  // Read from the syntax tree: `myrequire(...)` is no import.
  assert!(!deps.contains("lib/other.js"), "{deps}");
  // A comment before the specifier hides nothing.
  assert!(deps.contains("lib/more.js"), "{deps}");
}

#[test]
fn an_assigned_require_binds_like_an_es_import() {
  let r = repo();
  let callees = ok(&r, &["callees", "run", "."]);
  // `const { parse: p }` binds `p` to `parse`, as `import { parse as p }`.
  assert!(
    callees.contains("lib/utils.js::parse  (Exact)"),
    "{callees}"
  );
  // `const helpers` binds the module, as `import * as helpers` does.
  assert!(callees.contains("lib/utils.js::format"), "{callees}");
  assert!(!callees.contains("other.js"), "{callees}");
  assert!(!callees.contains("[unresolved]"), "{callees}");
}

#[test]
fn a_quoted_key_binds_the_name_it_quotes() {
  let r = repo();
  let callees = ok(&r, &["callees", "quoted", "."]);
  assert!(callees.contains("lib/more.js::more  (Exact)"), "{callees}");
}
