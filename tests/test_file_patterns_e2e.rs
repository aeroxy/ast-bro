//! C++ test layouts that read as production code (part of #186): Chromium's
//! `foo_unittest.cc` and LLVM's `unittests/ScaleTest.cpp` are tests, for
//! `--tests` and `--exclude-tests` alike.

mod common;

use common::{stderr, stdout, Repo};
use std::process::Output;

fn ok(out: Output) -> String {
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  stdout(&out)
}

#[test]
fn cpp_unittest_layouts_are_tests() {
  let r = Repo::new();
  r.write("cpp/scale.cpp", "int scale(int x) { return x * 2; }\n");
  // A production caller, which `--exclude-tests` keeps and `--tests` drops.
  r.write(
    "cpp/app.cpp",
    "int scale(int x);\nint run() { return scale(4); }\n",
  );
  r.write(
    "cpp/scale_test.cc",
    "int scale(int x);\nvoid ScaleGoogleTest() { scale(1); }\n",
  );
  r.write(
    "cpp/scale_unittest.cc",
    "int scale(int x);\nvoid ScaleUnittest() { scale(2); }\n",
  );
  r.write(
    "cpp/unittests/ScaleTest.cpp",
    "int scale(int x);\nvoid ScaleLlvmTest() { scale(3); }\n",
  );
  let tests = ok(r.run(&["callers", "scale", "--tests"]));
  assert!(tests.contains("# 3 caller(s)"), "{tests}");
  assert!(!tests.contains("cpp/app.cpp"), "{tests}");
  let production = ok(r.run(&["callers", "scale", "--exclude-tests"]));
  assert!(production.contains("# 1 caller(s)"), "{production}");
  assert!(production.contains("cpp/app.cpp::run"), "{production}");
}
