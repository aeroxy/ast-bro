//! A linked git worktree inside the project is a second checkout of the same
//! code, so the walk leaves it out (#187). A clone with its own `.git`
//! directory and a worktree of another repository are other code, and stay.

mod common;

use common::{stdout, Repo};

/// `foo` in `src/a.ts`, called once from `src/b.ts`.
fn project() -> Repo {
  let r = Repo::new();
  r.write("src/a.ts", "export function foo(): number { return 1; }\n");
  r.write(
    "src/b.ts",
    "import { foo } from \"./a\";\nexport function bar(): number { return foo(); }\n",
  );
  r.commit("base");
  r
}

#[test]
fn a_linked_worktree_of_the_repository_is_not_walked() {
  let r = project();
  // Where Claude Code puts its worktrees, and a visible directory.
  r.git(&[
    "worktree",
    "add",
    "-q",
    ".claude/worktrees/wt1",
    "-b",
    "topic",
  ]);
  r.git(&["worktree", "add", "-q", "worktrees/wt2", "-b", "other"]);

  let callers = stdout(&r.run(&["callers", "foo", "."]));
  assert!(callers.contains("# 1 caller(s)"), "{callers}");
  assert!(!callers.contains("worktrees"), "{callers}");
  let show = stdout(&r.run(&["show", ".", "foo"]));
  assert_eq!(show.matches("foo (function)").count(), 1, "{show}");
  let map = stdout(&r.run(&["map", ".", "--detail", "names"]));
  assert!(!map.contains("worktrees"), "{map}");
  let dependents = stdout(&r.run(&["reverse-deps", "src/a.ts"]));
  assert!(dependents.contains("src/b.ts"), "{dependents}");
  assert!(!dependents.contains("worktrees"), "{dependents}");

  // A walk that starts inside a worktree walks it.
  let inside = stdout(&r.run_in(&r.path().join("worktrees/wt2"), &["callers", "foo", "."]));
  assert!(inside.contains("# 1 caller(s)"), "{inside}");
}

#[test]
fn a_clone_or_another_repositorys_worktree_is_still_walked() {
  let r = project();
  // A clone with its own `.git` directory is its own code.
  r.git(&["-C", "src", "init", "-q", "--template=", "vendored"]);
  r.write(
    "src/vendored/c.ts",
    "import { foo } from \"../a\";\nexport function baz(): number { return foo(); }\n",
  );
  // So is a worktree of an unrelated repository, wherever it is checked out.
  let other = Repo::new();
  other.write(
    "lib/d.ts",
    "import { foo } from \"../../../src/a\";\nexport function qux(): number { return foo(); }\n",
  );
  other.commit("other");
  let into = r.path().join("ext/wt");
  other.git(&["worktree", "add", "-q", into.to_str().unwrap(), "-b", "x"]);

  let callers = stdout(&r.run(&["callers", "foo", "."]));
  assert!(callers.contains("# 3 caller(s)"), "{callers}");
  assert!(callers.contains("src/vendored/c.ts::baz"), "{callers}");
  assert!(callers.contains("ext/wt/lib/d.ts::qux"), "{callers}");
}
