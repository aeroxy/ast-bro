//! A call in a field or property initializer, a property's body or
//! accessors, a Kotlin constructor `val`'s default, a Go package-level `var`
//! or a Rust `const` was missing from the call graph, so code reached only
//! from there (factories, loggers, config loaders) reported 0 callers
//! (#181). The member is now the source of those calls: `callers` lists it,
//! `callees` answers for it, and no call binds to it.

mod common;

use common::{stderr, stdout, Repo};

fn ok(r: &Repo, args: &[&str]) -> String {
  let out = r.run(args);
  assert!(out.status.success(), "{args:?}: stderr: {}", stderr(&out));
  stdout(&out)
}

fn repo() -> Repo {
  let r = Repo::new();
  r.write(
    "App.java",
    "class Helper { static int build() { return 1; } }\n\
     class App {\n    private final Helper helper = new Helper();\n    static final int SEED = Helper.build();\n}\n",
  );
  r.write(
    "Shop.cs",
    "class Pricing { public static int Rate() { return 1; } public int Compute() { return 2; } }\n\
     class Shop {\n    private readonly Pricing pricing = new Pricing();\n\
     \x20   public int Seed { get; } = Pricing.Rate();\n    public int Value => pricing.Compute();\n\
     \x20   public int Other { get { return pricing.Compute(); } }\n}\n",
  );
  r.write(
    "Cart.kt",
    "fun taxRate(): Int = 1\nfun label(): String = \"x\"\n\
     class Cart(val rate: Int = taxRate()) {\n    val name: String get() = label()\n}\n",
  );
  r.write("go/go.mod", "module example.com/cfg\n\ngo 1.21\n");
  r.write(
    "go/cfg/cfg.go",
    "package cfg\n\nfunc load() int { return 1 }\n\nvar seed = load()\n",
  );
  r.write(
    "rs/Cargo.toml",
    "[package]\nname = \"m\"\nversion = \"0.1.0\"\n",
  );
  r.write(
    "rs/src/lib.rs",
    "pub const fn base() -> i32 { 3 }\npub const BASE: i32 = base();\n\
     #[cfg(test)]\nmod checks {\n    const PROBE: i32 = crate::base();\n}\n",
  );
  r.write(
    "Conf.scala",
    "object Defaults { def port(): Int = 80 }\nclass Conf { val port = Defaults.port() }\n",
  );
  r
}

#[test]
fn each_initializer_s_member_is_a_caller() {
  let r = repo();
  for (target, caller) in [
    ("build", "App.java::App::SEED"),
    ("Rate", "Shop.cs::Shop::Seed"),
    ("Compute", "Shop.cs::Shop::Value"),
    ("Compute", "Shop.cs::Shop::Other"),
    ("taxRate", "Cart.kt::Cart::rate"),
    ("label", "Cart.kt::Cart::name"),
    ("load", "go/cfg/cfg.go::cfg::seed"),
    ("base", "rs/src/lib.rs::BASE"),
    ("Defaults.port", "Conf.scala::Conf::port"),
  ] {
    let callers = ok(&r, &["callers", target, "."]);
    assert!(callers.contains(caller), "{target}: {callers}");
  }
  // A construction in a field initializer is one of the type's.
  let callers = ok(&r, &["callers", "Helper", "."]);
  assert!(callers.contains("in App.java::App::helper"), "{callers}");
}

#[test]
fn a_setter_and_a_static_are_callers() {
  let r = Repo::new();
  r.write(
    "Dial.kt",
    "fun store(v: Int) {}\nclass Dial {\n    var level: Int = 0 set(v) { store(v) }\n}\n",
  );
  r.write(
    "Cargo.toml",
    "[package]\nname = \"m\"\nversion = \"0.1.0\"\n",
  );
  r.write(
    "src/lib.rs",
    "pub const fn limit() -> i32 { 3 }\npub static LIMIT: i32 = limit();\n",
  );
  for (target, caller) in [
    ("store", "Dial.kt::Dial::level"),
    ("limit", "src/lib.rs::LIMIT"),
  ] {
    let callers = ok(&r, &["callers", target, "."]);
    assert!(callers.contains(caller), "{target}: {callers}");
  }
}

#[test]
fn a_go_table_builds_each_type_it_elides_once() {
  // A generated table of thousands of elements would bury the functions
  // that build the type. Elements that name their type keep their lines, and
  // so do the calls in the table and a literal in a function.
  let r = Repo::new();
  r.write("go.mod", "module example.com/m\n\ngo 1.21\n");
  r.write(
    "t/t.go",
    "package t\n\ntype Sym struct{ N int }\n\ntype Key struct{ N int }\n\nfunc num() int { return 1 }\n\n\
     var table = map[Key][]Sym{\n\t{1}: {{num()}, {2}},\n\t{2}: {{num()}},\n}\n\n\
     var named = []Sym{\n\tSym{1},\n\tSym{2},\n}\n\n\
     func build() []Sym {\n\treturn []Sym{\n\t\t{1},\n\t\t{2},\n\t}\n}\n",
  );
  let rows = |target: &str, caller: &str| {
    let out = ok(&r, &["callers", target, "."]);
    out.lines().filter(|l| l.contains(caller)).count()
  };
  assert_eq!(rows("Sym", "t::table"), 1);
  assert_eq!(rows("Key", "t::table"), 1);
  assert_eq!(rows("Sym", "t::named"), 2);
  assert_eq!(rows("Sym", "t::build"), 2);
  let callees = ok(&r, &["callees", "t.table", "."]);
  assert_eq!(callees.matches("t::num").count(), 2, "{callees}");
}

#[test]
fn a_member_answers_callees_but_is_no_target_of_callers() {
  let r = repo();
  let callees = ok(&r, &["callees", "Shop.Value", "."]);
  assert!(
    callees.contains("Shop.cs::Pricing::Compute  (Inferred)"),
    "{callees}"
  );
  // No call reaches a field, so it is no definition of `port` here.
  let callers = ok(&r, &["callers", "port", "."]);
  assert!(!callers.contains("definitions"), "{callers}");
  assert!(callers.contains("Conf.scala::Conf::port"), "{callers}");
  // It is refused by name, not as a name nothing has: `callers` lists it.
  for command in ["callers", "impact"] {
    let out = r.run(&[command, "Conf.port", "."]);
    assert_eq!(out.status.code(), Some(2), "{}", stdout(&out));
    let err = stderr(&out);
    assert!(
      err.contains("no call can reach 'Conf.port', a field (Conf.scala::Conf::port)"),
      "{err}"
    );
    assert!(err.contains("ast-bro callees Conf.port"), "{err}");
  }
  // The envelope says the same.
  let out = r.run(&["callers", "Conf.port", ".", "--json"]);
  assert!(
    stderr(&out)
      .contains("\"detail\":\"no call can reach 'Conf.port', a field (Conf.scala::Conf::port)\""),
    "{}",
    stderr(&out)
  );
  let out = r.run(&["callers", "Conf.nothing", "."]);
  assert!(
    stderr(&out).contains("no symbol matches"),
    "{}",
    stderr(&out)
  );
}

#[test]
fn a_python_property_is_a_definition_not_a_member() {
  // A `@property` is a `def` of kind `property`: the kind alone would make
  // it a member, which `callers` refuses as a target.
  let r = Repo::new();
  r.write(
    "shop.py",
    "def rate():\n    return 1\n\nclass Shop:\n    @property\n    def total(self):\n        return rate()\n",
  );
  let callers = ok(&r, &["callers", "Shop.total", "."]);
  assert!(
    callers.contains("0 caller(s) for 'Shop.total'"),
    "{callers}"
  );
}

#[test]
fn impact_names_the_member_by_its_kind() {
  let r = repo();
  let impact = ok(&r, &["impact", "Compute", "."]);
  assert!(impact.contains("property Value"), "{impact}");
  assert!(impact.contains("property Other"), "{impact}");
}

#[test]
fn a_field_and_a_method_sharing_a_name_stay_one_method() {
  // Java allows both; they share a qn, and the method keeps it.
  let r = Repo::new();
  r.write(
    "C.java",
    "class C {\n    int helper = build();\n    int helper() { return 2; }\n    static int build() { return 1; }\n\
     \x20   int use() { return helper(); }\n}\n",
  );
  let impact = ok(&r, &["impact", "build", "."]);
  assert!(impact.contains("method helper"), "{impact}");
  let callees = ok(&r, &["callees", "C.use", "."]);
  assert!(callees.contains("C.java::C::helper  (Exact)"), "{callees}");
}

#[test]
fn a_member_in_test_code_is_a_test_caller() {
  // `checks` is no `tests` module by name: its `#[cfg(test)]` decides.
  let r = repo();
  let tests = ok(&r, &["callers", "base", ".", "--tests"]);
  assert!(tests.contains("rs/src/lib.rs::checks::PROBE"), "{tests}");
  let production = ok(&r, &["callers", "base", ".", "--exclude-tests"]);
  assert!(!production.contains("PROBE"), "{production}");
  assert!(production.contains("rs/src/lib.rs::BASE"), "{production}");
}

#[test]
fn a_member_is_no_method_of_its_type() {
  // `callees <Type>` lists the methods its ancestors declare, and `context
  // <Type>` the type's methods: a property or field that only calls
  // something in its initializer is neither.
  let r = repo();
  r.write(
    "Kid.cs",
    "class Base { public int Lim => Pricing.Rate(); public void Go() {} }\nclass Kid : Base {}\n",
  );
  let ancestors = ok(&r, &["callees", "Kid", "."]);
  assert!(ancestors.contains("fn Go"), "{ancestors}");
  assert!(!ancestors.contains("Lim"), "{ancestors}");
  // The type's own body names them; no entry of its own does.
  let context = ok(&r, &["context", "Shop", ".", "--json"]);
  let report: serde_json::Value = serde_json::from_str(&context).unwrap();
  let methods: Vec<&str> = report["report"]["entries"]
    .as_array()
    .unwrap()
    .iter()
    .filter(|e| e["label"].as_str().is_some_and(|l| l.starts_with("method")))
    .filter_map(|e| e["qn"].as_str())
    .collect();
  assert!(methods.is_empty(), "{methods:?}");
}

#[test]
fn an_enum_constant_s_arguments_and_an_event_s_initializer_are_theirs() {
  let r = Repo::new();
  r.write(
    "Color.java",
    "class Palette { static int make() { return 1; } static int mix() { return 2; } }\n\
     enum Color {\n    RED(Palette.make()),\n    BLUE(Palette.mix()) {\n        int shade = 1;\n    };\n    Color(int v) {}\n}\n",
  );
  r.write(
    "Bus.cs",
    "using System;\nclass Hooks { public static void Log() {} }\nclass Bus {\n    public event Action Changed = () => Hooks.Log();\n}\n",
  );
  let callers = ok(&r, &["callers", "make", "."]);
  assert!(callers.contains("Color.java::Color::RED"), "{callers}");
  // A constant with a class body keeps its arguments' calls.
  let callers = ok(&r, &["callers", "mix", "."]);
  assert!(callers.contains("Color.java::Color::BLUE"), "{callers}");
  // The refusal names the kind in words.
  let out = r.run(&["callers", "Color.RED", "."]);
  assert!(
    stderr(&out).contains("no call can reach 'Color.RED', an enum member (Color.java::Color::RED)"),
    "{}",
    stderr(&out)
  );
  let callers = ok(&r, &["callers", "Log", "."]);
  assert!(callers.contains("Bus.cs::Bus::Changed"), "{callers}");
}
