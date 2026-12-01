//! Shared by the end-to-end tests that need a git repository: a throwaway
//! one with a fixed author and clock and no user configuration.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

pub fn bin() -> PathBuf {
  PathBuf::from(env!("CARGO_BIN_EXE_ast-bro"))
}

/// Git's repository-locating variables (`git rev-parse --local-env-vars`).
/// A test run from a git hook inherits them, and they would point git, and
/// `ast-bro` under test, at the hook's repository instead of the fixture.
const LOCAL_ENV: &[&str] = &[
  "GIT_ALTERNATE_OBJECT_DIRECTORIES",
  "GIT_CONFIG",
  "GIT_CONFIG_PARAMETERS",
  "GIT_CONFIG_COUNT",
  "GIT_OBJECT_DIRECTORY",
  "GIT_DIR",
  "GIT_WORK_TREE",
  "GIT_IMPLICIT_WORK_TREE",
  "GIT_GRAFT_FILE",
  "GIT_INDEX_FILE",
  "GIT_NO_REPLACE_OBJECTS",
  "GIT_REPLACE_REF_BASE",
  "GIT_PREFIX",
  "GIT_SHALLOW_FILE",
  "GIT_COMMON_DIR",
];

/// `c` reading no system or user git configuration and none of
/// [`LOCAL_ENV`]: git finds the fixture from the directory it runs in.
pub fn isolated(c: &mut Command) -> &mut Command {
  for v in LOCAL_ENV {
    c.env_remove(v);
  }
  c.env("GIT_CONFIG_NOSYSTEM", "1").env(
    "GIT_CONFIG_GLOBAL",
    if cfg!(windows) { "NUL" } else { "/dev/null" },
  )
}

/// A repository with a fixed author and clock and no user configuration.
pub struct Repo {
  pub dir: tempfile::TempDir,
  /// Where `--rev` runs put their mirrors, so a test can see none is left.
  pub tmp: tempfile::TempDir,
}

impl Repo {
  pub fn new() -> Self {
    Self::named(".tmp")
  }

  /// [`Repo::new`] in a directory whose name starts with `prefix`, for a
  /// test about what the repository's own path holds.
  pub fn named(prefix: &str) -> Self {
    let r = Repo {
      dir: tempfile::Builder::new().prefix(prefix).tempdir().unwrap(),
      tmp: tempfile::tempdir().unwrap(),
    };
    // `--template=`: none of the developer's template hooks in the fixture.
    r.git(&["init", "-q", "-b", "main", "--template="]);
    let head = std::fs::read_to_string(r.path().join(".git/HEAD")).unwrap();
    assert_eq!(
      head.trim(),
      "ref: refs/heads/main",
      "the fixture is its own repository"
    );
    // Tests read seven-character abbreviations; git's default, pinned.
    r.git(&["config", "core.abbrev", "7"]);
    r
  }

  pub fn path(&self) -> &Path {
    self.dir.path()
  }

  pub fn git(&self, args: &[&str]) -> String {
    let out = self.git_unchecked(args);
    assert!(
      out.status.success(),
      "git {args:?}: {}",
      String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
  }

  /// `git` in the fixture as [`Repo::git`] runs it, without requiring it to
  /// succeed: a merge that conflicts exits non-zero by design.
  pub fn git_unchecked(&self, args: &[&str]) -> Output {
    self.git_at(args, 1_700_000_000)
  }

  /// `git` with author and committer dates at `time` (seconds since the
  /// epoch), where the order git lists commits in matters.
  pub fn git_at(&self, args: &[&str], time: u64) -> Output {
    let date = format!("{time} +0000");
    isolated(&mut Command::new("git"))
      .current_dir(self.path())
      .args(args)
      .env("GIT_AUTHOR_NAME", "Ada")
      .env("GIT_AUTHOR_EMAIL", "ada@example.com")
      .env("GIT_COMMITTER_NAME", "Ada")
      .env("GIT_COMMITTER_EMAIL", "ada@example.com")
      .env("GIT_AUTHOR_DATE", &date)
      .env("GIT_COMMITTER_DATE", &date)
      .output()
      .unwrap()
  }

  /// [`Repo::commit`] with its dates at `time`.
  pub fn commit_at(&self, message: &str, time: u64) -> String {
    self.git(&["add", "-A"]);
    let o = self.git_at(&["commit", "-q", "-m", message], time);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    self.git(&["rev-parse", "HEAD"])
  }

  pub fn write(&self, rel: &str, text: &str) {
    let p = self.path().join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
  }

  pub fn commit(&self, message: &str) -> String {
    self.git(&["add", "-A"]);
    self.git(&["commit", "-q", "-m", message]);
    self.git(&["rev-parse", "HEAD"])
  }

  /// Run `ast-bro` in `dir`, with the git it runs reading no system or
  /// user configuration, as the fixture's own git does.
  pub fn run_in(&self, dir: &Path, args: &[&str]) -> Output {
    isolated(&mut Command::new(bin()))
      .current_dir(dir)
      .args(args)
      .env("NO_COLOR", "1")
      .env("TMPDIR", self.tmp.path())
      .env("TMP", self.tmp.path())
      .env("TEMP", self.tmp.path())
      .output()
      .unwrap()
  }

  pub fn run(&self, args: &[&str]) -> Output {
    self.run_in(self.path(), args)
  }

  /// No mirror outlives the command that made it.
  pub fn assert_no_mirror_left(&self) {
    let left: Vec<_> = std::fs::read_dir(self.tmp.path())
      .unwrap()
      .filter_map(Result::ok)
      .filter(|e| e.file_name().to_string_lossy().starts_with("ast-bro-rev-"))
      .collect();
    assert!(left.is_empty(), "mirror left behind: {left:?}");
  }
}

pub fn stdout(o: &Output) -> String {
  String::from_utf8_lossy(&o.stdout).into_owned()
}

pub fn stderr(o: &Output) -> String {
  String::from_utf8_lossy(&o.stderr).into_owned()
}

/// One `tools/call` through `ast-bro mcp`, run in the repository.
pub fn mcp_call(r: &Repo, tool: &str, args: serde_json::Value) -> serde_json::Value {
  use std::io::Write;
  let mut child = isolated(&mut Command::new(bin()))
    .current_dir(r.path())
    .env("TMPDIR", r.tmp.path())
    .env("TMP", r.tmp.path())
    .env("TEMP", r.tmp.path())
    .arg("mcp")
    .stdin(std::process::Stdio::piped())
    .stdout(std::process::Stdio::piped())
    .spawn()
    .unwrap();
  let mut stdin = child.stdin.take().unwrap();
  for msg in [
    serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
    serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": tool, "arguments": args}}),
  ] {
    writeln!(stdin, "{msg}").unwrap();
  }
  drop(stdin);
  let out = child.wait_with_output().unwrap();
  String::from_utf8_lossy(&out.stdout)
    .lines()
    .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
    .find(|v| v["id"] == 2)
    .expect("no tools/call response")
}

/// `(is_error, text)` of a `tools/call` response.
pub fn tool_text(resp: &serde_json::Value) -> (bool, String) {
  let r = &resp["result"];
  (
    r["isError"].as_bool().unwrap_or(false),
    r["content"][0]["text"]
      .as_str()
      .unwrap_or_default()
      .to_string(),
  )
}

/// Run `cmd` with `input` on stdin, killing it and failing the test once it
/// runs past `limit`. For the hangs a test is written against: waiting on the
/// child instead would hang the suite rather than fail it. Stdout and stderr
/// are drained on their own threads, so a large output can't block the child.
pub fn output_within(cmd: &mut Command, input: &[u8], limit: std::time::Duration) -> Output {
  use std::io::{Read, Write};
  use std::process::Stdio;
  let mut child = cmd
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .expect("spawn ast-bro");
  let mut stdin = child.stdin.take().expect("stdin");
  let input = input.to_vec();
  let feed = std::thread::spawn(move || {
    let _ = stdin.write_all(&input);
  });
  let drain = |mut r: Box<dyn Read + Send>| {
    std::thread::spawn(move || {
      let mut v = Vec::new();
      let _ = r.read_to_end(&mut v);
      v
    })
  };
  let out = drain(Box::new(child.stdout.take().expect("stdout")));
  let err = drain(Box::new(child.stderr.take().expect("stderr")));
  let start = std::time::Instant::now();
  let status = loop {
    if let Some(s) = child.try_wait().expect("poll ast-bro") {
      break s;
    }
    if start.elapsed() > limit {
      let _ = child.kill();
      let _ = child.wait();
      panic!("{cmd:?} ran past {limit:?}");
    }
    std::thread::sleep(std::time::Duration::from_millis(20));
  };
  let _ = feed.join();
  Output {
    status,
    stdout: out.join().expect("stdout reader"),
    stderr: err.join().expect("stderr reader"),
  }
}
