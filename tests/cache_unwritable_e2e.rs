//! A graph cache that cannot be written is said so once, on stderr (#201):
//! every save is best-effort, so in a read-only checkout each command
//! rebuilt the whole graph from scratch, exited 0 and printed nothing.
#![cfg(unix)]

mod common;

use common::{stderr, stdout, Repo};
use std::os::unix::fs::PermissionsExt;

/// Puts the directory's permissions back when dropped, so the temporary
/// directory can be removed.
struct Restore<'a>(&'a std::path::Path);

impl Drop for Restore<'_> {
  fn drop(&mut self) {
    let _ = std::fs::set_permissions(self.0, std::fs::Permissions::from_mode(0o755));
  }
}

#[test]
fn an_unwritable_cache_is_said_once() {
  let r = Repo::new();
  r.write("caller.py", "def run():\n    return pct(1)\n");
  r.write("zeta.py", "def pct(n):\n    return n\n");
  std::fs::set_permissions(r.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
  let _restore = Restore(r.path());
  // Running as root, the directory is writable anyway, and there is
  // nothing to test; say so rather than pass in silence.
  if std::fs::write(r.path().join("probe"), "").is_ok() {
    let _ = std::fs::remove_file(r.path().join("probe"));
    eprintln!("skipped: the read-only directory is writable here (running as root?)");
    return;
  }

  let out = r.run(&["callers", "pct", "."]);
  assert!(out.status.success(), "{}", stderr(&out));
  assert!(stdout(&out).contains("caller.py::run"), "{}", stdout(&out));
  let err = stderr(&out);
  assert_eq!(
    err.matches("graph cache could not be written").count(),
    1,
    "{err}"
  );
  assert!(err.contains(".ast-bro"), "{err}");
  assert!(err.contains("not kept between runs"), "{err}");
  assert!(!r.path().join(".ast-bro").exists());
}
