//! A call without a receiver reaches no method in Python, TypeScript,
//! JavaScript and Rust (#167, #109): a method is called through `self`,
//! `this` or `Self::`. Pass A matched a bare call against every name its
//! file defines, methods included, so a method took the calls of the
//! function it shares a name with, and pass B bound a bare call to the one
//! project method of its name in another file.

mod common;

use common::{stderr, stdout, Repo};

fn ok(r: &Repo, args: &[&str]) -> String {
  let out = r.run(args);
  assert!(out.status.success(), "{args:?}: stderr: {}", stderr(&out));
  stdout(&out)
}

#[test]
fn a_python_bare_call_reaches_the_imported_function_not_the_method() {
  let r = Repo::new();
  r.write(
    "helpers.py",
    "def set_exception(fut, exc):\n    fut.set_exception(exc)\n",
  );
  r.write(
    "streams.py",
    "from helpers import set_exception\n\n\nclass StreamReader:\n\
     \x20   def set_exception(self, exc):\n        set_exception(self.waiter, exc)\n\n\
     \x20   def feed_eof(self, exc):\n        set_exception(self.waiter, exc)\n\n\
     \x20   def again(self, exc):\n        self.set_exception(exc)\n",
  );
  for method in ["StreamReader.feed_eof", "StreamReader.set_exception"] {
    let callees = ok(&r, &["callees", method, "."]);
    assert!(
      callees.contains("helpers.py::set_exception  (Exact)"),
      "{method}: {callees}"
    );
  }
  // Through `self` the call is the method's.
  let callees = ok(&r, &["callees", "StreamReader.again", "."]);
  assert!(
    callees.contains("streams.py::StreamReader::set_exception  (Exact)"),
    "{callees}"
  );
}

#[test]
fn a_typescript_and_a_rust_bare_call_reach_the_free_function() {
  let r = Repo::new();
  r.write(
    "record.ts",
    "function serialize(x: unknown) { return String(x); }\n\
     export class Record {\n  raw = 1;\n  serialize() { return serialize(this.raw); }\n}\n",
  );
  r.write(
    "Cargo.toml",
    "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
  );
  r.write(
    "src/lib.rs",
    "pub struct W;\nimpl W {\n    pub fn flush(&self) { flush(); }\n}\npub fn flush() {}\n",
  );
  let callees = ok(&r, &["callees", "Record.serialize", "."]);
  assert!(
    callees.contains("record.ts::serialize  (Exact)"),
    "{callees}"
  );
  let callees = ok(&r, &["callees", "W.flush", "."]);
  assert!(callees.contains("src/lib.rs::flush  (Exact)"), "{callees}");
}

#[test]
fn a_bare_call_reaches_no_method_of_another_file() {
  let r = Repo::new();
  r.write(
    "store.py",
    "class Store:\n    def add(self, x):\n        return x\n",
  );
  r.write("calc.py", "def total(a, b):\n    return add(a, b)\n");
  let callees = ok(&r, &["callees", "total", "."]);
  assert!(!callees.contains("Store::add"), "{callees}");
  // Not as a possible caller either.
  let callers = ok(&r, &["callers", "Store.add", "."]);
  assert!(!callers.contains("calc.py"), "{callers}");
}

#[test]
fn a_java_bare_call_still_reaches_its_own_class() {
  // A bare call in Java does reach the enclosing type's methods.
  let r = Repo::new();
  r.write(
    "A.java",
    "class A {\n  void run() { helper(); }\n  void helper() {}\n}\n",
  );
  let callees = ok(&r, &["callees", "A.run", "."]);
  assert!(callees.contains("A.java::A::helper  (Exact)"), "{callees}");
}
