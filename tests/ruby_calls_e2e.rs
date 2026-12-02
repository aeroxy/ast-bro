//! Ruby call sites the walker used to miss: calls inside a `-> { }` lambda
//! literal (#88), and `Job.(1)`, the `.()` shorthand for `Job.call(1)` (#89).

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
