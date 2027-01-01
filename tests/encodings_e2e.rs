//! A source file that is not UTF-8 is read, not dropped (#188): one Latin-1
//! `é` in a comment cost the whole file in `map`, `show` and the call graph,
//! and a UTF-16 file (PowerShell's and Visual Studio's default) never parsed.

mod common;

use common::{stderr, stdout, Repo};
use std::process::Output;

fn ok(out: Output) -> String {
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  stdout(&out)
}

#[test]
fn latin1_and_utf16_sources_are_outlined_and_called() {
  let r = Repo::new();
  r.write("ok.py", "def ok():\n    return b()\n");
  std::fs::write(
    r.path().join("b.py"),
    b"# caf\xe9\ndef b():\n    return 1\n",
  )
  .unwrap();
  std::fs::write(
    r.path().join("A.java"),
    b"/** Autor: Jos\xe9 */\npublic class A {\n  int a() { return 1; }\n}\n",
  )
  .unwrap();
  // UTF-16, little-endian, with its byte-order mark.
  let mut utf16 = vec![0xFF, 0xFE];
  for unit in "public class U { public int M() { return 1; } }\n".encode_utf16() {
    utf16.extend_from_slice(&unit.to_le_bytes());
  }
  std::fs::write(r.path().join("U.cs"), utf16).unwrap();

  let map = ok(r.run(&["map", "."]));
  for entry in [
    "def b()",
    "public class A",
    "int a()",
    "public class U",
    "public int M()",
  ] {
    assert!(map.contains(entry), "{entry}: {map}");
  }
  let show = ok(r.run(&["show", "A.java", "a"]));
  assert!(show.contains("int a() { return 1; }"), "{show}");
  let callers = ok(r.run(&["callers", "b", "."]));
  assert!(callers.contains("ok.py::ok"), "{callers}");
}

/// `map` found the shebang in the decoded text, `show` looked for it in the
/// raw bytes (#301).
#[test]
fn an_extensionless_script_is_shown_in_every_encoding() {
  let r = Repo::new();
  let script = "#!/usr/bin/env python3\ndef greet():\n    return 1\n";
  let wide = |mark: &[u8], unit: fn(char) -> Vec<u8>| -> Vec<u8> {
    let text = script.chars().flat_map(unit);
    mark.iter().copied().chain(text).collect()
  };
  for (name, bytes) in [
    ("utf8", script.as_bytes().to_vec()),
    (
      "utf16le",
      wide(&[0xFF, 0xFE], |c| (c as u16).to_le_bytes().to_vec()),
    ),
    (
      "utf16be",
      wide(&[0xFE, 0xFF], |c| (c as u16).to_be_bytes().to_vec()),
    ),
    (
      "utf32le",
      wide(&[0xFF, 0xFE, 0, 0], |c| (c as u32).to_le_bytes().to_vec()),
    ),
  ] {
    std::fs::write(r.path().join(name), bytes).unwrap();
    for args in [vec!["map", name], vec!["show", name, "greet"]] {
      let out = ok(r.run(&args));
      assert!(out.contains("def greet()"), "{args:?}: {out}");
    }
  }
  // A line that runs past the head of the file is no shebang.
  let long = script.replacen("python3", &format!("python3 {}", "x".repeat(400)), 1);
  std::fs::write(r.path().join("long"), long).unwrap();
  assert!(!r.run(&["show", "long", "greet"]).status.success());
}
