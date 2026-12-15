//! A Ruby visibility keyword in front of a definition sets that method's
//! visibility: `private def helper` works because `def` returns the method's
//! name, and rubocop's default style allows it. The method was a `call`'s
//! argument, so it was missing from `map`, `show` and the call graph (#253).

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
    "lib/a.rb",
    "class A\n  def run\n    helper()\n    guarded()\n  end\n\n\
     \x20 private def helper\n    1\n  end\n\n\
     \x20 protected def guarded\n    2\n  end\n\n\
     \x20 private\n\n\
     \x20 attr_reader :hidden_attr\n\n\
     \x20 attr_accessor :mixed\n  public :mixed\n\n\
     \x20 public def opened\n    3\n  end\n\n\
     \x20 def hidden\n    4\n  end\n\n\
     \x20 def named\n    5\n  end\n  public :named\n\n\
     \x20 def self.factory\n    6\n  end\n  private_class_method :factory\n\n\
     \x20 def self.catalog\n    9\n  end\n\n\
     \x20 private_class_method def self.build\n    7\n  end\n\n\
     \x20 class << self\n    private def secret\n      8\n    end\n\n\
     \x20   def selfish\n      11\n    end\n    private :selfish\n  end\n\n\
     \x20 public\n\n  class Inner\n  end\n\n\
     \x20 def Inner\n    10\n  end\n  private :Inner\n\n\
     \x20 attr_reader :solo_attr\n  private :solo_attr\n\n\
     \x20 attr_reader :token\n  def self.token\n    12\n  end\n  private_class_method :token\n\n\
     \x20 private def self.loud\n    13\n  end\n\n\
     \x20 private attr_reader :inline_attr\n\n\
     \x20 attr_writer :pen\n  private :pen=\n\n\
     \x20 attr_accessor :both\n  private :both\n\n\
     \x20 attr_accessor :pair\n  private :pair, :pair=\n\n\
     \x20 def twin\n    14\n  end\n  private def self.twin\n    15\n  end\n\n\
     \x20 attr_reader 'quoted'\n  private :quoted\n\n\
     \x20 attr_reader :spelled\n  private 'spelled'\n\n\
     \x20 attr_reader :symbolic\n  private :\"symbolic\"\n\n\
     \x20 def self.later\n    16\n  end\n  def self.kept\n    19\n  end\n\
     \x20 class << self\n    private :later\n    def self.kept\n      20\n    end\n    private_class_method :kept\n  end\n\n\
     \x20 attr_reader(\"paren\")\n  private :paren\n\n\
     \x20 def self.pair_up\n    17\n  end\n\n  private\n\n\
     \x20 private_class_method def pair_up\n    18\n  end\n\n\
     \x20 protected()\n\n  def sheltered\n    21\n  end\nend\n\n\
     module Util\n  module_function def slug(text)\n    text\n  end\n  private :slug\n\n\
     \x20 module_function\n\n  def pad(text)\n    text\n  end\n\n  attr_reader :config\n\n\
     \x20 private\n\n  def normalize(text)\n    text\n  end\nend\n",
  );
  r.write(
    "lib/m.rb",
    "module M\n  module_function\n\n  private def copied\n  end\n\n\
     \x20 protected def shielded\n  end\n\n  public def opened\n  end\n\n\
     \x20 private_class_method def gone\n  end\n\n  def hidden\n  end\n  private_class_method :hidden\n\n\
     \x20 public\n\n  def first\n  end\n\n  def second\n  end\n  private(:first, # why\n    :second)\n\n\
     \x20 private(# why\n    def third\n    end)\n\n  attr_reader :fifth, # why, naïve\n    :sixth\n  private :fifth, :sixth\n\n\
     \x20 attr_accessor(\n    :seventh, # why\n    :eighth # not\n  )\n  private :seventh, :seventh=, :eighth, :eighth=\n\n\
     \x20 protected(# why\n  )\n\n  def fourth\n  end\nend\n",
  );
  r
}

#[test]
fn a_definition_after_a_visibility_keyword_is_outlined_and_called() {
  let r = repo();
  let map = ok(&r, &["map", "lib/a.rb"]);
  assert!(map.contains("private def helper()  L7-9"), "{map}");
  let callees = ok(&r, &["callees", "A.run", "."]);
  assert!(
    callees.contains("lib/a.rb::A::helper  (Exact)"),
    "{callees}"
  );
  assert!(
    callees.contains("lib/a.rb::A::guarded  (Exact)"),
    "{callees}"
  );
}

#[test]
fn each_form_sets_the_visibility_of_its_method_alone() {
  let r = repo();
  let map = ok(&r, &["map", "lib/a.rb"]);
  for line in [
    "protected def guarded()",
    // `public def` inside a `private` section, and the section after it.
    "    def opened()",
    "private def hidden()",
    // `public :named` after the method, inside the `private` section.
    "    def named()",
    "private def self.factory()",
    // A section leaves a class method alone.
    "    def self.catalog()",
    "private def self.build()",
    "private def self.secret()",
    "module_function def slug(text)",
    // A bare `module_function` line, as the keyword in front of one.
    "module_function def pad(text)",
    // A module's `private` section, as a class's.
    "private def normalize(text)",
  ] {
    assert!(map.contains(line), "{line}: {map}");
  }
}

#[test]
fn no_private_keeps_the_public_ones() {
  let r = repo();
  let public = ok(&r, &["map", "lib/a.rb", "--no-private"]);
  for name in ["run", "guarded", "opened", "named", "slug", "self.catalog"] {
    assert!(public.contains(&format!(" {name}(")), "{name}: {public}");
  }
  for name in [
    "helper",
    "hidden",
    "factory",
    "build",
    "secret",
    "normalize",
  ] {
    assert!(!public.contains(name), "{name}: {public}");
  }
}

#[test]
fn private_with_names_marks_the_methods_it_names_alone() {
  // `private :Inner` names the method `Inner`, not the class beside it; it
  // reaches a reader `attr_reader` made, and a class method inside
  // `class << self`.
  let r = repo();
  let map = ok(&r, &["map", "lib/a.rb"]);
  for line in [
    "private def Inner()",
    "private attr_reader :solo_attr",
    "private def self.selfish()",
  ] {
    assert!(map.contains(line), "{line}: {map}");
  }
  // `private_class_method :token` names the class method, not the reader.
  assert!(map.contains("private def self.token()"), "{map}");
  assert!(map.contains("    attr_reader :token"), "{map}");
  assert!(!map.contains("private attr_reader :token"), "{map}");
  assert!(map.contains("    class Inner"), "{map}");
  assert!(!map.contains("private class Inner"), "{map}");
}

#[test]
fn visibility_reaches_accessors_and_names_the_kind_it_says() {
  let r = repo();
  let map = ok(&r, &["map", "lib/a.rb"]);
  for line in [
    // A section's visibility reaches the readers `attr_*` defines.
    "private attr_reader :hidden_attr",
    // The keyword in front of an `attr_*` call.
    "private attr_reader :inline_attr",
    // `:pen=` is the writer `attr_writer :pen` defines.
    "private attr_writer :pen",
    "private attr_accessor :pair",
    // `private def self.x` names an instance method: the class method stays
    // public.
    "    def self.loud()",
    // `private :both` names the reader alone, and the writer stays public.
    "    attr_accessor :both",
  ] {
    assert!(map.contains(line), "{line}: {map}");
  }
  assert!(!map.contains("private def self.loud"), "{map}");
  // `private def self.twin` makes the instance method `twin` private.
  assert!(map.contains("private def twin()"), "{map}");
  assert!(map.contains("    def self.twin()"), "{map}");
  // `public :mixed` makes the reader of a private section's accessor
  // public: the declaration stays shown.
  assert!(map.contains("    attr_accessor :mixed"), "{map}");
  assert!(!map.contains("private attr_accessor :both"), "{map}");
  // A string names an accessor as a symbol does.
  assert!(map.contains("private attr_reader 'quoted'"), "{map}");
  assert!(map.contains("private attr_reader :spelled"), "{map}");
  assert!(map.contains("private attr_reader :symbolic"), "{map}");
  // `private :later` in `class << self` reaches the `def self.later` above.
  assert!(map.contains("private def self.later()"), "{map}");
  // `private_class_method :kept` in the block names the block's own
  // singleton method, not the class method above it.
  assert!(map.contains("    def self.kept()"), "{map}");
  assert!(!map.contains("private def self.kept"), "{map}");
  // Parentheses around an accessor's names change nothing.
  assert!(map.contains("private attr_reader (\"paren\")"), "{map}");
  // `private_class_method def pair_up` in a private section: the class
  // method by name, and the instance method by its section.
  assert!(map.contains("private def self.pair_up()"), "{map}");
  assert!(map.contains("private def pair_up()"), "{map}");
  // `protected()` opens a section as a bare `protected` does.
  assert!(map.contains("protected def sheltered()"), "{map}");
  // After `module_function` a reader is private, not a module function.
  assert!(map.contains("private attr_reader :config"), "{map}");
}

#[test]
fn a_module_function_stays_public_until_its_copy_is_hidden() {
  // `private def copied` in a `module_function` section: Ruby copies `M.copied`
  // first, public, and `private` then hides the instance method alone.
  let r = repo();
  let map = ok(&r, &["map", "lib/m.rb"]);
  for name in ["copied", "shielded", "opened"] {
    let line = format!("module_function def {name}()");
    assert!(map.contains(&line), "{line}: {map}");
  }
  // `private_class_method` names the copy.
  for name in ["gone", "hidden"] {
    let line = format!("private def {name}()");
    assert!(map.contains(&line), "{line}: {map}");
  }
}

#[test]
fn a_comment_among_the_arguments_is_no_argument() {
  let r = repo();
  let map = ok(&r, &["map", "lib/m.rb"]);
  for line in [
    "private def first()",
    "private def second()",
    "private def third()",
    "protected def fourth()",
    "private attr_reader :fifth, :sixth",
    "private attr_accessor ( :seventh, :eighth )",
  ] {
    assert!(map.contains(line), "{line}: {map}");
  }
}

#[test]
fn an_accessor_in_class_self_is_the_class_s() {
  // Checked against Ruby, as every case here: `private :limit` in the class
  // body names the instance method, and `private_class_method :quota` or a
  // later block's `private :depth` the class's reader.
  let r = Repo::new();
  r.write(
    "lib/c.rb",
    "class C\n  class << self\n    attr_reader :limit\n    attr_reader :quota\n    attr_reader :depth\n  end\n\n\
     \x20 def limit\n  end\n  private :limit\n  private_class_method :quota\n\n\
     \x20 class << self\n    private :depth\n  end\n\n\
     \x20 private attr_accessor :size\n  protected :size=\nend\n",
  );
  let map = ok(&r, &["map", "lib/c.rb"]);
  for line in [
    "    attr_reader :limit",
    "private def limit()",
    "private attr_reader :quota",
    "private attr_reader :depth",
    // It shows the most visible of what it defines.
    "protected attr_accessor :size",
  ] {
    assert!(map.contains(line), "{line}: {map}");
  }
  assert!(!map.contains("private attr_reader :limit"), "{map}");
}
