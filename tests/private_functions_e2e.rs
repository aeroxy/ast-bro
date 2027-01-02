//! A private function of Kotlin or Java takes calls from its own file alone, so a call of
//! its name in another file is to another function (#166).

mod common;

use common::{stderr, stdout, Repo};

fn callees(r: &Repo, name: &str, rebuild: bool) -> Vec<String> {
  let mut args = vec!["callees", name, "."];
  args.extend(rebuild.then_some("--rebuild"));
  let out = r.run(&args);
  assert!(out.status.success(), "{name}: {}", stderr(&out));
  let text = stdout(&out);
  let rows = text.lines().skip(1).filter(|l| !l.is_empty());
  let words = rows.map(|l| l.split_whitespace().skip(1).collect::<Vec<_>>().join(" "));
  words.collect()
}

#[test]
fn a_private_function_takes_calls_from_its_own_file_alone() {
  for (ext, head, own, other) in [
    (
      "kt",
      "package p\n\n",
      "class A {\n  private fun rate() = 1\n  fun own() = rate()\n}\n",
      "class B {\n  fun use() = rate()\n}\n",
    ),
    (
      "java",
      "package p;\n\n",
      "class A {\n  private int rate() { return 1; }\n  int own() { return rate(); }\n}\n",
      "class B {\n  int use() { return rate(); }\n}\n",
    ),
  ] {
    let r = Repo::new();
    let (a, b) = (format!("p/A.{ext}"), format!("p/B.{ext}"));
    r.write(&a, &format!("{head}{own}"));
    r.write(&b, &format!("{head}{other}"));
    let rate = format!("{a}::p::A::rate (Exact)");
    let open = "[unresolved] rate (Ambiguous)";
    assert_eq!(callees(&r, "own", false), [rate.as_str()]);
    assert_eq!(callees(&r, "use", false), [open]);
    // What is no longer private is called from there, in an update as in a rebuild, and
    // the other way round.
    for (text, want) in [
      (own.replace("private ", ""), rate.as_str()),
      (own.to_string(), open),
    ] {
      r.write(&a, &format!("{head}{text}"));
      for rebuild in [false, true] {
        assert_eq!(
          callees(&r, "use", rebuild),
          [want],
          "{ext} {rebuild}: {text}"
        );
      }
    }
  }
}

/// A record has the constructor of its components too, which is not written.
#[test]
fn a_record_with_a_private_constructor_is_built_from_elsewhere() {
  let r = Repo::new();
  let tax = "record Tax(int rate) {\n  private Tax() { this(0); }\n}\n";
  r.write("p/Tax.java", &format!("package p;\n\n{tax}"));
  let shop = "class Shop {\n  Object open() { return new Tax(5); }\n}\n";
  r.write("p/Shop.java", &format!("package p;\n\n{shop}"));
  assert_eq!(
    callees(&r, "open", false),
    ["p/Tax.java::p::Tax::Tax (Exact)"]
  );
}
