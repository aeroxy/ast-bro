//! A construction of a class is one caller (#252, #100). A TS `new Foo()`
//! targets the class's qn, which `callers` also matches as the class's
//! function side, so the one call site was a caller and a construction:
//! `# 2 caller(s)` for one `new`. The function side stays for `--depth`,
//! which reaches the callers of the constructing function through it.

mod common;

use common::{stderr, stdout, Repo};

fn ok(r: &Repo, args: &[&str]) -> String {
  let out = r.run(args);
  assert!(out.status.success(), "{args:?}: stderr: {}", stderr(&out));
  stdout(&out)
}

#[test]
fn a_construction_is_one_caller() {
  let r = Repo::new();
  r.write(
    "model.ts",
    "export class Foo {\n  run(): number { return 1; }\n}\n",
  );
  r.write(
    "app.ts",
    "import { Foo } from './model';\nexport function make(): Foo { return new Foo(); }\n\
     export function boot() { return make(); }\n",
  );
  let out = ok(&r, &["callers", "Foo", "."]);
  assert!(out.starts_with("# 1 caller(s) for 'Foo':\n"), "{out}");
  assert_eq!(out.matches("app.ts::make").count(), 1, "{out}");
  let doc: serde_json::Value =
    serde_json::from_str(&ok(&r, &["callers", "Foo", "--json", "."])).unwrap();
  assert_eq!(doc["total"], 1, "{doc}");

  // A level down, the callers of `make` are still found.
  let out = ok(&r, &["callers", "Foo", "--depth", "2", "."]);
  assert!(out.starts_with("# 2 caller(s) for 'Foo':\n"), "{out}");
  assert!(out.contains("depth=2 app.ts::boot"), "{out}");
  assert_eq!(out.matches("app.ts::make").count(), 1, "{out}");
}

#[test]
fn a_function_sharing_the_class_s_name_keeps_its_callers() {
  // PHP lets `function Foo` stand beside `class Foo`; a call of the
  // function is no construction.
  let r = Repo::new();
  r.write(
    "foo.php",
    "<?php\nfunction Foo() { return 1; }\nclass Foo {}\n",
  );
  r.write(
    "app.php",
    "<?php\nfunction run() { return Foo(); }\nfunction build() { return new Foo(); }\n",
  );
  let out = ok(&r, &["callers", "Foo", "."]);
  assert!(out.contains("app.php::run"), "{out}");
  assert!(out.contains("app.php::build"), "{out}");
}

#[test]
fn two_uses_on_one_line_are_one_row() {
  // `Foo.ping()` and `Foo()` are both uses of the class among its
  // constructions, which give a caller one row a line. So does TS's
  // `new Foo()`.
  let r = Repo::new();
  r.write(
    "models.py",
    "class Foo:\n    @staticmethod\n    def ping():\n        return 1\n",
  );
  r.write(
    "app.py",
    "from models import Foo\n\n\ndef make():\n    Foo.ping(); return Foo()\n",
  );
  let out = ok(&r, &["callers", "Foo", "."]);
  assert!(out.starts_with("# 1 caller(s) for 'Foo':\n"), "{out}");
  let doc: serde_json::Value =
    serde_json::from_str(&ok(&r, &["callers", "Foo", "--json", "."])).unwrap();
  assert_eq!(doc["total"], 1, "{doc}");
}
