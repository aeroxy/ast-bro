//! Ruby's `class << self` block defines class methods the way `def self.x`
//! does; everything inside it was dropped from the outline and the call
//! graph (#85). jekyll defines `Jekyll.logger` this way, so on jekyll
//! `callers Jekyll.logger` said "no symbol matches".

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
    "lib/util.rb",
    "module Util\n  class << self\n    attr_accessor :prefix\n\n\
     \x20   def slug(text)\n      normalize(text)\n    end\n\n    private\n\n\
     \x20   def normalize(text)\n      text.downcase\n    end\n  end\n\n\
     \x20 def self.plain(text)\n    text\n  end\nend\n\n\
     class Box\n  private\n\n  class << self\n    def build; new; end\n  end\n\n  def hidden; end\nend\n\n\
     def use\n  Util.slug(\"A\")\n  Util.plain(\"A\")\n  Box.build\nend\n",
  );
  r
}

#[test]
fn a_class_self_block_reads_like_def_self_in_the_outline() {
  let r = repo();
  let map = ok(&r, &["map", "lib/util.rb"]);
  for line in [
    "attr_accessor :prefix",
    "def self.slug(text)",
    "private def self.normalize(text)",
    "def self.plain(text)",
    // The class body's `private` does not reach into the block.
    "def self.build()",
    "private def hidden()",
  ] {
    assert!(map.contains(line), "{line}: {map}");
  }
  assert!(!map.contains("private def self.build"), "{map}");
  let show = ok(&r, &["show", "lib/util.rb", "slug"]);
  assert!(show.contains("normalize(text)"), "{show}");
}

#[test]
fn a_class_self_method_joins_the_call_graph() {
  let r = repo();
  let callers = ok(&r, &["callers", "Util.slug", "."]);
  assert!(callers.contains("lib/util.rb::use  (Exact)"), "{callers}");
  let callees = ok(&r, &["callees", "Util.slug", "."]);
  assert!(
    callees.contains("lib/util.rb::Util::normalize  (Exact)"),
    "{callees}"
  );
  let uses = ok(&r, &["callees", "use", "."]);
  for target in [
    "lib/util.rb::Util::slug  (Exact)",
    "lib/util.rb::Util::plain  (Exact)",
    "lib/util.rb::Box::build  (Exact)",
  ] {
    assert!(uses.contains(target), "{target}: {uses}");
  }
}

#[test]
fn a_receiver_method_inside_the_block_is_not_the_class_s_own() {
  // `def self.helper` inside `class << self` belongs to the singleton class,
  // not to `A`: listing it as `A.helper` would bind `A.helper` calls to it.
  let r = Repo::new();
  r.write(
    "lib/a.rb",
    "class A\n  class << self\n    def self.meta_helper; end\n    def plain; end\n  end\nend\n",
  );
  let map = ok(&r, &["map", "lib/a.rb"]);
  assert!(map.contains("def self.plain()"), "{map}");
  assert!(!map.contains("meta_helper"), "{map}");
}
