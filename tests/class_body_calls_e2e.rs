//! A class makes calls itself, in no method of it: in its `init` blocks (#294),
//! its header (#289), an initializer block, a statement of its body. The class is
//! their caller, and sees its own members first.

mod common;

use common::{stderr, stdout, Repo};

fn ok(r: &Repo, args: &[&str]) -> String {
  let out = r.run(args);
  assert!(out.status.success(), "{args:?}: {}", stderr(&out));
  stdout(&out)
}

/// The callers of `target` in `file`, sorted.
fn callers(r: &Repo, file: &str, target: &str) -> Vec<String> {
  let out = ok(r, &["callers", target, "."]);
  let source = |l: &str| {
    let (_, name) = l.split_once(&format!("{file}::"))?;
    Some(name.split_whitespace().next()?.to_string())
  };
  let mut names: Vec<_> = out.lines().skip(1).filter_map(source).collect();
  names.sort();
  names
}

const KOTLIN: &str = "\
fun tax() = 1
fun base() = 2
fun make() = 3
fun boot() = 4
fun wake() = 5
interface Face
open class Base(x: Int)
class Box(rate: Int = tax(), val kept: Int = tax()) : Base(base()), Face {
    init { boot() }
    init { own() }
    constructor(x: Int, y: Int) : this(wake()) { wake() }
    fun own() = 6
}
fun own() = 7
object Solo : Base(base()) {
    init { boot() }
}
class Bare(x: Int = own(), val kept: Int = own()) : Base(own()) {
    fun own() = 8
}
class Held(x: Int = own()) : Base(own()) {
    companion object {
        fun own() = 9
    }
}
enum class Kind(val x: Int) {
    A(make()),
    B(2) { override fun f() = make() };
    open fun f() = 1
}
fun main() = Box()
";

#[test]
fn a_kotlin_class_calls_in_its_header_and_its_init_blocks() {
  let r = Repo::new();
  r.write("a.kt", KOTLIN);
  let of = |target| callers(&r, "a.kt", target);
  assert_eq!(of("tax"), ["Box", "Box::kept"]);
  assert_eq!(of("base"), ["Box", "Solo"]);
  assert_eq!(of("boot"), ["Box", "Solo"]);
  assert_eq!(of("wake"), ["Box::constructor"]);
  assert_eq!(of("make"), ["Kind::A", "Kind::B"]);
  // `own` in the class comes before the one in the file, but for the header.
  assert_eq!(of("Box.own"), ["Box"]);
  assert_eq!(of("a.kt::own"), ["Bare", "Bare::kept"]);
  assert_eq!(of("Held.Companion.own"), ["Held"]);
  // Who builds a `Box` runs its `init`.
  let trace = ok(&r, &["trace", "main", "boot", "."]);
  assert!(trace.contains("a.kt::Box"), "{trace}");
  let map = ok(&r, &["map", "a.kt"]);
  let constructor = "    constructor(x: Int, y: Int) : this(wake())  L11";
  assert!(map.contains(constructor), "{map}");
}

#[test]
fn the_body_of_a_scala_class_calls() {
  let r = Repo::new();
  r.write(
    "a.scala",
    "\
package p
object Work { def run() = 1; def other() = 2 }
class CartSuite(x: Int = Work.other(), y: Int = own()) extends Suite(own()) {
  test(\"adds up\") { Work.run() }
  val y = 1
  if (x > y) { setUp() }
  def setUp() = 3
  def own() = own()
}
object Main extends App { Work.run() }
def own() = 4
",
  );
  let of = |target| callers(&r, "a.scala", target);
  assert_eq!(of("Work.run"), ["p::CartSuite", "p::Main"]);
  assert_eq!(of("Work.other"), ["p::CartSuite"]);
  assert_eq!(of("a.scala::p::own"), ["p::CartSuite"]);
  assert_eq!(of("CartSuite.own"), ["p::CartSuite::own"]);
  assert_eq!(of("setUp"), ["p::CartSuite"]);
  // Nor does its header see a class in it, or what it imports.
  let text =
    "package p\ncase class Tax(n: Int)\nclass Box(x: Any = Tax(1)) extends Base(Tax(2)) {\n\
              \x20 import far._\n  case class Tax(n: Int)\n  val own = Tax(3)\n}\n";
  let r = Repo::new();
  r.write("b.scala", text);
  let found = ok(&r, &["callees", "b.scala::p::Box", "."]);
  assert_eq!(found.matches("b.scala::p::Tax ").count(), 2, "{found}");
  let of_own = callers(&r, "b.scala", "b.scala::p::Box::Tax");
  assert_eq!(of_own, ["p::Box::own"]);
}

#[test]
fn a_statement_of_a_python_class_is_a_call_of_the_class() {
  let r = Repo::new();
  r.write(
    "a.py",
    "\
def now():
    return 1


def _make():
    return 2


class Cart:
    'A docstring.'
    at = now()

    def _make():
        return 3

    registry.add(now())
    for name in names:
        vars()[name] = _make()
    if at:
        def go(self):
            return now()

        _make()
",
  );
  let of = |target| callers(&r, "a.py", target);
  assert_eq!(of("now"), ["Cart", "Cart::at", "Cart::go"]);
  assert_eq!(of("Cart._make"), ["Cart"]);
  assert!(of("a.py::_make").is_empty());
}

/// A parameter of the constructor that can be called is what its name means in the class.
#[test]
fn a_kotlin_class_calls_what_it_is_given() {
  let r = Repo::new();
  r.write("b.kt", "fun cb() = 1\nfun rate() = 2\n");
  r.write(
    "a.kt",
    "open class Base(x: Int)\nclass Box(cb: () -> Int, rate: Int) : Base(cb()) {\n  \
     val x = cb()\n  init { cb(); rate() }\n}\n",
  );
  for source in ["Box", "Box.x"] {
    let found = ok(&r, &["callees", source, "."]);
    assert!(!found.contains("b.kt::cb"), "{found}");
    assert_eq!(found.contains("b.kt::rate"), source == "Box", "{found}");
  }
}

/// The stored graph looks again at what a class calls on itself.
#[test]
fn an_update_finds_what_a_full_build_finds() {
  let r = Repo::new();
  r.write(
    "A.java",
    "class Outer { void boot() {} class A { { this.boot(); } } }\n",
  );
  for text in ["class B { }\n", "class B { void boot() {} }\n"] {
    r.write("B.java", text);
    let updated = ok(&r, &["callees", "Outer.A", "."]);
    let built = ok(&r, &["callees", "Outer.A", ".", "--rebuild"]);
    assert_eq!(updated, built, "{text}");
  }
}

#[test]
fn other_languages_run_code_in_a_class_too() {
  let r = Repo::new();
  r.write(
    "A.java",
    "\
class A {
    static int make() { return 1; }
    static int seed;
    static { seed = make(); }
    { make(); }
}
enum E { ONE; static { A.make(); } }
",
  );
  assert_eq!(callers(&r, "A.java", "A.make"), ["A", "E"]);
  r.write(
    "a.ts",
    "\
function setup() { return 1; }
class A {
  static x = 1;
  static { setup(); this.boot(); }
  static boot() { return 2; }
}
",
  );
  assert_eq!(callers(&r, "a.ts", "setup"), ["A"]);
  assert_eq!(callers(&r, "a.ts", "A.boot"), ["A"]);
  r.write(
    "cart_test.rb",
    "\
class Cart
  def self.total
    1
  end
end

module Setup
  def self.prepare
    2
  end
  prepare
  prepare()
end

class CartTest < ActiveSupport::TestCase
  test \"adds up\" do
    assert_equal 1, Cart.total
  end

  private def helper
    Cart.total
  end
end
",
  );
  assert_eq!(
    callers(&r, "cart_test.rb", "Cart.total"),
    ["CartTest", "CartTest::helper"]
  );
  assert_eq!(callers(&r, "cart_test.rb", "Setup.prepare"), ["Setup"]);
}
