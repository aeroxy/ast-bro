//! Ruby call sites the walker used to miss or misname: calls inside a
//! `-> { }` lambda literal (#88), `Job.(1)`, the `.()` shorthand for
//! `Job.call(1)` (#89), and an attribute write, which runs the setter (#87).

mod common;

use common::{stderr, stdout, Repo};

fn ok(r: &Repo, args: &[&str]) -> String {
  let out = r.run(args);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  stdout(&out)
}

#[test]
fn a_call_inside_a_lambda_literal_counts_for_its_method() {
  // `lambda { }` is a call with a block, and blocks were walked; `-> { }`
  // is a `lambda` node the walker stopped at, though it is the same closure.
  let r = Repo::new();
  r.write(
    "lib/l.rb",
    "def helper; end\n\n\
     def with_literal\n  f = -> { helper() }\n  f.call\nend\n\n\
     def with_method\n  f = lambda { helper() }\n  f.call\nend\n",
  );
  let callees = ok(&r, &["callees", "with_literal", "."]);
  assert!(callees.contains("lib/l.rb::helper  (Exact)"), "{callees}");
  let callers = ok(&r, &["callers", "helper", "."]);
  assert!(
    callers.starts_with("# 2 caller(s) for 'helper':"),
    "{callers}"
  );
  for caller in ["lib/l.rb::with_literal", "lib/l.rb::with_method"] {
    assert!(callers.contains(caller), "{caller}: {callers}");
  }
}

#[test]
fn the_dot_paren_shorthand_is_a_call_to_call() {
  // tree-sitter gives `Job.(1)` a receiver and arguments but no method name.
  let r = Repo::new();
  r.write(
    "lib/job.rb",
    "class Job\n  def self.call(n); puts \"Job.call\"; end\nend\n\n\
     def run_job\n  Job.(1)\nend\n",
  );
  let callees = ok(&r, &["callees", "run_job", "."]);
  assert!(
    callees.contains("lib/job.rb::Job::call  (Exact)"),
    "{callees}"
  );
  let callers = ok(&r, &["callers", "Job.call", "."]);
  assert!(callers.contains("lib/job.rb::run_job"), "{callers}");
}

#[test]
fn an_attribute_write_calls_the_setter() {
  // `Conf.level = 3` runs `level=`; it was recorded as a call to the getter,
  // `Exact`, and the setter had no callers. `+=` reads, then writes.
  let r = Repo::new();
  r.write(
    "lib/conf.rb",
    "class Conf
  def self.level; puts \"getter\"; end
  def self.level=(v); puts \"setter\"; end
end

\
     def set_it
  Conf.level = 3
end

\
     def bump_it
  Conf.level += 1
end

\
     def read_it
  Conf.level
end

\
     def both_at_once
  Conf.level, x = 1, 2
end

def nested
  (Conf.level, x), y = [1, 2], 3
end

def splat
  *Conf.level = 1, 2
end
",
  );
  let set_it = ok(&r, &["callees", "set_it", "."]);
  assert!(
    set_it.contains("lib/conf.rb::Conf::level=  (Exact)"),
    "{set_it}"
  );
  assert!(!set_it.contains("Conf::level  "), "{set_it}");
  let bump_it = ok(&r, &["callees", "bump_it", "."]);
  assert!(
    bump_it.contains("lib/conf.rb::Conf::level  (Exact)"),
    "{bump_it}"
  );
  assert!(
    bump_it.contains("lib/conf.rb::Conf::level=  (Exact)"),
    "{bump_it}"
  );
  let setter = ok(&r, &["callers", "Conf.level=", "."]);
  for caller in ["set_it", "bump_it", "both_at_once", "nested", "splat"] {
    assert!(setter.contains(caller), "{caller}: {setter}");
  }
  let getter = ok(&r, &["callers", "Conf.level", "."]);
  assert!(
    getter.starts_with("# 2 caller(s) for 'Conf.level':"),
    "{getter}"
  );
  for caller in ["read_it", "bump_it"] {
    assert!(getter.contains(caller), "{caller}: {getter}");
  }
  for writer in ["set_it", "both_at_once", "nested", "splat"] {
    assert!(!getter.contains(writer), "{writer}: {getter}");
  }
}

#[test]
fn a_write_through_new_calls_the_new_setter() {
  // `new` is read as a construction, but `Factory.new = 3` writes through
  // `new=`: the setter, not a construction of `Factory`.
  let r = Repo::new();
  r.write(
    "lib/factory.rb",
    "class Factory\n  def self.new=(value); end\nend\n\ndef reset_it\n  Factory.new = 3\nend\n\ndef bump_it\n  Factory.new ||= 3\nend\n",
  );
  let callees = ok(&r, &["callees", "reset_it", "."]);
  assert!(
    callees.contains("lib/factory.rb::Factory::new=  (Exact)"),
    "{callees}"
  );
  // A compound write still reads `Factory.new` first: a construction.
  let constructions = ok(&r, &["callers", "Factory", "."]);
  assert!(
    constructions.contains("construction(s) of class Factory") && constructions.contains("bump_it"),
    "{constructions}"
  );
  let bump = ok(&r, &["callees", "bump_it", "."]);
  assert!(
    bump.contains("lib/factory.rb::Factory::new=  (Exact)"),
    "{bump}"
  );
}
