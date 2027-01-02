//! Which class a plain call builds, `Tax(2)`, in a project that holds more than
//! one `Tax`, or something else of the name. The nearest scope that has the
//! name decides, and a class is never guessed from the name alone: a wrong
//! target is worse than none (`calls::construct`). Each case is a project of
//! its own.

mod common;

use common::{stderr, stdout, Repo};

/// Checks the callees of each source in a project, which is written as the
/// text of each file below its `-- path`. `-` is a call without a target, and
/// `?` stands before a target that is only `Inferred`.
fn check(project: &str, want: &[(&str, &[&str])]) {
  let r = Repo::new();
  for file in project.split("-- ").skip(1) {
    let (path, body) = file.split_once('\n').unwrap();
    r.write(path, body);
    if path == "src/lib.rs" {
      r.write(
        "Cargo.toml",
        "[package]\nname = \"x\"\nversion = \"0.0.0\"\nedition = \"2021\"\n",
      );
    }
  }
  for (source, targets) in want {
    let out = r.run(&["callees", source, "--json", "."]);
    assert!(out.status.success(), "{source}: {}", stderr(&out));
    let doc: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    let found: Vec<String> = doc["matches"]
      .as_array()
      .unwrap()
      .iter()
      .map(|m| match m["target"].as_str().unwrap() {
        t if t.starts_with("[unresolved]") => "-".to_string(),
        t if m["confidence"] == "Inferred" => format!("?{t}"),
        t => t.to_string(),
      })
      .collect();
    assert_eq!(found, *targets, "{source} in\n{project}");
  }
}

#[test]
fn a_nearer_declaration_takes_the_call_from_a_class_further_out() {
  // A Java class with a constructor of its own is built by that one.
  check(
    "
-- app/Tax.java
package app;
public class Tax {
    public Tax() {}
}
-- lib/Tax.kt
package lib
class Tax
-- app/Main.kt
package app
import lib.*
fun f() = Tax()
",
    &[("f", &["app/Tax.java::app::Tax::Tax"])],
  );
  // An object that can be called.
  check(
    "
-- a/V.kt
package a
object Validator { operator fun invoke() = 1 }
-- b/V.kt
package b
class Validator
-- a/Main.kt
package a
import b.*
fun f() = Validator()
",
    &[("f", &["-"])],
  );
  check(
    r#"
-- b.scala
package other
class Parser(s: String)
-- c.scala
package app
import other._
object Parser { def apply(s: String) = s }
class M { def g = Parser("x") }
"#,
    &[("g", &["-"])],
  );
  // No call builds either, so these are calls of something this graph lacks.
  check(
    "
-- q/T.kt
package q
class A1(val x: Int)
class A2(val x: Int)
-- p/T.kt
package p
interface A1
abstract class A2(val x: Int)
-- p/Use.kt
package p
import q.*
fun use() {
  A1(1)
  A2(1)
}
",
    &[("use", &["-", "-"])],
  );
  check(
    "
-- p/Tax.kt
package p
class Tax
-- p/Holder.kt
package p
class Holder {
  object Tax {
    operator fun invoke() = 1
  }
  fun go() = Tax()
}
",
    &[("Holder.go", &["-"])],
  );
  // `Response` is the package's, whatever it holds.
  check(
    "
-- app/R.kt
package app
class Response {
    companion object {
        fun Builder() = 1
    }
}
-- lib/R.kt
package lib
class Response {
    class Builder
}
-- app/Main.kt
package app
import lib.*
fun f() = Response.Builder()
",
    &[("f", &["-"])],
  );
  // Production code sees no test code.
  check(
    "
-- src/main/kotlin/app/Main.kt
package app
import lib.*
fun f() = Tax()
-- src/main/kotlin/lib/Tax.kt
package lib
class Tax
-- src/test/kotlin/app/Fakes.kt
package app
class Tax
fun t() = Tax()
",
    &[
      ("f", &["src/main/kotlin/lib/Tax.kt::lib::Tax"]),
      ("t", &["src/test/kotlin/app/Fakes.kt::app::Tax"]),
    ],
  );
  // Which of the two it is depends on the arguments, which are not compared.
  check(
    "
-- lib/R.kt
package lib
class Response {
  class Builder(val x: Int)
  companion object { fun Builder() = 1 }
}
-- app/M.kt
package app
import lib.Response
fun f1() = Response.Builder()
-- app/N.kt
package app
fun f2() = lib.Response.Builder()
",
    &[
      ("f1", &["?lib/R.kt::lib::Response::Companion::Builder"]),
      ("f2", &["-"]),
    ],
  );
  // The receiver of an extension or of `with` may have a member of the name.
  check(
    "
-- A.kt
package app
class Foo { fun Tax() = 1 }
-- B.kt
package app
class Tax
-- C.kt
package app
fun Foo.ext() = Tax()
fun scoped(x: Foo) = with(x) { Tax() }
",
    &[
      ("ext", &["A.kt::app::Foo::Tax"]),
      ("scoped", &["A.kt::app::Foo::Tax", "-"]),
    ],
  );
  // A lambda's own calls stand beside that of `with`.
  check(
    "
-- p/T.kt
package p
class Tax(val x: Int)
class Rate(val x: Int)
enum class Kind { Rate }
class Fee(val x: Int)
-- p/H.kt
package p
class Host { val Tax: (Int) -> Any = { it } }
class Helper {
  private fun Fee(x: Int) = x
  fun own() = run { Fee(1) }
}
-- p/M.kt
package p
fun Host.by_extension() = Tax(1)
fun by_lambda(h: Host) = with(h) { Tax(1) }
fun plain() = Tax(1)
fun by_entry(h: Host) = with(h) { Rate(1) }
fun over_private(h: Host) = with(h) { Fee(1) }
",
    &[
      ("over_private", &["p/T.kt::p::Fee", "-"]),
      ("own", &["p/H.kt::p::Helper::Fee", "-"]),
      ("by_extension", &["-"]),
      ("by_lambda", &["-", "-"]),
      ("plain", &["p/T.kt::p::Tax"]),
      ("by_entry", &["p/T.kt::p::Rate", "-"]),
    ],
  );
  // An extension of the name, an `inner class`, a property of any class.
  check(
    "
-- lib/Fee.kt
package lib
class Fee(val s: String)
-- p/T.kt
package p
class Tax(val x: Int)
class Rate(val x: Int)
class Levy(val x: Int)
class Duty(val x: Int)
-- p/H.kt
package p
class Foo { inner class Rate(val x: Int) }
fun Foo.Fee(x: Int) = x
data class Data(val Tax: (Int) -> Int)
object Single { val Levy: (Int) -> Int = { it } }
enum class Mode { A; val Duty: (Int) -> Int = { it } }
-- p/Use.kt
package p
import lib.Fee
fun Foo.extension() = Fee(1)
fun Foo.inner_class() = Rate(1)
fun with_lambda(f: Foo) = with(f) { Rate(1) }
fun Data.property() = Tax(1)
fun Single.of_object() = Levy(1)
fun Mode.of_enum() = Duty(1)
fun plain() = Rate(1)
",
    &[
      ("extension", &["p/H.kt::p::Fee"]),
      ("inner_class", &["-"]),
      ("with_lambda", &["-", "-"]),
      ("property", &["-"]),
      ("of_object", &["-"]),
      ("of_enum", &["-"]),
      ("plain", &["p/T.kt::p::Rate"]),
    ],
  );
  // Only an instance of `Outer` has one.
  check(
    "
-- p/Tax.kt
package p
class Tax(val x: Int)
-- p/Outer.kt
package p
class Outer {
  inner class Tax(val x: Int)
  fun own() = Tax(1)
  companion object { fun of_companion() = Tax(1) }
  class Nested { fun nested() = Tax(1) }
  inner class Deep { fun deep() = Tax(1) }
}
class Use(Tax: (Int) -> Int, val out: Int = Tax(1))
",
    &[
      ("own", &["p/Outer.kt::p::Outer::Tax"]),
      ("of_companion", &["p/Tax.kt::p::Tax"]),
      ("nested", &["p/Tax.kt::p::Tax"]),
      ("deep", &["p/Outer.kt::p::Outer::Tax"]),
      ("Use.out", &["-"]),
    ],
  );
  check(
    "
-- q/Lib.kt
package q
class Box(val x: Int) { inner class Tax(val x: Int) }
-- p/Use.kt
package p
import q.Box.Tax
class Tax(val x: Int)
object Solo { fun f() = Tax(1) }
",
    &[("f", &["p/Use.kt::p::Tax"])],
  );
  check(
    "
-- common/Tax.kt
package p
expect class Tax(x: Int)
fun use() = Tax(1)
-- jvm/Tax.kt
package p
actual class Tax(x: Int)
",
    &[("use", &["-"])],
  );
  // `Tax(1)` calls the object of the case class that `Host` inherits.
  check(
    "
-- a.scala
package p
class Root { case class Tax(x: Int) }
class Host extends Root {
  class Tax(x: Int)
  def inherited = Tax(1)
}
class Alone {
  class Tax(x: Int)
  def own = Tax(1)
}
",
    &[
      ("inherited", &["a.scala::p::Root::Tax"]),
      ("own", &["a.scala::p::Alone::Tax"]),
    ],
  );
  check(
    "
-- mod1/Foo.scala
package p
object Foo { def f = Bar(1) }
-- mod1/Bar.scala
package p
case class Bar(x: Int)
-- mod2/Foo.scala
package p
object Foo { case class Bar(x: Int) }
-- k/package.scala
package object k { def h = Kind(1) }
-- k/Kind.scala
package k
case class Kind(x: Int)
",
    &[
      ("f", &["mod1/Bar.scala::p::Bar"]),
      ("h", &["k/Kind.scala::k::Kind"]),
    ],
  );
  check(
    "
-- all.scala
package a {
  case class Tax(x: Int)
  def f1 = Tax(1)
}
package b {
  case class Tax(x: Int)
  def f2 = Tax(1)
}
",
    &[
      ("f1", &["all.scala::a::Tax"]),
      ("f2", &["all.scala::b::Tax"]),
    ],
  );
  // `Tax(1)` builds a class only where there is no object to call.
  check(
    "
-- a.scala
package p
class Root { class Tax(x: Int); class Fee(x: Int) }
class Use extends Root {
  def f = Tax(1)
  def own = Fee(1)
}
-- b.scala
package p
case class Tax(x: Int)
",
    &[
      ("f", &["b.scala::p::Tax"]),
      ("own", &["a.scala::p::Root::Fee"]),
    ],
  );
  check(
    "
-- c/Outer.scala
package c
case class Tax(x: Int)
-- c/p.scala
package c.p
class Base extends Root
trait Face {
  this: Base & Face =>
  def f = Tax(1)
}
class Root { case class Tax(x: Int) }
-- d.scala
package d
object Base
",
    &[("f", &["c/p.scala::c.p::Root::Tax"])],
  );
  check(
    "
-- p/H.kt
package p
class Host {
  class Tax(val x: Int)
  fun own() = Tax(1)
}
class Other {
  class Tax(val x: Int)
  companion object { fun of() = Tax(1) }
}
-- p/E.kt
package p
fun Host.Tax(x: Int): Any = x
fun top() = Host.Tax(1)
",
    &[
      ("own", &["p/E.kt::p::Tax"]),
      ("top", &["p/H.kt::p::Host::Tax"]),
    ],
  );
  check(
    "
-- q.scala
package q
case class Tax(x: Int)
-- a.scala
package p
object O {
  export q.Tax
  def f = Tax(1)
}
-- b.scala
package p
case class Tax(x: Int)
",
    &[("f", &["-"])],
  );
  // Only a method, an extension in reach or an `inner class` can be one of it,
  // and the class's own comes before that.
  check(
    "
-- a/T.kt
package a
class Tax(val x: Int)
-- b/F.kt
package b
fun Tax(x: String): Any = x
-- q/E.kt
package q
fun String.Tax(x: Int) = x
-- a/U.kt
package a
fun by_lambda() = run { Tax(1) }
fun String.by_extension(): Any = Tax(1)
class Host { fun of_class(): Any = Tax(1) }
-- a/V.kt
package a
class MyTest {
  fun own() = run { Data(1) }
  private inner class Data(val x: Int)
}
class Other { inner class Data(val x: Int) }
",
    &[
      ("by_lambda", &["a/T.kt::a::Tax", "-"]),
      ("by_extension", &["a/T.kt::a::Tax"]),
      ("of_class", &["a/T.kt::a::Tax"]),
      ("own", &["?a/V.kt::a::MyTest::Data", "-"]),
    ],
  );
  check(
    "
-- p/M.kt
package p
interface Cb { fun Tax(x: Int): Any = x }
open class Maker { class Fee(val x: Int) }
class Tax(val x: Int)
class Fee(val x: Int)
-- p/U.kt
package p
fun of_interface() = run(object : Cb { val y = Tax(1) })
fun of_class() = run(object : Maker() { val y = Fee(1) })
",
    &[
      ("of_interface", &["p/M.kt::p::Cb::Tax", "-"]),
      ("of_class", &["-", "-"]),
    ],
  );
  check(
    "
-- p/Base.kt
package p
open class Base { class Deep { class Tax(val x: Int) } }
-- p/Deep.kt
package p
class Deep { class Tax(val x: Int) }
-- p/U.kt
package p
fun run(a: Any) = a
fun f() = run(object : Base() { val y = Deep.Tax(1) })
",
    &[("f", &["-", "p/U.kt::p::run"])],
  );
  check(
    "
-- A.scala
package p
trait Maker { case class Box[A](x: A) }
case class Box[A](x: A)
-- U.scala
package p
object Use { def f = new Maker { val y = Box[Int](1) } }
",
    &[("f", &["-", "-", "-"])],
  );
  check(
    r#"
-- p/T.kt
package p
class Tax(val x: Int)
class Fee(val x: Int)
class Due(val x: Int)
class Num(val x: Int)
class Levy(val x: Int)
class Rate(val x: Int)
class Toll(val x: Int)
-- q/E.kt
package q
import p.Host
fun <T : Any> T.Tax(x: Int): Any = x
fun ((Int) -> Int).Fee(x: Int): Any = x
public @Suppress("UNUSED") fun Host.Due(x: Int): Any = x
fun Host . Num(x: Int): Any = x
fun <T> T.Levy(x: Int) where T : Host = x
fun Host.Rate(x: Boolean = 1 > 0): Any = x
public @Deprecated("a > b") fun Host.Toll(x: Int): Any = x
-- p/U.kt
package p
import q.*
open class Host {
  fun bound() = Tax(1)
  fun annotated() = Due(1)
  fun spaced() = Num(1)
  fun in_where() = Levy(1)
  fun by_default() = Rate()
  fun deprecated() = Toll(1)
}
fun g(h: (Int) -> Int) = with(h) { Fee(1) }
"#,
    &[
      ("bound", &["q/E.kt::q::Tax"]),
      ("annotated", &["q/E.kt::q::Due"]),
      ("spaced", &["q/E.kt::q::Num"]),
      ("in_where", &["q/E.kt::q::Levy"]),
      ("by_default", &["q/E.kt::q::Rate"]),
      ("deprecated", &["q/E.kt::q::Toll"]),
      ("g", &["q/E.kt::q::Fee", "-"]),
    ],
  );
  // One of the class around the call is its own.
  check(
    "
-- p/U.kt
package p
class Other { inner class Data(val x: Int) }
class Host {
  class Data(val x: Int)
  fun f(o: Other) = with(o) { Data(1) }
  fun Other.ext() = Data(1)
  fun plain() = Data(1)
}
class Own {
  inner class Item(val x: Int)
  fun own(o: Other) = with(o) { Item(1) }
}
",
    &[
      ("Host.f", &["?p/U.kt::p::Host::Data", "-"]),
      ("Host.ext", &["?p/U.kt::p::Host::Data"]),
      ("plain", &["p/U.kt::p::Host::Data"]),
      ("own", &["p/U.kt::p::Own::Item", "-"]),
    ],
  );
  check(
    "
-- p/Host.kt
package p
open class Host { class Tax(val x: Int) }
-- p/Ctx.kt
package p
open class Ctx { fun Host.Tax(x: Int) = x }
-- p/U.kt
package p
class Ctx2 : Ctx() {
  inner class Sub : Host() {
    fun go(): Any = Tax(1)
  }
}
",
    &[("go", &["p/Ctx.kt::p::Ctx::Tax"])],
  );
  check(
    "
-- q/E.kt
package q
fun String.Duty(x: Int): Int = x
-- r/E.kt
package r
fun String.Duty(x: Int): Int = x
-- p/U.kt
package p
import q.Duty as Renamed
class Duty(val x: Int)
class Host { fun f(): Any = Duty(1) }
",
    &[("f", &["p/U.kt::p::Duty"])],
  );
  // Only a type or a value that shows no function lets the call pass.
  check(
    "
-- q/T.kt
package q
class Tax(val x: Int)
class Fee(val x: Int)
class Due(val x: Int)
class Num(val x: Int)
class Own(val x: Int)
class Led(val x: Int) { fun on(): (Int) -> Any = { it } }
-- p/U.kt
package p
import q.*
fun make(): (Int) -> Any = { it }
class Maker { operator fun invoke(x: Int): Any = x }
val Tax = make()
val Num: Int = 5
val Own = Own(1)
val Led = Led(1)
  .on()
class Host(val Fee: Maker) {
  val Due by lazy { make() }
  fun f(): Any = Fee(1)
  fun g(): Any = Due(1)
}
fun h(): Any = Tax(1)
fun plain(): Any = Num(1)
fun of_own(): Any = Own(2)
fun led(): Any = Led(2)
",
    &[
      ("Host.f", &["-"]),
      ("Host.g", &["-"]),
      ("h", &["-"]),
      ("plain", &["q/T.kt::q::Num"]),
      ("of_own", &["q/T.kt::q::Own"]),
      ("led", &["-"]),
    ],
  );
  check(
    "
-- q/T.kt
package q
class Tax(val a: Int)
class Duty(val a: Any, val b: Int)
class Fee(val a: Int, val b: Int) {
  object Factory { operator fun invoke(x: Int): Any = x }
}
class Rate(val a: Int)
-- p/U.kt
package p
import q.*
class H {
  val Tax: Int.() -> Int = { this }
  val Fee: Fee.Factory = q.Fee.Factory
  val Duty: Map<Int, Int>.(Int) -> Int = { it }
  val Rate: Map<Int, Int> = emptyMap()
  fun receiver() = Tax(1)
  fun nested() = Fee(1)
  fun generic() = Duty(mapOf(), 1)
  fun plain() = Rate(1)
}
",
    &[
      ("receiver", &["-"]),
      ("nested", &["-"]),
      ("generic", &["-", "-"]),
      ("plain", &["q/T.kt::q::Rate"]),
    ],
  );
  check(
    r#"
-- p/T.kt
package p
class Str(val x: Int)
class Tax(val x: Int)
class Num(val x: Int)
class Fee(val x: Int)
annotation class Mark(val Tax: Int)
-- p/U.kt
package p
class H {
  val Str = "x".let { { n: Int -> n } }
  val Num = -1_000
  val Fee = Fee(1).let { { n: Int -> n } }
  public @Mark(Tax = 1) val Tax: (Int) -> Int = { it }
  fun chained() = Str(1)
  fun annotated() = Tax(1)
  fun number() = Num(1)
  fun built() = Fee(1)
}
"#,
    &[
      ("chained", &["-"]),
      ("annotated", &["-"]),
      ("number", &["p/T.kt::p::Num"]),
      ("built", &["-"]),
    ],
  );
  check(
    "
-- q/T.kt
package q
class Tax(val x: Int)
class Fee(val x: Int)
-- p/U.kt
package p
import q.*
class Host {
  val Tax: (Int) -> Int = { it }
  val String.Tax: Int get() = 1
  fun f(): Any = Tax(1)
}
val Fee: (Int) -> Int = { it }
val String.Fee: Int get() = 1
fun g(): Any = Fee(1)
",
    &[("f", &["-"]), ("g", &["-"])],
  );
  check(
    "
-- p/U.kt
package p
class Item { class Leaf(val x: Int) }
class Other { fun Leaf(x: Int) = x }
class Host {
  val Item: Other = Other()
  fun f() = Item.Leaf(1)
}
fun g() = Item.Leaf(1)
",
    &[
      ("Host.f", &["?p/U.kt::p::Other::Leaf"]),
      ("g", &["p/U.kt::p::Item::Leaf"]),
    ],
  );
  check(
    "
-- p/T.kt
package p
class Item { class Leaf(val x: Int) }
class Alt { fun Leaf(x: Int) = x }
class Other { val Item = Alt() }
-- p/U.kt
package p
fun f1(o: Other): Any = with(o) { Item.Leaf(1) }
fun Other.f2(): Any = Item.Leaf(1)
fun f3(): Any = Item.Leaf(1)
",
    &[
      ("f1", &["-", "-"]),
      ("f2", &["-"]),
      ("f3", &["p/T.kt::p::Item::Leaf"]),
    ],
  );
  check(
    "
-- a.scala
package p
trait Maker { case class Fee(x: Int) }
case class Fee(x: Int)
object Use {
  def f = new Maker { val y = Fee(1) }
  def g = Fee(1)
}
",
    &[("f", &["-", "-"]), ("g", &["a.scala::p::Fee"])],
  );
  // The last one wins. What the class extends comes before them, unless one of
  // them has that too.
  check(
    "
-- p/A.scala
package p
trait Root { case class Tax(x: Int) }
trait Face { case class Tax(x: Int) }
trait Sub extends Root
trait Empty
class C1 extends Root { self: Face => def f1: Any = Tax(1) }
class C2 { self: Root with Face => def f2: Any = Tax(1) }
class C3 { self: Face with Sub => def f3: Any = Tax(1) }
class C4 extends Root { self: Root with Face => def f4: Any = Tax(1) }
class C5 extends Root { self: Sub with Face => def f5: Any = Tax(1) }
class C6 extends Root with Empty { self: Empty with Face => def f6: Any = Tax(1) }
",
    &[
      ("f1", &["p/A.scala::p::Root::Tax"]),
      ("f2", &["p/A.scala::p::Face::Tax"]),
      ("f3", &["p/A.scala::p::Root::Tax"]),
      ("f4", &["p/A.scala::p::Face::Tax"]),
      ("f5", &["p/A.scala::p::Face::Tax"]),
      ("f6", &["p/A.scala::p::Root::Tax"]),
    ],
  );
  check(
    "
-- p/Main.kt
package p
class Host {
  inner class Tax(val x: Int)
  companion object
}
fun Host.Companion.Tax(x: Int): Int = x
fun use() = Host.Tax(1)
",
    &[("use", &["?p/Main.kt::p::Tax"])],
  );
  // A companion has none of its class, so what the class inherits comes next.
  check(
    "
-- q/T.kt
package q
class Tax(val x: Int)
class Fee(val x: Int)
-- p/U.kt
package p
import q.Tax
import q.Fee
open class Base { class Tax(val x: Int) }
class Host : Base() {
  inner class Tax(val x: Int)
  inner class Fee(val x: Int)
  fun own(): Any = Tax(1)
  companion object {
    fun inherited(): Any = Tax(1)
    fun imported(): Any = Fee(1)
  }
}
",
    &[
      ("own", &["p/U.kt::p::Host::Tax"]),
      ("inherited", &["p/U.kt::p::Base::Tax"]),
      ("imported", &["q/T.kt::q::Fee"]),
    ],
  );
  check(
    "
-- q/T.kt
package q
class Box<T>(val x: T) { inner class Make { operator fun invoke(x: Int): Any = x } }
class Fee(val x: Int)
operator fun Fee.plus(f: (Int) -> Any): (Int) -> Any = f
-- p/U.kt
package p
import q.*
fun make(x: Int): (Int) -> Any = { it + x }
val Box: Box<Int>.Make = q.Box(1).Make()
val Fee = Fee(1) + make(2)
fun f(): Any = Box(1)
fun h(): Any = Fee(1)
",
    &[("f", &["-"]), ("h", &["-"])],
  );
  // It takes the companion.
  check(
    "
-- q/T.kt
package q
open class Lib { inner class Tax(val x: Int) }
class Root { class Tax(val x: Int) }
-- p/U.kt
package p
import q.Lib
import q.Root.Tax
class Host {
  companion object : Lib()
  class Deep { fun deep(): Any = Tax(1) }
}
class Other { fun other(): Any = Tax(1) }
",
    &[("deep", &["-"]), ("other", &["q/T.kt::q::Root::Tax"])],
  );
  // Not followed.
  check(
    "
-- q/T.kt
package q
open class Base { class Tax(val x: Int) }
open class Lib { inner class Tax(val x: Int); protected inner class Fee(val x: Int) }
class Root { class Fee(val x: Int) }
-- p/U.kt
package p
import q.*
import q.Root.Fee
open class Host : Base() {
  companion object : Lib()
  fun own(): Any = Tax(1)
  fun fee(): Any = Fee(1)
  class Deep { fun deep(): Any = Tax(1) }
}
class Child : Host() { fun child(): Any = Tax(1) }
",
    &[
      ("own", &["-"]),
      ("fee", &["q/T.kt::q::Root::Fee"]),
      ("deep", &["-"]),
      ("child", &["-"]),
    ],
  );
  check(
    "
-- q/T.kt
package q
class Box<T>(val x: T) { inner class Make { operator fun invoke(x: Int): Any = x } }
-- p/U.kt
package p
import q.*
val Box: Box<Int>
  .Make = q.Box(1).Make()
fun f(): Any = Box(1)
",
    &[("f", &["-"])],
  );
  check(
    "
-- q/T.kt
package q
class Tax(val f: (Int) -> Int)
class Fee(val x: Boolean)
-- p/U.kt
package p
import q.*
val Tax = Tax({ a -> a })
val Fee = Fee(1 > 0)
fun f(): Any = Tax({ it })
fun g(): Any = Fee(false)
",
    &[("f", &["q/T.kt::q::Tax"]), ("g", &["q/T.kt::q::Fee"])],
  );
  check(
    "
-- p/Main.kt
package p
class Outer {
  fun Item(x: Int) = x
  class Item { class Item }
  fun f() = Item.Item()
}
",
    &[("f", &["p/Main.kt::p::Outer::Item::Item"])],
  );
}

#[test]
fn a_name_may_come_from_a_base_class_or_a_companion() {
  check(
    "
-- A.kt
package app
open class Base {
  fun Tax(x: Int) = x
}
-- B.kt
package app
class Tax(val x: Int)
-- C.kt
package app
class Child : Base() {
  fun f() = Tax(1)
}
",
    &[("f", &["A.kt::app::Base::Tax"])],
  );
  check(
    "
-- A.kt
package app
open class Base {
  class Item
}
-- B.kt
package app
class Item
-- C.kt
package app
class Child : Base() {
  fun f() = Item()
}
",
    &[("f", &["A.kt::app::Base::Item"])],
  );
  // `Base` is a name too: the package's, and not `x.Base`.
  check(
    "
-- x/A.kt
package x
open class Base {
  class Item
}
-- app/A.kt
package app
open class Base
class Item
-- app/C.kt
package app
class Child : Base() {
  fun f() = Item()
}
",
    &[("f", &["app/A.kt::app::Item"])],
  );
  // A Kotlin interface passes on no class.
  check(
    "
-- A.kt
package app
interface Base {
  class Item
}
class Item
-- C.kt
package app
class Child : Base {
  fun f() = Item()
}
",
    &[("f", &["A.kt::app::Item"])],
  );
  check(
    "
-- A.kt
package app
class Box {
    companion object {
        class Item
    }
    fun f() = Item()
}
-- B.kt
package app
class Item
",
    &[("f", &["A.kt::app::Box::Companion::Item"])],
  );
  check(
    "
-- a.scala
package app
trait Protocol { case class Request(x: Int) }
-- b.scala
package app
case class Request(x: Int)
-- c.scala
package app
object Server extends Protocol { def f = Request(1) }
",
    &[("f", &["a.scala::app::Protocol::Request"])],
  );
  // A class that extends the type it stands in.
  check(
    "
-- S.kt
package app
sealed class State {
  class Idle(val x: Int) : State() {
    fun next() = Idle(1)
  }
}
-- E.scala
package s
sealed abstract class Eval
object Eval {
  final case class Memo(x: Int) extends Eval { def memo = Memo(1) }
}
",
    &[
      ("next", &["S.kt::app::State::Idle"]),
      ("memo", &["E.scala::s::Eval::Memo"]),
    ],
  );
  // `class Ior` and `object Ior` see nothing of each other.
  check(
    "
-- Ior.scala
package data
class Ior {
  case class Left(a: Int)
  def inside = Left(1)
}
object Ior {
  object Left { def f() = 1 }
  def outside = Left(1)
}
",
    &[
      ("inside", &["Ior.scala::data::Ior::Left"]),
      ("outside", &["-"]),
    ],
  );
  check(
    "
-- Base.kt
package p
open class Base { fun Item() = 1 }
-- Item.kt
package p
class Item(val x: Int)
-- Box.kt
package p
class Box {
  companion object : Base()
  fun f() = Item()
}
",
    &[("f", &["Base.kt::p::Base::Item"])],
  );
  check(
    "
-- a.kt
package p
open class Base {
  companion object { class Item }
}
class Item
class Child : Base() { fun f() = Item() }
",
    &[("f", &["a.kt::p::Item"])],
  );
  check(
    "
-- a.kt
package p
class Box {
  companion object Factory { class Item }
  fun f() = Item()
}
-- b.kt
package p
class Item
",
    &[("f", &["a.kt::p::Box::Factory::Item"])],
  );
  // Thirty levels of two interfaces each.
  check(
    "
-- A.kt
package p
interface A0
interface B0
interface A1 : A0, B0
interface B1 : A0, B0
interface A2 : A1, B1
interface B2 : A1, B1
interface A3 : A2, B2
interface B3 : A2, B2
interface A4 : A3, B3
interface B4 : A3, B3
interface A5 : A4, B4
interface B5 : A4, B4
interface A6 : A5, B5
interface B6 : A5, B5
interface A7 : A6, B6
interface B7 : A6, B6
interface A8 : A7, B7
interface B8 : A7, B7
interface A9 : A8, B8
interface B9 : A8, B8
interface A10 : A9, B9
interface B10 : A9, B9
interface A11 : A10, B10
interface B11 : A10, B10
interface A12 : A11, B11
interface B12 : A11, B11
interface A13 : A12, B12
interface B13 : A12, B12
interface A14 : A13, B13
interface B14 : A13, B13
interface A15 : A14, B14
interface B15 : A14, B14
interface A16 : A15, B15
interface B16 : A15, B15
interface A17 : A16, B16
interface B17 : A16, B16
interface A18 : A17, B17
interface B18 : A17, B17
interface A19 : A18, B18
interface B19 : A18, B18
interface A20 : A19, B19
interface B20 : A19, B19
interface A21 : A20, B20
interface B21 : A20, B20
interface A22 : A21, B21
interface B22 : A21, B21
interface A23 : A22, B22
interface B23 : A22, B22
interface A24 : A23, B23
interface B24 : A23, B23
interface A25 : A24, B24
interface B25 : A24, B24
interface A26 : A25, B25
interface B26 : A25, B25
interface A27 : A26, B26
interface B27 : A26, B26
interface A28 : A27, B27
interface B28 : A27, B27
interface A29 : A28, B28
interface B29 : A28, B28
interface A30 : A29, B29
interface B30 : A29, B29
class Leaf : A30, B30 { fun go() = Tax() }
class Tax
",
    &[("go", &["A.kt::p::Tax"])],
  );
  // What the object extends is none of the class's.
  check(
    "
-- a.scala
package p
trait Base { case class Item(x: Int) }
class Foo extends Base
object Foo { def inObj = Item(1) }
trait Proto { case class Req(x: Int) }
class Bar { def inCls = Req(1) }
object Bar extends Proto { def own = Req(1) }
-- b.scala
package p
case class Item(x: Int)
case class Req(x: Int)
-- c.scala
package p
object Outside { def viaObj = Foo.Item(1) }
object Through { def viaBar = Bar.Req(1) }
",
    &[
      ("inObj", &["b.scala::p::Item"]),
      ("inCls", &["b.scala::p::Req"]),
      ("own", &["a.scala::p::Proto::Req"]),
      ("viaObj", &["-"]),
      ("viaBar", &["a.scala::p::Proto::Req"]),
    ],
  );
  check(
    "
-- data/Left.scala
package data
case class Left(a: Int)
-- data/Ior.scala
package data
class Ior {
  object Left { def apply(a: Int) = a }
  def inside = Left(1)
}
object Ior {
  case class Left(a: Int)
  def outside = Left(1)
}
",
    &[
      ("inside", &["-"]),
      ("outside", &["data/Ior.scala::data::Ior::Left"]),
    ],
  );
  check(
    "
-- a.scala
package p
trait B { case class Request(x: Int) }
case class Request(x: Int)
-- b.scala
package p
trait A { self: B => def f = Request(1) }
trait C { self => def g = Request(1) }
",
    &[
      ("f", &["a.scala::p::B::Request"]),
      ("g", &["a.scala::p::Request"]),
    ],
  );
  check(
    "
-- b.scala
package p
trait Outer[T] { case class Item(x: Int); trait Inner }
case class Item(x: Int)
class Child extends Outer[Int]#Inner { def g = Item(1) }
",
    &[("g", &["b.scala::p::Item"])],
  );
  // `package object p` is no type that the path goes through.
  check(
    "
-- c/p/M.scala
package c.p
class Host extends c.q.Lib { def inherited = Tax(1) }
case class Tax(x: Int)
-- c/p/package.scala
package c
package object p {
  def inside = c.q.Obj.Fee(1)
}
-- c/q/Lib.scala
package c.q
class Lib { case class Tax(x: Int) }
object Obj { case class Fee(x: Int) }
-- c/q/package.scala
package c
package object q
",
    &[
      ("inherited", &["c/q/Lib.scala::c.q::Lib::Tax"]),
      ("inside", &["?c/q/Lib.scala::c.q::Obj::Fee"]),
    ],
  );
  // A class takes nothing of it.
  check(
    "
-- a.kt
package p
interface Face {
  companion object { fun Tax(x: Int) = x }
}
class Tax(val x: Int)
-- b.kt
package p
class Child : Face { fun f() = Tax(1) }
",
    &[("f", &["a.kt::p::Tax"])],
  );
  check(
    "
-- a.scala
package p
trait Base { def Tax(x: Int): Int = x }
object Foo extends Base { class Tax(x: Int) }
-- b.scala
package q
import p.Foo._
object Use { def f1 = Tax(1) }
",
    &[("f1", &["a.scala::p::Base::Tax"])],
  );
  // So does its package.
  check(
    "
-- q/Lib.scala
package q
trait Lib { case class Tax(x: Int) }
-- a/Tax.scala
package a
case class Tax(x: Int)
-- a/p/package.scala
package a
package object p extends q.Lib {
  def inside = Tax(1)
}
-- a/p/Use.scala
package a
package p
object Use { def beside = Tax(1) }
-- a/p/Fee.scala
package a.p
case class Fee(x: Int)
-- a/Use.scala
package a
object Above {
  def above = p.Fee(1)
  def own = Tax(1)
}
",
    &[
      ("inside", &["q/Lib.scala::q::Lib::Tax"]),
      ("beside", &["q/Lib.scala::q::Lib::Tax"]),
      ("above", &["?a/p/Fee.scala::a.p::Fee"]),
      ("own", &["a/Tax.scala::a::Tax"]),
    ],
  );
  check(
    "
-- c/p/Main.scala
package c.p
case class Tax(x: Int)
-- c/p/package.scala
package c
package object p extends c.q.Lib {
  def inside = Tax(1)
  def of_base = Fee(1)
}
-- c/q/Lib.scala
package c.q
class Lib { case class Tax(x: Int); case class Fee(x: Int) }
-- c/Use.scala
package c.u
import c.p._
object Obj {
  def own = Tax(1)
  def inherited = Fee(1)
}
",
    &[
      ("own", &["c/p/Main.scala::c.p::Tax"]),
      ("inherited", &["c/q/Lib.scala::c.q::Lib::Fee"]),
      ("inside", &["c/p/Main.scala::c.p::Tax"]),
      ("of_base", &["c/q/Lib.scala::c.q::Lib::Fee"]),
    ],
  );
  check(
    "
-- a.scala
package p
trait B { case class Request(x: Int) }
trait C
case class Request(x: Int)
-- b.scala
package p
trait A1 {
  // needs B
  self: B =>
  def f1 = Request(1)
}
trait A2:
  self: B =>
  def f2 = Request(1)
end A2
trait A3 {
  this: (B with C) =>
  def f3 = Request(1)
}
class A4(x: Int = { 1 }) {
  self: C & B =>
  def f4 = Request(1)
}
trait A5 {
  self: B @unchecked =>
  def f5 = Request(1)
}
",
    &[
      ("f1", &["a.scala::p::B::Request"]),
      ("f2", &["a.scala::p::B::Request"]),
      ("f3", &["a.scala::p::B::Request"]),
      ("f4", &["a.scala::p::B::Request"]),
      ("f5", &["a.scala::p::B::Request"]),
    ],
  );
  // Whichever call comes first.
  check(
    "
-- p/A.kt
package p
open class Root { class Item }
class Child : A() { fun g(): Any = Item() }
open class A : Root(), Holder.Marker { interface Shape; fun f(): Any = Item() }
class Holder : A.Shape { interface Marker }
-- p/B.kt
package p
class Item
",
    &[
      ("g", &["p/A.kt::p::Root::Item"]),
      ("f", &["p/A.kt::p::Root::Item"]),
    ],
  );
  check(
    "
-- q/Lib.scala
package q
trait Lib { case class Tax(x: Int) }
-- c/p/package.scala
package c
package object p extends q.Lib
-- other/Use.scala
package other
object Use { def f = c.p.Tax(1) }
-- c/Use.scala
package c
object In { def g = p.Tax(1) }
-- p/Tax.scala
package p
case class Tax(x: Int)
",
    &[
      ("f", &["?q/Lib.scala::q::Lib::Tax"]),
      ("g", &["?q/Lib.scala::q::Lib::Tax"]),
    ],
  );
}

#[test]
fn a_value_of_the_name_is_no_class() {
  // `config` is a value, and no package.
  check(
    "
-- config/Item.kt
package config
class Item
-- app/M.kt
package app
class Cfg {
  fun Item() = 1
}
class M(val config: Cfg) {
  fun f() = config.Item()
}
fun g(config: Cfg) = config.Item()
",
    &[
      ("f", &["?app/M.kt::app::Cfg::Item"]),
      ("g", &["?app/M.kt::app::Cfg::Item"]),
    ],
  );
  check(
    "
-- p/T.kt
package p
class Tax(val x: Int)
class Request {
  class Builder
}
-- p/Use.kt
package p
fun g(Request: Any) = Request.Builder()
class Use(val Tax: (Int) -> Int) {
  fun go() = Tax(1)
}
class Body {
  val Tax = ::g
  fun body() = Tax(1)
}
",
    &[("g", &["-"]), ("Use.go", &["-"]), ("body", &["-"])],
  );
  check(
    "
-- A.kt
package p
typealias Desc = Node.Desc
open class Node {
  class Desc
  fun near() = Desc()
}
fun far() = Desc()
",
    &[("near", &["A.kt::p::Node::Desc"]), ("far", &["-"])],
  );
  check(
    "
-- s/L.scala
package s
case class Levy(x: Int)
-- s/U.scala
package s
class SUse(Levy: Int => Int) { def sgo() = Levy(1) }
object SObj {
  val Levy = 1
  def sprop() = Levy(1)
}
",
    &[("sgo", &["-"]), ("sprop", &["-"])],
  );
  check(
    "
-- p/G.scala
package p
given Tax: (Int => Int) = x => x
object Use { def go() = Tax(1) }
",
    &[("go", &["-"])],
  );
  check(
    "
-- config/Item.kt
package config
class Item
-- app/M.kt
package app
class Cfg { fun Item() = 1 }
class M(config: Cfg) { val a = config.Item() }
",
    &[("M.a", &["?app/M.kt::app::Cfg::Item"])],
  );
  check(
    "
-- app/Tax.kt
package app
class Tax(val x: Int)
-- app/M.kt
package app
open class Base { val Tax: (Int) -> Int = { it } }
class Child : Base() { fun inherited() = Tax(1) }
class C {
  companion object { val Tax = { x: Int -> x } }
  fun companion() = Tax(1)
}
class Use(Tax: (Int) -> Int) { val initial = Tax(1) }
-- b/Alias.kt
package b
typealias Duty = String
val Levy = ::println
-- q/T.kt
package q
class Duty(val x: Int)
class Levy(val x: Int)
-- b/Use.kt
package b
import q.*
fun alias() = Duty(1)
fun value() = Levy(1)
",
    &[
      ("inherited", &["-"]),
      ("companion", &["-"]),
      ("initial", &["-"]),
      ("alias", &["-"]),
      ("value", &["-"]),
    ],
  );
  check(
    "
-- p/T.kt
package p
class Tax(val x: Int)
class Wrong : Exception() { operator fun invoke(x: Int) = x }
-- p/U.kt
package p
fun f() {
  try {
  } catch (Tax: Wrong) {
    Tax(1)
  }
}
",
    &[("f", &["-"])],
  );
  // One that can have no `invoke` is passed over.
  check(
    "
-- p/T.kt
package p
class Tax(val x: Int)
class Fee(val x: Int)
-- p/U.kt
package p
enum class Called { Tax; operator fun invoke(x: Int) = x; fun f(): Any = Tax(1) }
enum class Plain { Fee; fun g(): Any = Fee(1) }
interface Inv { operator fun invoke(x: Int): Int = x }
enum class ByBase : Inv { Tax; fun h(): Any = Tax(1) }
enum class ByType : (Int) -> Int {
  Fee { override fun invoke(x: Int) = x };
  fun i(): Any = Fee(1)
}
",
    &[
      ("f", &["-"]),
      ("g", &["p/T.kt::p::Fee"]),
      ("h", &["-"]),
      ("i", &["-"]),
    ],
  );
  // Then it is a guess at best.
  check(
    "
-- a/b/Item.kt
package a.b
class Item
-- config/Kind.kt
package config
class Kind
-- app/M.kt
package app
class Inner { fun Item() = 1 }
class Outer { val b = Inner() }
class Cfg { val Kind = { 1 } }
class M {
  val a = Outer()
  val config = Cfg()
  fun chain() = a.b.Item()
  fun single() = config.Kind()
}
",
    &[
      ("chain", &["?app/M.kt::app::Inner::Item"]),
      ("single", &["?config/Kind.kt::config::Kind"]),
    ],
  );
  check(
    "
-- src/main/kotlin/p/Tax.kt
package p
class Tax(val x: Int)
class Host
fun Host.ext() = Tax(1)
-- src/test/kotlin/p/Fakes.kt
package p
class FakeHost { val Tax: (Int) -> Int = { it } }
",
    &[("ext", &["src/main/kotlin/p/Tax.kt::p::Tax"])],
  );
  check(
    "
-- sconfig/Item.scala
package sconfig
case class Item(x: Int)
-- s/L.scala
package s
case class Levy(x: Int)
-- s/U.scala
package s
class SCfg { def Item(x: Int) = x }
class SUse(sconfig: SCfg, Levy: Int => Int) {
  val sa = sconfig.Item(1)
  val sb = Levy(1)
}
trait T(Levy: Int => Int) { def ft = Levy(1) }
trait SBase { val Levy: Int => Int = identity }
object SInh extends SBase { def si = Levy(1) }
",
    &[
      ("sa", &["?s/U.scala::s::SCfg::Item"]),
      ("sb", &["-"]),
      ("ft", &["-"]),
      ("si", &["-"]),
    ],
  );
  check(
    "
-- a/b/Item.scala
package a.b
case class Item(x: Int)
-- q/Tax.scala
package q
case class Tax(x: Int)
-- p/Tax.scala
package p
case class Tax(x: Int)
-- p/Use.scala
package p
extension (Tax: Int => Int)
  def extended = Tax(1)
class Inner { def Item(x: Int) = x }
class Outer { val b = new Inner }
object Use {
  def local_given = { given Tax: (Int => Int) = x => x; Tax(1) }
  def matched(x: Any) = x match { case Tax: (Int => Int) => Tax(1); case _ => 0 }
  def generated(xs: List[Outer]) = for (a <- xs) yield a.b.Item(1)
}
enum Kind { import q.Tax; case A; def of_enum = Tax(1) }
-- p/package.scala
package object p {
  import q.Tax
  def of_package = Tax(1)
}
",
    &[
      ("extended", &["-"]),
      ("local_given", &["-"]),
      ("matched", &["-"]),
      ("generated", &["?p/Use.scala::p::Inner::Item"]),
      ("of_enum", &["-"]),
      ("of_package", &["-"]),
    ],
  );
}

#[test]
fn an_import_brings_in_what_it_names() {
  check(
    "
-- lib/T.kt
package lib
class Tax
-- app/T.kt
package app
class Tax
-- app/M.kt
package app
import lib.Tax // the one
fun f() = Tax()
-- app/N.kt
package app
import lib.Tax;
fun g() = Tax()
",
    &[
      ("f", &["lib/T.kt::lib::Tax"]),
      ("g", &["lib/T.kt::lib::Tax"]),
    ],
  );
  check(
    "
-- lib/T.scala
package lib
case class Tax(x: Int)
case class Rate(x: Int)
case class Fee(x: Int)
-- app/T.scala
package app
case class Tax(x: Int)
-- app/M.scala
package app
import lib.Tax, lib.Rate
class M { def f = { Tax(1); Rate(1) } }
-- app/S.scala
package app
import lib.*
class S { def star3 = Fee(1) }
-- app/R.scala
package app
import lib.Rate as Tax
class R { def ren = Tax(1) }
",
    &[
      ("f", &["lib/T.scala::lib::Rate", "lib/T.scala::lib::Tax"]),
      ("star3", &["lib/T.scala::lib::Fee"]),
      ("ren", &["-"]),
    ],
  );
  check(
    "
-- a.scala
package a
case class Tax(x: Int)
case class Fee(x: Int)
-- m2.scala
package m
import a.{Tax => _, _}
class M { def f = { Tax(1); Fee(1) } }
",
    &[("f", &["a.scala::a::Fee", "-"])],
  );
  // A path starts in the packages of the file, innermost first.
  check(
    "
-- u.scala
package util
case class Tax(x: Int)
-- au.scala
package app.util
case class Tax(x: Int)
-- m.scala
package app
import util.Tax
class M { def f = Tax(1) }
-- Root.scala
object Store { case class Item(n: Int) }
-- a/b/P.scala
package a.b
object Store { case class Item(n: Int) }
-- a/b/U.scala
package a.b
import Store.Item
object Use { def use() = Item(1) }
",
    &[
      ("f", &["au.scala::app.util::Tax"]),
      ("use", &["a/b/P.scala::a.b::Store::Item"]),
    ],
  );
  // `package com.app.util` sees nothing of `com.app`, which two lines do.
  check(
    "
-- A.scala
package com.app
case class List(x: Int)
-- B.scala
package com.app.util
class M { def one = List(1) }
-- C.scala
package com.app
package util
class N { def two = List(1) }
",
    &[("one", &["-"]), ("two", &["A.scala::com.app::List"])],
  );
  // The wildcard may bring in a `Duration` that this graph lacks.
  check(
    r#"
-- A.scala
package com.foo
case class Duration(n: Long, unit: String)
-- B.scala
package com.foo
import scala.concurrent.duration._
class M { def f = Duration(1, "s") }
-- C.scala
package com.foo
class N { def g = Duration(1, "s") }
"#,
    &[
      ("f", &["?A.scala::com.foo::Duration"]),
      ("g", &["A.scala::com.foo::Duration"]),
    ],
  );
  check(
    "
-- lib/T.kt
package lib.deep
class Tax {
  class Part
}
-- M.kt
package app
fun f() = lib.deep.Tax()
fun g() = lib.deep.Tax.Part()
",
    &[
      ("f", &["?lib/T.kt::lib.deep::Tax"]),
      ("g", &["?lib/T.kt::lib.deep::Tax::Part"]),
    ],
  );
  check(
    "
-- a/Tax.scala
package a
case class Tax(x: Int)
-- b/Tax.scala
package b
case class Tax(x: Int)
-- m/Tax.scala
package m
case class Tax(x: Int)
-- m/Use.scala
package m
import a.{Tax => Other}, b._
object Use { def f = Tax(1) }
-- c/Use.scala
package c
import a.{Tax => /* c */ Other, _}
object U { def g = Tax(1) }
-- d/Use.scala
package d
import _root_.a.Tax
object V { def h = Tax(1) }
",
    &[
      ("f", &["b/Tax.scala::b::Tax"]),
      ("g", &["-"]),
      ("h", &["a/Tax.scala::a::Tax"]),
    ],
  );
  // It takes an `Ior`, not the object.
  check(
    "
-- data/Ior.scala
package data
class Ior { case class Left(a: Int) }
object Ior { object Left { def apply(a: Int) = a } }
-- app/U1.scala
package app
import data.Ior._
object U1 { def f1 = Left(1) }
-- app/U2.scala
package app
import data.Ior.Left
object U2 { def f2 = Left(1) }
-- app/U3.scala
package app
object U3 { def f3 = data.Ior.Left(1) }
",
    &[("f1", &["-"]), ("f2", &["-"]), ("f3", &["-"])],
  );
  check(
    "
-- a.scala
package p
import p.Solo.Tax
object Solo { case class Tax(x: Int) }
case class Tax(x: Int)
object Use { def f = Tax(1) }
",
    &[("f", &["a.scala::p::Tax"])],
  );
  // What it names is not looked up.
  check(
    "
-- q.scala
package q
case class Tax(x: Int)
-- b.scala
package p
case class Fee(x: Int)
-- a.scala
package p
case class Tax(x: Int)
object Use {
  def by_def = { import q.Tax; Tax(1) }
  def around = Tax(1)
  def by_star = { import r._; Fee(1) }
  def own_file = { import r._; Tax(1) }
}
class In {
  import q.Tax
  def by_class = Tax(1)
}
",
    &[
      ("by_def", &["-"]),
      ("around", &["a.scala::p::Tax"]),
      ("by_star", &["?b.scala::p::Fee"]),
      ("own_file", &["a.scala::p::Tax"]),
      ("by_class", &["-"]),
    ],
  );
  check(
    "
-- a/b.scala
package a.b
case class Tax(x: Int)
object Obj { case class Fee(x: Int) }
-- b.scala
package b
case class Tax(x: Int)
-- r.scala
package r
import a.b
import b.Tax
import b.Obj
import Obj._
object Use {
  def f = Tax(1)
  def g = Fee(1)
}
",
    &[
      ("f", &["a/b.scala::a.b::Tax"]),
      ("g", &["a/b.scala::a.b::Obj::Fee"]),
    ],
  );
  check(
    "
-- a.scala
package a
object b { case class Tax(x: Int) }
-- b.scala
package b
case class Tax(x: Int)
case class Fee(x: Int)
-- U.scala
package r
import a._
import b.Tax
object Use { def f = Tax(1) }
-- V.scala
package r
import b.Fee
import a._
object Use2 { def g = Fee(1) }
",
    &[("f", &["a.scala::a::b::Tax"]), ("g", &["b.scala::b::Fee"])],
  );
  check(
    "
-- a.scala
package cats.data
case class Chain(x: Int)
case class Link(x: Int)
-- b.scala
package data
case class Chain(x: Int)
case class Link(x: Int)
-- U.scala
package r
import cats._
import data.Chain
object U { def f = Chain(1) }
-- V.scala
package r
import cats._
import data._
object V { def g = Link(1) }
-- W.scala
package r
import data.Chain
import cats._
object W { def h = Chain(1) }
",
    &[
      ("f", &["a.scala::cats.data::Chain"]),
      ("g", &["a.scala::cats.data::Link"]),
      ("h", &["b.scala::data::Chain"]),
    ],
  );
  check(
    "
-- x.scala
package x.data
case class Chain(x: Int)
-- y.scala
package y.data
case class Chain(x: Int)
-- U.scala
package r
import x.data
import y._
import data.Chain
object U { def f = Chain(1) }
-- V.scala
package r
import y._
import x.data
import data.Chain
object V { def g = Chain(1) }
",
    &[
      ("f", &["x.scala::x.data::Chain"]),
      ("g", &["x.scala::x.data::Chain"]),
    ],
  );
  // Nothing private, and no class without an object.
  check(
    "
-- a.scala
package a
object Host {
  private object d { case class Fee(x: Int) }
  private[a] object e { case class Num(x: Int) }
}
class g
-- d.scala
package d
case class Fee(x: Int)
-- e.scala
package e
case class Num(x: Int)
-- g.scala
package g
case class Rate(x: Int)
-- U.scala
package r
import a.Host._
import d.Fee
import e.Num
object U { def f = Fee(1); def h = Num(1) }
-- V.scala
package r
import a._
import g.Rate
object V { def i = Rate(1) }
",
    &[
      ("f", &["d.scala::d::Fee"]),
      ("h", &["e.scala::e::Num"]),
      ("i", &["g.scala::g::Rate"]),
    ],
  );
  // Not followed.
  check(
    "
-- a.scala
package a
trait Base { object c { case class Tax(x: Int) }; val D = Real }
object Real { case class Due(x: Int) }
object Sub extends Base
-- c.scala
package c
case class Tax(x: Int)
-- D.scala
package D
case class Due(x: Int)
-- U.scala
package r
import a.Sub._
import c.Tax
import D.Due
object U { def f = Tax(1); def h = Due(1) }
",
    &[("f", &["-"]), ("h", &["-"])],
  );
  check(
    "
-- a.scala
package a.sub
def Num(x: Int): Int = x
val Rate: Int => Int = x => x
-- sub.scala
package sub
case class Num(x: Int)
case class Rate(x: Int)
-- U.scala
package r
import a._
import sub.Num
import sub.Rate
object U { def f = Num(1); def h = Rate(1) }
",
    &[("f", &["a.scala::a.sub::Num"]), ("h", &["-"])],
  );
  check(
    "
-- T.scala
package p
object Item { case class Leaf(x: Int) }
object Alt { case class Leaf(x: Int) }
-- U.scala
package p
class Host { def Item = Alt; def f = Item.Leaf(1) }
class Other { def h = Item.Leaf(1) }
",
    &[("f", &["-"]), ("h", &["T.scala::p::Item::Leaf"])],
  );
  check(
    "
-- T.scala
package p
object Item { case class Leaf(x: Int) }
object Alt { case class Leaf(x: Int) }
case class Tax(x: Int)
-- U.scala
package q
import p._
class Host { given Item: Alt.type = Alt; def f = Item.Leaf(1) }
class Other { def Item(using c: Int) = Alt; def g(using Int) = Item.Leaf(1) }
class Far { given Tax: (Int => Any) = x => x; def h = Tax(1) }
",
    &[("f", &["-"]), ("g", &["-"]), ("h", &["-"])],
  );
  // The class and its object have one qualified name.
  check(
    "
-- T.scala
package p
class Foo { def Config(x: Int): Int = x }
object Foo { object Config { case class Leaf(x: Int) }; def f: Any = Config.Leaf(1) }
",
    &[("f", &["T.scala::p::Foo::Config::Leaf"])],
  );
  // Scala 2 has both. Which is meant is not told apart.
  check(
    "
-- T.scala
package p
object Deep { case class Tax(x: Int) }
class Node { class Deep }
object Node {
  object Deep { case class Tax(x: Int) }
  def f = Deep.Tax(1)
}
",
    &[("f", &["-"])],
  );
  check(
    "
-- a.scala
package a
object config { case class Item(x: Int) }
-- U.scala
package r
import a._
object U { def f = config.Item(1) }
-- V.scala
package a
object V { def g = config.Item(1) }
",
    &[
      ("f", &["?a.scala::a::config::Item"]),
      ("g", &["?a.scala::a::config::Item"]),
    ],
  );
  // Not followed.
  check(
    "
-- a.scala
package a
object Box { val D = Real }
object Real { object c { case class Tax(x: Int) } }
-- c.scala
package c
case class Tax(x: Int)
-- U.scala
package r
import a.Box.D._
import c.Tax
object U { def f = Tax(1) }
",
    &[("f", &["-"])],
  );
  check(
    "
-- T.scala
package p
object Deep { trait Tax { case class Fee(x: Int) } }
class Root {
  trait Real { case class Fee(x: Int) }
  class Deep { trait Tax extends Real }
  trait Use { self: Deep#Tax => def f = Fee(1) }
}
",
    &[("f", &["T.scala::p::Root::Real::Fee"])],
  );
  // No path starts at a type.
  check(
    "
-- T.scala
package p
object Id { case class Leaf(x: Int) }
object Use {
  type Id = Long
  def f = Id.Leaf(1)
}
",
    &[("f", &["T.scala::p::Id::Leaf"])],
  );
  check(
    "
-- d.scala
package d
case class Fee(x: Int)
-- U.scala
package r
import r.Host._
import d.Fee
object Host {
  private object d { case class Fee(x: Int) }
  def inside = Fee(1)
}
object Other { def outside = Fee(1) }
",
    &[
      ("inside", &["d.scala::d::Fee"]),
      ("outside", &["d.scala::d::Fee"]),
    ],
  );
  // Production code does not see it.
  check(
    "
-- src/main/scala/d.scala
package d
case class Fee(x: Int)
-- src/main/scala/a.scala
package a
case class Num(x: Int)
-- src/test/scala/T.scala
package a.d
case class Fee(x: Int)
-- src/main/scala/U.scala
package r
import a._
import d.Fee
object U { def f = Fee(1) }
-- src/test/scala/V.scala
package r
import a._
import d.Fee
object V { def g = Fee(1) }
",
    &[
      ("f", &["src/main/scala/d.scala::d::Fee"]),
      ("g", &["src/test/scala/T.scala::a.d::Fee"]),
    ],
  );
  // And at no `trait` that stands nearer.
  check(
    "
-- T.scala
package p
trait Face { case class Tax(x: Int) }
object Deep { case class Tax(x: Int) }
object Alt { val Fee: Int => Any = x => x }
trait Low { case class Fee(x: Int) }
-- U.scala
package q
import p._
class Root {
  trait Deep extends Face
  trait Alt extends Low
  def f = Deep.Tax(1)
  def g = Alt.Fee(1)
}
class Heir extends Deep.Tax(1)
class Far extends Low { def h = Fee(1) }
",
    &[
      ("f", &["T.scala::p::Deep::Tax"]),
      ("g", &["-"]),
      ("h", &["T.scala::p::Low::Fee"]),
    ],
  );
  // A value of the name would not be in the graph.
  check(
    "
-- a.scala
package a
object config { case class Item(x: Int) }
-- U.scala
package r
import a.config
object U { def f = config.Item(1) }
",
    &[("f", &["?a.scala::a::config::Item"])],
  );
  check(
    "
-- a.scala
package a
object b { object c { case class Tax(x: Int) } }
object d { case class Fee(x: Int) }
object Box { object Real { case class Due(x: Int) }; val D = Real }
-- ab.scala
package a.sub
case class Num(x: Int)
-- c.scala
package c
case class Tax(x: Int)
-- d.scala
package d
case class Fee(x: Int)
-- big.scala
package D
case class Due(x: Int)
-- sub.scala
package sub
case class Num(x: Int)
-- U1.scala
package r
import a._
import b._
import c.Tax
object U1 { def two_stars = Tax(1) }
-- U2.scala
package r
import a.b
import b._
import c.Tax
object U2 { def below_a_name = Tax(1) }
-- U3.scala
package r
import a.{d => _, _}
import d.Fee
object U3 { def hidden = Fee(1) }
-- U4.scala
package r
import a._
import sub.Num
object U4 { def package_below = Num(1) }
-- U5.scala
package r
import a.Box._
import D.Due
object U5 { def by_value = Due(1) }
",
    &[
      ("two_stars", &["a.scala::a::b::c::Tax"]),
      ("below_a_name", &["a.scala::a::b::c::Tax"]),
      ("hidden", &["d.scala::d::Fee"]),
      ("package_below", &["ab.scala::a.sub::Num"]),
      ("by_value", &["-"]),
    ],
  );
}

#[test]
fn a_private_class_is_seen_where_its_language_shows_it() {
  // In its file, and by no subclass.
  check(
    "
-- a.kt
package p
private class Tax(val x: Int)
fun own() = Tax(1)
-- q.kt
package q
class Tax(val x: Int)
-- b.kt
package p
import q.*
fun far() = Tax(1)
-- c.kt
package p
open class Base {
  private class Item
  fun inBase() = Item()
}
class Item
-- d.kt
package p
class Child : Base() {
  fun below() = Item()
}
",
    &[
      ("own", &["a.kt::p::Tax"]),
      ("far", &["q.kt::q::Tax"]),
      ("inBase", &["c.kt::p::Base::Item"]),
      ("below", &["c.kt::p::Item"]),
    ],
  );
  // In its package, `private[p]` by a subclass too.
  check(
    "
-- a.scala
package p
private case class Tax(x: Int)
trait Base { private case class Item(x: Int); private[p] case class Seen(x: Int) }
case class Item(x: Int)
-- b.scala
package p
object Use extends Base {
  def tax = Tax(1)
  def item = Item(1)
  def seen = Seen(1)
}
",
    &[
      ("tax", &["a.scala::p::Tax"]),
      ("item", &["a.scala::p::Item"]),
      ("seen", &["a.scala::p::Base::Seen"]),
    ],
  );
  // A glob passes on only what is public, and all of it below the module.
  check(
    "
-- src/lib.rs
pub mod other;
pub mod a;
pub mod b;
pub mod k;
pub mod d;
-- src/other.rs
pub struct Tax(pub i32);
pub struct Rate(pub i32);
pub struct Fee(pub i32);
-- src/a.rs
use crate::other::Tax;
pub use crate::other::Rate;
pub(crate) use crate::other::Fee;
struct Ok(i32);
struct Duty(i32);
pub mod below;
-- src/a/below.rs
use super::*;
pub fn sees() { Duty(1); Tax(1); }
-- src/k.rs
pub enum Kind { Duty(i32) }
-- src/d.rs
pub struct Duty(pub i32);
-- src/b.rs
use crate::a::*;
use crate::k::Kind::*;
pub fn ok() -> Result<i32, ()> { Ok(1) }
pub fn hidden() { Tax(1); }
pub fn variant() { Duty(1); }
pub fn passed() { Rate(1); Fee(1); }
",
    &[
      ("ok", &["-"]),
      ("hidden", &["-"]),
      ("variant", &["-"]),
      ("passed", &["src/other.rs::Fee", "src/other.rs::Rate"]),
      ("sees", &["src/a.rs::Duty", "src/other.rs::Tax"]),
    ],
  );
  check(
    "
-- src/lib.rs
pub mod a;
pub mod d;
pub mod b;
-- src/a.rs
struct Duty(i32);
-- src/d.rs
pub struct Duty(pub i32);
-- src/b.rs
use crate::a::*;
use crate::d::*;
pub fn other() { Duty(1); }
",
    &[("other", &["src/d.rs::Duty"])],
  );
  check(
    "
-- a.kt
package p
class Box {
  companion object { private class Item }
  fun f() = Item()
}
-- b.kt
package p
class Item
",
    &[("f", &["a.kt::p::Box::Companion::Item"])],
  );
  check(
    "
-- q/Tax.scala
package q
private case class Tax(x: Int)
private case class Fee(x: Int)
-- p/Tax.scala
package p
case class Tax(x: Int)
-- p/Use.scala
package p
import q._
object Use { def f = Tax(1) }
-- q/r/Sub.scala
package q
package r
object Sub { def g = Fee(1) }
",
    &[
      ("f", &["?p/Tax.scala::p::Tax"]),
      ("g", &["q/Tax.scala::q::Fee"]),
    ],
  );
  // `src/main.rs` sees only what is public in `src/lib.rs`.
  check(
    "
-- src/lib.rs
struct Ok(i32);
pub(crate) struct Err(pub i32);
pub struct Public(pub i32);
pub mod a;
pub mod b;
-- src/main.rs
use x::*;
fn main() { let _: Result<i32, ()> = Ok(1); }
fn public() { Public(1); }
fn of_crate() -> Result<(), i32> { Err(1) }
-- src/a/mod.rs
pub mod sub;
use self::sub::*;
pub fn parent() { Some(1); Near(1); }
-- src/a/sub.rs
pub(super) struct Some(pub i32);
pub(super) struct Near(pub i32);
-- src/b.rs
use crate::a::sub::*;
pub fn go() -> Option<i32> { Some(1) }
",
    &[
      ("main", &["-"]),
      ("public", &["src/lib.rs::Public"]),
      ("of_crate", &["-"]),
      ("go", &["-"]),
      ("parent", &["src/a/sub.rs::Near", "src/a/sub.rs::Some"]),
    ],
  );
  // The second passes on no more than the first may see.
  check(
    "
-- src/lib.rs
pub mod a;
pub mod b;
pub mod c;
-- src/a/mod.rs
pub mod sub;
pub mod up;
pub use self::sub::*;
struct Err(i32);
pub fn own() { Ok(1); Err(1); }
-- src/a/sub.rs
pub(super) struct Ok(pub i32);
-- src/a/up.rs
pub use super::*;
pub fn below() { Err(1); }
-- src/b.rs
use crate::a::*;
pub fn near() -> Result<i32, ()> { Ok(1) }
-- src/c.rs
use crate::a::up::*;
pub fn far() -> Result<(), i32> { Err(1) }
",
    &[
      ("own", &["src/a/mod.rs::Err", "src/a/sub.rs::Ok"]),
      ("below", &["src/a/mod.rs::Err"]),
      ("near", &["-"]),
      ("far", &["-"]),
    ],
  );
  check(
    "
-- q/Tax.scala
package q
private[q] case class Tax(x: Int)
object In { def inside = Tax(1) }
-- p/Tax.scala
package p
case class Tax(x: Int)
case class Fee(x: Int)
-- p/Use.scala
package p
import q._
object Use { def f = Tax(1) }
-- p/A.scala
package p
import p.A._
object A {
  private case class Fee(x: Int)
  def own = Fee(1)
}
object B { def other = Fee(1) }
",
    &[
      ("inside", &["q/Tax.scala::q::Tax"]),
      ("f", &["?p/Tax.scala::p::Tax"]),
      ("own", &["p/A.scala::p::A::Fee"]),
      ("other", &["?p/Tax.scala::p::Fee"]),
    ],
  );
  // What the import names can't be seen from `q`.
  check(
    "
-- c/Solo.scala
package c.p
object Solo {
  private[p] case class Tax(x: Int)
  private[c] case class Fee(x: Int)
}
-- c/p/Use.scala
package c.p
import Solo.Tax
object In { def inside = Tax(1) }
-- c/Tax.scala
package c
case class Tax(x: Int)
case class Fee(x: Int)
-- c/q/Use.scala
package c
package q
import c.p.Solo.Tax
import c.p.Solo.Fee
object Out {
  def outside = Tax(1)
  def wider = Fee(1)
}
",
    &[
      ("inside", &["c/Solo.scala::c.p::Solo::Tax"]),
      ("outside", &["-"]),
      ("wider", &["c/Solo.scala::c.p::Solo::Fee"]),
    ],
  );
  check(
    r#"
-- a/Base.kt
package a
open class Base { protected class Error(val s: String) }
class Child : Base() { fun own() = Error("x") }
-- b/Use.kt
package b
import a.Base.*
fun use() = Error("boom")
"#,
    &[("use", &["-"]), ("own", &["a/Base.kt::a::Base::Error"])],
  );
  // Its heirs see it, and the package that it names.
  check(
    "
-- Host.scala
package p
object Host { protected[p] case class Tax(x: Int) }
-- Tax.scala
package p
case class Tax(x: Int)
-- Use.scala
package p
import p.Host._
object Use { def f = Tax(1) }
-- Use2.scala
package p
object Use2 { def g = Host.Tax(1) }
-- q/Use3.scala
package q
import p.Host._
import p._
object Use3 { def h = Tax(1) }
",
    &[
      ("f", &["Host.scala::p::Host::Tax"]),
      ("g", &["Host.scala::p::Host::Tax"]),
      ("h", &["Tax.scala::p::Tax"]),
    ],
  );
  check(
    "
-- A.scala
package p
case class Tax(x: Int)
trait Base { protected case class Tax(x: Int) }
trait A { self: Base => def f = Tax(1) }
",
    &[("f", &["A.scala::p::Base::Tax"])],
  );
  check(
    "
-- q/Tax.scala
package q
case class Tax(x: Int)
-- q/A.scala
package q
import q.A._
object A { private case class Tax(private[q] val x: Int) }
object B { def f = Tax(1) }
",
    &[("f", &["?q/Tax.scala::q::Tax"])],
  );
}

#[test]
fn a_rust_name_is_its_module_s() {
  // An inline module sees the file's names only through `use super::`.
  check(
    "
-- src/a.rs
pub struct Tax(pub u8);
-- src/lib.rs
pub mod a;
pub struct Tax(pub i32);
pub struct Ok(pub i32);
pub struct Other(pub i32);
pub enum Kind { Tax(i32) }
mod g { use crate::a::*; pub fn from_glob() { Tax(1); } }
mod p { pub fn from_prelude() -> Result<i32, ()> { Ok(1) } }
mod e { use super::Kind::*; pub fn from_enum() { Tax(1); } }
mod r { use super::Other as Tax; pub fn from_rename() { Tax(1); } }
mod s { use super::*; pub fn from_super() { Tax(1); } }
mod n { use super::Tax; pub fn from_name() { Tax(1); } }
mod d { struct Own(u8); pub fn from_own() { Own(1); } }
mod i { pub mod j { use super::super::*; pub fn two_up() { Tax(1); } } }
",
    &[
      ("from_glob", &["-"]),
      ("from_prelude", &["-"]),
      ("from_enum", &["-"]),
      ("from_rename", &["-"]),
      ("from_super", &["src/lib.rs::Tax"]),
      ("from_name", &["src/lib.rs::Tax"]),
      ("from_own", &["src/lib.rs::d::Own"]),
      ("two_up", &["-"]),
    ],
  );
  // Nor does the file see what an inline module brings in.
  check(
    "
-- src/lib.rs
mod a;
mod mock;
mod re;
mod m;
mod n;
-- src/a.rs
pub struct Tax(pub u8);
-- src/mock.rs
pub struct Tax(pub u8);
-- src/m.rs
use crate::a::*;
pub fn f() { let _ = Tax(1); }
#[cfg(test)]
mod tests {
    use crate::mock::Tax;
}
-- src/re.rs
pub use crate::a::*;
#[cfg(test)]
mod tests {
    use crate::mock::Tax;
}
-- src/n.rs
pub fn g() { let _ = crate::re::Tax(1); }
",
    &[("f", &["src/a.rs::Tax"]), ("g", &["src/a.rs::Tax"])],
  );
  // `Self` in an `impl` of a type of another file.
  check(
    "
-- src/lib.rs
mod model;
mod conv;
mod c;
-- src/model.rs
pub struct Config { pub a: u8 }
pub struct Gen<T>(pub T);
-- src/conv.rs
struct Config { b: u8 }
impl From<u8> for crate::model::Config {
    fn from(a: u8) -> Self { Self { a } }
}
-- src/c.rs
use crate::model::{Config, Gen};
pub fn Config(x: u8) -> u8 { x }
impl Config { pub fn make() -> Self { Self { a: 1 } } }
impl<T> Gen<T> { pub fn gen(t: T) -> Self { Self(t) } }
",
    &[
      ("from", &["-"]),
      ("make", &["src/model.rs::Config"]),
      ("gen", &["src/model.rs::Gen"]),
    ],
  );
  check(
    "
-- src/lib.rs
pub mod a;
pub mod b;
pub mod c;
pub use a::Low as High;
-- src/a.rs
pub struct Low(pub i32);
pub struct High(pub i32);
-- src/b.rs
use crate::High;
pub fn make() { High(1); crate::High(2); }
-- src/c.rs
use crate::*;
pub fn glob() { High(1); }
",
    &[("make", &["-", "src/a.rs::Low"]), ("glob", &["-"])],
  );
  check(
    "
-- src/a.rs
pub struct Tax(pub u8);
-- src/lib.rs
pub mod a;
pub struct Tax(pub i32);
mod c { use crate::a::Tax; pub const C: Tax = Tax(1); }
pub const D: i32 = { struct Tax(i32); Tax(1).0 };
pub const E: Tax = Tax(1);
",
    &[("C", &["-"]), ("D", &["-"]), ("E", &["src/lib.rs::Tax"])],
  );
  // A literal builds any struct, a call a tuple struct, a macro none.
  check(
    "
-- src/lib.rs
pub mod a;
pub mod b;
pub use a::Conf;
-- src/a.rs
pub struct Conf { pub x: i32 }
pub enum E { Conf(i32) }
pub struct Empty();
pub fn empty() -> Empty { Empty() }
-- src/b.rs
use crate::Conf;
pub fn call() { Conf(1); crate::Conf(2); }
pub fn lit() { Conf { x: 1 }; }
pub fn mac() { Conf!(); }
",
    &[
      ("call", &["-", "-"]),
      ("lit", &["src/a.rs::Conf"]),
      ("mac", &["-"]),
      ("empty", &["src/a.rs::Empty"]),
    ],
  );
  check(
    "
-- src/lib.rs
pub mod other;
pub mod real;
pub mod a;
pub mod b;
-- src/other.rs
pub struct Tax(pub i32);
-- src/real.rs
pub fn Tax(x: i32) -> i32 { x }
-- src/a.rs
use crate::other::Tax;
-- src/b.rs
use crate::a::*;
use crate::real::*;
pub fn make() { Tax(1); }
",
    &[("make", &["src/real.rs::Tax"])],
  );
  check(
    "
-- src/lib.rs
pub mod other;
pub mod mid;
pub mod a;
pub mod b;
-- src/other.rs
pub struct Tax(pub i32);
-- src/mid.rs
pub use crate::other::*;
pub fn Tax(x: i32) -> i32 { x }
-- src/a.rs
pub use crate::mid::*;
-- src/b.rs
use crate::a::Tax;
pub fn make() -> i32 { Tax(1) }
pub fn qual() -> i32 { crate::a::Tax(1) }
",
    &[
      ("make", &["src/mid.rs::Tax"]),
      ("qual", &["?src/mid.rs::Tax"]),
    ],
  );
  check(
    "
-- src/other.rs
pub struct Conf { pub x: i32 }
-- src/a.rs
pub struct Config { pub y: i32 }
-- src/lib.rs
pub mod other;
pub mod a;
pub struct Tax(pub i32);
pub struct Conf { pub x: i32 }
pub struct Config { pub x: i32 }
pub fn real(x: i32) -> i32 { x }
mod outer {
    pub struct Tax(pub u8);
    pub mod inner { use super::super::Tax; pub fn past() -> crate::Tax { Tax(1) } }
    pub mod near { use super::Tax; pub fn next() -> super::Tax { Tax(1) } }
}
pub mod c { pub const Tax: fn(i32) -> i32 = crate::real; pub fn by_const() -> i32 { Tax(1) } }
pub mod b { pub struct Tax { pub x: i32 } pub const Tax: fn(i32) -> i32 = crate::real; pub fn by_braced() -> i32 { Tax(1) } }
pub mod t { pub type Conf = crate::other::Conf; pub fn by_alias() -> crate::other::Conf { Conf { x: 1 } } }
pub mod inner2 {
    use super::*;
    use crate::a::Config;
    impl Config { pub fn made() -> Self { Self { y: 1 } } }
}
pub mod impl_ops { pub struct Own(pub i32); impl Own { pub fn own() -> Self { Self(1) } } }
pub struct Empty( );
pub struct Bound() where i32: Copy;
pub fn empties() { Empty(); Bound(); }
",
    &[("past", &["-"]), ("next", &["src/lib.rs::outer::Tax"]), ("by_const", &["-"]), ("by_braced", &["-"]), ("by_alias", &["-"]), ("made", &["-"]), ("own", &["src/lib.rs::impl_ops::Own"]), ("empties", &["src/lib.rs::Bound", "src/lib.rs::Empty"])],
  );
  // No function builds a literal.
  check(
    "
-- src/lib.rs
pub mod model;
pub mod c;
pub mod d;
-- src/model.rs
pub struct Config { pub a: u8 }
-- src/c.rs
use crate::model::*;
pub fn Config(x: u8) -> u8 { x }
impl Config { pub fn make() -> Self { Self { a: 1 } } }
-- src/d.rs
pub fn open() { Config { a: 1 }; }
",
    &[("make", &["src/model.rs::Config"]), ("open", &["-"])],
  );
  check(
    "
-- src/lib.rs
pub mod a;
pub mod m;
pub mod b;
-- src/a.rs
pub fn Conf(x: i32) -> i32 { x }
-- src/m.rs
pub struct Conf { pub x: i32 }
-- src/b.rs
use crate::a::Conf;
use crate::m::*;
pub fn lit() { Conf { x: 1 }; }
pub fn call() { Conf(1); }
",
    &[("lit", &["-"]), ("call", &["src/a.rs::Conf"])],
  );
  check(
    "
-- src/lib.rs
pub mod a;
pub mod b;
pub struct Tax(pub i32);
pub fn by_fn() { fn Tax(x: i32) -> i32 { x } Tax(1); }
pub fn by_const() { const Tax: fn(i32) -> i32 = real; Tax(1); }
pub fn real(x: i32) -> i32 { x }
pub fn kept() { fn other() {} Tax(1); }
-- src/a.rs
use crate::Tax;
pub fn by_use() -> Tax { Tax(1) }
-- src/b.rs
use crate::Tax;
pub mod inner {
    use crate::Tax;
    pub fn same_use() -> Tax { Tax(1) }
}
pub mod other {
    pub struct Tax(pub u8);
    pub fn nearer() -> Tax { Tax(1) }
}
",
    &[
      // A call of the function in the body, which the graph does not hold.
      ("by_fn", &[]),
      ("by_const", &["-"]),
      ("kept", &["src/lib.rs::Tax"]),
      ("by_use", &["src/lib.rs::Tax"]),
      ("same_use", &["src/lib.rs::Tax"]),
      ("nearer", &["src/b.rs::other::Tax"]),
    ],
  );
  check(
    "
-- src/lib.rs
pub mod other;
pub mod mid;
pub mod a;
pub mod b;
pub mod m;
pub struct Rate(pub i32);
-- src/other.rs
pub struct Tax(pub i32);
pub struct Fee(pub i32);
pub struct Conf { pub x: i32 }
pub struct Size { pub x: i32 }
-- src/mid.rs
pub fn real(x: i32) -> i32 { x }
pub use crate::other::*;
pub const Size: i32 = 1;
pub const Tax: fn(i32) -> i32 = real;
pub static Fee: fn(i32) -> i32 = real;
pub type Conf = crate::m::Conf;
-- src/a.rs
pub use crate::mid::*;
-- src/b.rs
use crate::a::{Conf, Fee, Size, Tax};
pub fn literal() { Size { x: 1 }; }
pub fn by_const() { Tax(1); crate::a::Tax(1); }
pub fn by_static() { Fee(1); }
pub fn by_alias() { Conf { y: 1 }; }
-- src/m.rs
use crate::Rate;
pub struct Conf { pub y: i32 }
pub fn own() { self::Rate(1); }
pub mod inner { pub struct Rate(pub u8); pub fn inline() { self::Rate(1); } }
",
    &[
      ("by_const", &["-", "-"]),
      ("by_static", &["-"]),
      ("by_alias", &["-"]),
      ("literal", &["src/other.rs::Size"]),
      ("own", &["src/lib.rs::Rate"]),
      ("inline", &["src/m.rs::inner::Rate"]),
    ],
  );
  check(
    "
-- src/lib.rs
pub struct Empty();
impl Empty { pub fn helper(&self) {} }
pub fn make() -> Empty { Empty() }
",
    &[("make", &["src/lib.rs::Empty"])],
  );
  // `Tax(n)` in a pattern binds `n`, and no `Tax`.
  check(
    "
-- src/lib.rs
pub mod a;
pub struct Tax(pub i32);
pub struct Conf { pub x: i32 }
pub fn arm(r: Result<i32, Tax>) -> Tax { match r { Err(Tax(n)) => Tax(n + 1), Ok(_) => Tax(0) } }
pub fn cond(t: Option<Tax>) -> i32 { if let Some(Tax(n)) = t { Tax(n).0 } else { 0 } }
pub fn lambda() -> fn(Tax) -> Tax { |Tax(n)| Tax(n + 1) }
pub fn in_macro() -> Vec<Tax> { vec![{ let n = 1; Tax(n) }] }
pub fn literal() -> Vec<Conf> { vec![{ let x = 1; Conf { x } }] }
-- src/a.rs
use crate::Tax;
pub fn far(t: Tax) -> Tax { let Tax(n) = t; Tax(n) }
",
    &[
      ("arm", &["src/lib.rs::Tax", "src/lib.rs::Tax"]),
      ("cond", &["src/lib.rs::Tax"]),
      ("lambda", &["src/lib.rs::Tax"]),
      ("in_macro", &["src/lib.rs::Tax", "-"]),
      ("literal", &["src/lib.rs::Conf", "-"]),
      ("far", &["src/lib.rs::Tax"]),
    ],
  );
  // So `Some(1)` is the prelude's.
  check(
    "
-- src/lib.rs
pub mod a;
pub mod b;
pub mod c;
-- src/a.rs
pub struct Some { pub x: i32 }
pub fn lit() { Some { x: 1 }; }
-- src/b.rs
use crate::a::Some;
pub fn prelude() -> Option<i32> { Some(1) }
pub fn named() { Some { x: 1 }; }
-- src/c.rs
pub struct Tax(pub i32);
pub mod low {
    pub use super::*;
    pub struct Tax { pub x: i32 }
}
pub fn path() { low::Tax(1); }
",
    &[
      ("prelude", &["-"]),
      ("named", &["src/a.rs::Some"]),
      ("path", &["-"]),
    ],
  );
  check(
    "
-- src/lib.rs
pub mod a;
pub mod b;
pub mod c;
-- src/a.rs
pub struct Some(pub i32);
pub struct Tax(pub i32);
-- src/b.rs
use crate::a::{Some, Tax};
pub fn own() { Tax(1); self::Tax(2); }
pub fn by_star() { use low::*; Tax(1); }
pub fn by_item() { struct Tax(i32); Tax(1); self::Tax(2); }
pub mod low {
    use crate::c::*;
    pub struct Tax(pub u8);
    pub fn prelude() -> Option<i32> { Some(1) }
}
-- src/c.rs
pub struct Duty(pub i32);
pub mod low {
    use crate::*;
    pub fn by_self() { self::Duty(1); }
}
",
    &[
      ("own", &["src/a.rs::Tax", "src/a.rs::Tax"]),
      ("by_star", &["-"]),
      ("by_item", &["-", "src/a.rs::Tax"]),
      ("prelude", &["-"]),
      ("by_self", &["-"]),
    ],
  );
  // Two that lead to each other too.
  check(
    "
-- src/lib.rs
pub mod model;
pub mod one;
pub mod two;
pub mod ring;
pub mod c;
-- src/model.rs
pub struct Tax(pub i32);
-- src/one.rs
pub use crate::model::*;
-- src/two.rs
pub use crate::model::*;
pub use crate::ring::*;
-- src/ring.rs
pub use crate::two::*;
pub struct Fee(pub i32);
-- src/c.rs
use crate::one::*;
use crate::two::*;
pub fn twice() { Tax(1); }
pub fn ring() { Fee(1); }
",
    &[
      ("twice", &["src/model.rs::Tax"]),
      ("ring", &["src/ring.rs::Fee"]),
    ],
  );
  // `Fee(1)` is a variant, which the graph does not know.
  check(
    "
-- src/lib.rs
pub mod a;
pub mod b;
pub mod c;
pub mod d;
-- src/a.rs
pub struct Conf { pub x: i32 }
pub struct Tax(pub i32);
pub enum Color { Red, Green }
pub enum Token { Fee(i32) }
-- src/b.rs
use crate::a::{Color, Conf, Tax};
pub fn f(c: Color) -> (Conf, Tax) {
    use Color::*;
    let v = match c { Red => Conf { x: 1 }, Green => Conf { x: 2 } };
    (v, Tax(1))
}
-- src/c.rs
pub struct Fee(pub i32);
pub struct Own { pub x: i32 }
pub fn variant() -> Own { use crate::a::Token::*; Fee(1); Own { x: 1 } }
pub fn beside_fn() -> Own { fn Own() {} Own { x: 1 } }
-- src/d.rs
pub enum Kind { Conf { x: i32 }, Fee(i32) }
pub struct Conf { pub x: i32 }
pub struct Fee(pub i32);
pub struct Own { pub x: i32 }
pub fn of_this_file() -> Own { use Kind::*; Conf { x: 1 }; Fee(1); Own { x: 1 } }
",
    &[
      ("f", &["src/a.rs::Conf", "src/a.rs::Conf", "src/a.rs::Tax"]),
      ("variant", &["-", "-"]),
      ("of_this_file", &["-", "-", "-"]),
      ("beside_fn", &["src/c.rs::Own"]),
    ],
  );
  check(
    "
-- src/lib.rs
pub mod a;
pub mod b;
pub mod m;
pub use a::Tax;
pub fn real(x: i32) -> i32 { x }
-- src/a.rs
pub struct Tax(pub i32);
-- src/b.rs
pub struct Tax(pub u8);
-- src/m.rs
use crate::Tax;
pub fn f0() -> Tax { self::Tax(1) }
pub mod inner1 {
    use crate::b::Tax;
    pub fn f1() -> Tax { self::Tax(1) }
}
pub mod inner2 {
    pub const Tax: fn(i32) -> i32 = crate::real;
    pub fn f2() -> i32 { self::Tax(1) }
}
",
    &[("f0", &["src/a.rs::Tax"]), ("f1", &["-"]), ("f2", &["-"])],
  );
  check(
    "
-- src/lib.rs
pub mod o;
pub mod mid;
pub mod b;
pub fn real(x: i32) -> i32 { x }
-- src/o.rs
pub struct ID(pub i32);
pub struct URL(pub i32);
pub struct OK(pub i32);
-- src/mid.rs
pub use crate::o::*;
pub const ID: fn(i32) -> i32 = crate::real;
pub type URL = crate::o::OK;
-- src/b.rs
use crate::mid::*;
pub fn by_const() -> i32 { ID(1) }
pub fn by_alias() { URL { 0: 1 }; }
pub fn plain() { OK(1); }
",
    &[
      ("by_const", &["-"]),
      ("by_alias", &["-"]),
      ("plain", &["src/o.rs::OK"]),
    ],
  );
  check(
    "
-- src/lib.rs
pub mod o;
pub mod mid;
pub mod b;
pub fn real(x: i32) -> i32 { x }
-- src/o.rs
pub struct tax(pub i32);
-- src/mid.rs
pub use crate::o::*;
pub const tax: fn(i32) -> i32 = crate::real;
-- src/b.rs
use crate::mid::tax;
pub fn f() -> i32 { tax(1) }
",
    &[("f", &["-"])],
  );
  check(
    "
-- src/a.rs
pub enum Kind { Fee(i32) }
-- src/lib.rs
pub mod a;
pub enum Kind { A(i32) }
pub struct Fee(pub i32);
pub fn local() { enum Kind { Fee(i32) } use Kind::*; let _ = Fee(1); }
pub mod inner {
    pub enum Kind { Fee(i32) }
    pub struct Fee(pub i32);
    pub fn of_inner() { use Kind::*; let _ = Fee(1); }
}
pub mod inner2 {
    use crate::a::Kind;
    pub struct Fee(pub i32);
    pub fn imported() { use Kind::*; let _ = Fee(1); }
}
",
    &[
      ("local", &["-"]),
      ("of_inner", &["-"]),
      ("imported", &["-"]),
    ],
  );
  check(
    "
-- src/lib.rs
pub mod o1;
pub mod o2;
pub mod m1;
pub mod m2;
pub mod b;
pub fn real(x: i32) -> i32 { x }
-- src/o1.rs
pub struct Tax(pub i32);
pub struct Conf { pub x: i32 }
-- src/o2.rs
pub struct Tax { pub y: i32 }
pub struct Conf { pub y: i32 }
-- src/m1.rs
pub use crate::o1::*;
pub const Tax: fn(i32) -> i32 = crate::real;
pub type Tax = crate::o2::Tax;
-- src/m2.rs
pub use crate::o1::*;
pub type Conf = crate::o2::Conf;
pub const Conf: fn(i32) -> i32 = crate::real;
-- src/b.rs
use crate::m1::Tax;
use crate::m2::Conf;
pub fn by_const() -> i32 { Tax(1) }
pub fn by_alias() -> Conf { Conf { y: 1 } }
",
    &[("by_const", &["-"]), ("by_alias", &["-"])],
  );
}

#[test]
fn a_python_name_is_its_last_binding() {
  check(
    "
-- forms.py
class Tax:
    pass
-- other.py
def Tax():
    return 1
-- app.py
from forms import *
from other import *
def run():
    return Tax()
",
    &[("run", &["other.py::Tax"])],
  );
  check(
    "
-- forms.py
class Tax:
    pass
-- other.py
from vendor import *
-- app.py
from forms import *
from other import *
def run():
    return Tax()
",
    &[("run", &["-"])],
  );
  // A bare import and an assignment.
  check(
    "
-- pkg/low.py
class Tax:
    pass
-- pkg/__init__.py
from .low import *
import vendor as Tax
-- two/low.py
class Tax:
    pass
-- two/__init__.py
from .low import *
Tax = lambda: 1
-- a.py
from pkg import Tax
def run():
    return Tax()
-- b.py
import two
def go():
    return two.Tax()
",
    &[("run", &["-"]), ("go", &["-"])],
  );
  check(
    "
-- a.py
from b import Tax
-- b.py
from a import Tax
-- c.py
from a import Tax
def run():
    return Tax()
",
    &[("run", &["-"])],
  );
  check(
    "
-- m.py
def cls():
    return 42
class Tax:
    def run(self):
        return cls()
    @classmethod
    def free(
        # the class
        cls,
    ):
        return cls(0)
    def __new__(cls):
        return cls(1)
",
    &[
      ("Tax.run", &["m.py::cls"]),
      ("Tax.free", &["m.py::Tax"]),
      ("Tax.__new__", &["m.py::Tax"]),
    ],
  );
  // Here `cls` is a class that the metaclass made.
  check(
    "
-- meta.py
class Meta(type):
    def make(cls, v):
        return cls(v)
",
    &[("make", &["-"])],
  );
  // A star import brings in what `__all__` lists, else every public name.
  check(
    "
-- a.py
__all__ = []
class Tax:
    pass
-- b.py
class Tax:
    pass
-- main.py
from b import *
from a import *
def run():
    return Tax()
-- c.py
__all__ = ['Tax']
class Tax:
    pass
-- d.py
from b import *
from c import *
def go():
    return Tax()
-- e.py
__all__ = [] + ['Tax']
class Tax:
    pass
-- f.py
from e import *
def far():
    return Tax()
-- g.py
class _Low:
    pass
-- h.py
from g import *
def low():
    return _Low()
",
    &[
      ("main.py:run", &["b.py::Tax"]),
      ("go", &["c.py::Tax"]),
      ("far", &["e.py::Tax"]),
      ("low", &["-"]),
    ],
  );
  check(
    "
-- models.py
class Tax:
    pass
def make():
    return 1
-- app.py
from models import Tax, make
def given(Tax):
    return Tax(2)
def plain():
    return Tax(2)
",
    &[("given", &["-"]), ("plain", &["models.py::Tax"])],
  );
  check(
    "
-- pkg/low.py
class Tax:
    pass
-- pkg/__init__.py
from .low import Tax
Tax = lambda: 1
-- a.py
from pkg import Tax
def run():
    return Tax()
-- b.py
import pkg
def go():
    return pkg.Tax()
-- c.py
from pkg import *
def star():
    return Tax()
-- low.py
class Tax:
    pass
-- two/__init__.py
import vendor as Tax
from low import Tax
-- d.py
from two import Tax
def last():
    return Tax()
-- own.py
class Tax:
    pass
from low import Tax
def below():
    return Tax()
-- above.py
from low import Tax
class Tax:
    pass
def own():
    return Tax()
-- mod.py
from low import *
Tax = make()
-- e.py
from mod import Tax
def assigned():
    return Tax()
",
    &[
      ("run", &["-"]),
      ("go", &["-"]),
      ("star", &["-"]),
      ("last", &["low.py::Tax"]),
      ("below", &["low.py::Tax"]),
      ("own", &["above.py::Tax"]),
      ("assigned", &["-"]),
    ],
  );
  check(
    "
-- fast.py
class Tax:
    pass
-- slow.py
x = 1
-- m.py
class Tax:
    pass
from fast import *
def starred():
    return Tax()
-- n.py
class Tax:
    pass
from slow import *
def kept():
    return Tax()
",
    &[("starred", &["fast.py::Tax"]), ("kept", &["n.py::Tax"])],
  );
  // Words in a comment are no list, and `+=` may add what it does not say.
  check(
    r#"
-- a.py
# only Foo is in __all__
"""see __all__"""
__all__ = ["Foo"]
Foo = 1
class Tax:
    pass
-- b.py
class Tax:
    pass
-- app.py
from b import *
from a import *
def run():
    return Tax()
-- c.py
__all__ = ["Foo"]
__all__ += ["Bar"]
class Tax:
    pass
-- d.py
from c import *
def open_list():
    return Tax()
-- e.py
__all__ = ["Tax"]
__all__ += ["Bar"]
class Tax:
    pass
-- f.py
from e import *
def listed():
    return Tax()
"#,
    &[
      ("run", &["b.py::Tax"]),
      ("open_list", &["-"]),
      ("listed", &["e.py::Tax"]),
    ],
  );
  // `wrap(Tax)` is still about the class, and `except` stands in for the
  // import.
  check(
    "
-- low.py
class Tax:
    pass
-- own.py
class Tax:
    pass
Tax = make()
def own():
    return Tax()
-- wrapped.py
class Tax:
    pass
Tax = wrap(Tax)
def wrapped():
    return Tax()
-- imported.py
from low import Tax
Tax = make()
def imported():
    return Tax()
-- fallback.py
from low import Tax
try:
    import fast
except ImportError:
    Tax = None
def fallback():
    return Tax()
-- checked.py
from low import Tax
if slow:
    class Tax:
        pass
def checked():
    return Tax()
",
    &[
      ("own", &["-"]),
      ("wrapped", &["wrapped.py::Tax"]),
      ("imported", &["-"]),
      ("fallback", &["low.py::Tax"]),
      ("checked", &["-"]),
    ],
  );
  check(
    "
-- low.py
class Tax:
    pass
-- late.py
class Tax:
    pass
Tax = make()
-- a.py
from late import Tax
def by_name():
    return Tax()
-- b.py
from late import *
def by_star():
    return Tax()
-- made.py
Tax = make()
-- c.py
from low import *
from made import *
def two_stars():
    return Tax()
-- d.py
from low import Tax
from own import *
def star_below():
    return Tax()
-- own.py
class Tax:
    pass
",
    &[
      ("by_name", &["-"]),
      ("by_star", &["-"]),
      ("two_stars", &["-"]),
      ("star_below", &["own.py::Tax"]),
    ],
  );
  check(
    "
-- Tax.py
class Tax:
    pass
-- pkg/__init__.py
-- pkg/Tax.py
class Tax:
    pass
-- a.py
import Tax
def by_module():
    return Tax()
-- b.py
from pkg import Tax
def by_package():
    return Tax()
-- c.py
import pkg.Tax as Tax
def by_alias():
    return Tax()
-- d.py
from low import Tax
class Host:
    def own(self):
        return self.Tax()
-- low.py
class Tax:
    pass
",
    &[
      ("by_module", &["-"]),
      ("by_package", &["-"]),
      ("by_alias", &["-"]),
      ("own", &["-"]),
    ],
  );
  check(
    "
-- b.py
class Tax:
    pass
-- m2.py
class Tax:
    pass
import b
Tax = b.Tax
def attribute():
    return Tax()
-- m3.py
class Tax:
    pass
Tax = make(Tax=1)
def keyword():
    return Tax()
-- low.py
class URL:
    pass
-- made.py
URL = make()
-- app.py
from low import *
from made import *
def capitals():
    return URL()
",
    &[
      ("attribute", &["-"]),
      ("keyword", &["-"]),
      ("capitals", &["-"]),
    ],
  );
  check(
    "
-- util.py
def persist(v): return v
def other(): pass
-- m.py
from util import other
Session = sessionmaker()
def f():
    return Session.persist(1)
-- s.py
from util import *
registry = make()
def g():
    return registry.persist(1)
",
    &[("f", &["-"]), ("g", &["-"])],
  );
  // A name that only a condition changes.
  check(
    "
-- a.py
def real(): return 1
def helper(): return 1
-- b.py
def helper(): return 2
-- m.py
import os
from a import real as helper
if os.environ.get('X'):
    helper = None
def f():
    return helper()
-- n.py
import os
from a import helper
if os.environ.get('X'):
    helper = None
def g():
    return helper()
",
    &[("f", &["a.py::real"]), ("g", &["a.py::helper"])],
  );
  check(
    "
-- late.py
class Tax:
    pass
Tax = make()
-- low.py
class Tax:
    pass
-- mid.py
def Tax():
    return 1
from low import Tax
-- fn.py
class Tax:
    pass
def Tax():
    return 1
-- a.py
import late
def overwritten():
    return late.Tax()
-- b.py
import mid
def imported_below():
    return mid.Tax()
-- c.py
from mid import Tax
def by_name():
    return Tax()
-- d.py
import fn
def a_function():
    return fn.Tax()
-- e.py
from fn import Tax
def function_by_name():
    return Tax()
",
    &[
      ("overwritten", &["-"]),
      ("imported_below", &["low.py::Tax"]),
      ("by_name", &["low.py::Tax"]),
      ("a_function", &["fn.py::Tax"]),
      ("function_by_name", &["fn.py::Tax"]),
    ],
  );
  // What `__all__` lists is not sure then. Reading it changes nothing.
  check(
    "
-- b.py
class Tax:
    pass
-- low.py
__all__ = ['Foo']
Foo = 1
-- a1.py
__all__ = ['Tax' + 'es']
Taxes = 1
class Tax:
    pass
-- a2.py
__all__ = ['Tax']
if x:
    __all__ = ['Other']
class Tax:
    pass
-- a3.py
__all__ = ['Tax']
__all__.remove('Tax')
class Tax:
    pass
-- a4.py
if x:
    __all__ = ['Foo']
class Tax:
    pass
-- a5.py
from low import __all__
class Tax:
    pass
-- a6.py
__all__ = ['Tax']
class Tax:
    pass
def __dir__():
    return __all__
-- app1.py
from b import *
from a1 import *
def joined():
    return Tax()
-- app2.py
from b import *
from a2 import *
def branch():
    return Tax()
-- app3.py
from b import *
from a3 import *
def removed():
    return Tax()
-- app4.py
from b import *
from a4 import *
def only_branch():
    return Tax()
-- app5.py
from b import *
from a5 import *
def imported():
    return Tax()
-- app6.py
from b import *
from a6 import *
def read():
    return Tax()
",
    &[
      ("joined", &["-"]),
      ("branch", &["-"]),
      ("removed", &["-"]),
      ("only_branch", &["-"]),
      ("imported", &["-"]),
      ("read", &["a6.py::Tax"]),
    ],
  );
  check(
    "
-- b.py
class Tax:
    pass
-- low.py
__all__ = ['Tax']
class Tax:
    pass
-- a1.py
import low
from low import *
__all__ = ['Foo']
__all__ += low.__all__
Foo = 1
-- a2.py
__all__ = ['Foo']
__all__.extend(names())
Foo = 1
class Tax:
    pass
-- a3.py
__all__ = ['Tax']
__all__ *= 0
class Tax:
    pass
-- a4.py
from low import __all__ as low_all
__all__ = ['Foo']
__all__ += low_all
__all__.remove('Tax')
Foo = 1
class Tax:
    pass
-- a5.py
__all__ = ['Foo']
__all__.extend(['Tax'])
__all__.append('Bar')
Foo = Bar = 1
class Tax:
    pass
-- u1.py
from b import *
from a1 import *
def f1():
    return Tax()
-- u2.py
from b import *
from a2 import *
def f2():
    return Tax()
-- u3.py
from b import *
from a3 import *
def f3():
    return Tax()
-- u4.py
from b import *
from a4 import *
def f4():
    return Tax()
-- u5.py
from b import *
from a5 import *
def f5():
    return Tax()
",
    &[
      ("f1", &["-"]),
      ("f2", &["-"]),
      ("f3", &["-"]),
      ("f4", &["-"]),
      ("f5", &["a5.py::Tax"]),
    ],
  );
  check(
    "
-- b.py
class Tax:
    pass
-- d.py
class Tax:
    pass
-- re.py
from d import Tax
del Tax
-- app.py
from b import *
from re import *
def dropped():
    return Tax()
-- low.py
class tax:
    pass
-- made.py
tax = make()
-- small.py
from low import *
from made import *
def lower():
    return tax()
",
    &[("dropped", &["-"]), ("lower", &["-"])],
  );
  // A submodule is found again after a `del`.
  check(
    "
-- pkg/__init__.py
from .sub import other
del sub
-- pkg/sub.py
def helper():
    return 1
def other():
    return 2
-- extra.py
def helper():
    return 3
-- app.py
from pkg import sub
import extra
def f():
    return sub.helper()
-- d.py
class Tax:
    pass
-- b.py
class Tax:
    pass
-- re1.py
from d import Tax
x = 1
del x, Tax
-- two.py
from b import *
from re1 import *
def two():
    return Tax()
",
    &[("app.py:f", &["pkg/sub.py::helper"]), ("two", &["-"])],
  );
  check(
    "
-- low.py
import sys
__all__ = ['Tax']
if sys.platform != 'nt':
    __all__ += ['Fee']
class Tax:
    pass
-- app.py
from low import *
def go():
    return Tax()
",
    &[("go", &["low.py::Tax"])],
  );
  check(
    "
-- b.py
class Tax:
    pass
-- name.py
name = 'Tax'
__all__ = [f'{name}']
class Tax:
    pass
-- chain.py
x = __all__ = ['other']
other = 1
class Tax:
    pass
-- raw.py
__all__ = [r'Tax']
class Tax:
    pass
-- f1.py
from b import *
from name import *
def by_name():
    return Tax()
-- f2.py
from b import *
from chain import *
def by_chain():
    return Tax()
-- f3.py
from b import *
from raw import *
def by_raw():
    return Tax()
",
    &[
      ("by_name", &["-"]),
      ("by_chain", &["-"]),
      ("by_raw", &["-"]),
    ],
  );
  check(
    "
-- util.py
def helper():
    return 1
-- m.py
from util import *
class Host:
    class Inner:
        @classmethod
        def make(cls):
            return cls()
",
    &[("make", &["m.py::Host::Inner"])],
  );
  // `Parent` may still be `Base`, so `Child.work` may be the one.
  check(
    "
-- base.py
class Base:
    def work(self):
        return 1
-- reexp.py
from base import Base as Parent
-- child.py
from reexp import *
if False:
    Parent = object
class Child(Parent):
    def work(self):
        return 2
-- app.py
from base import Base
from child import Child
def go(x: Base):
    return x.work()
",
    &[("go", &["-"])],
  );
}
