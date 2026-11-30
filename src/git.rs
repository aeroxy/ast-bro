//! Git plumbing for the commands that read more than the working tree:
//! `--rev` on `map` / `digest` / `show`, and `diff`, `review`, `log` and
//! `blame`.
//!
//! Everything shells out to the `git` CLI rather than linking a git
//! library: every repository these commands are pointed at already has
//! `git` beside it, the CLI is what reads the user's configuration and
//! object store exactly as their own `git` does, and the binary stays free
//! of a second implementation of git's formats. Pathspecs are passed with
//! `--literal-pathspecs`, so a path the caller typed is never read as
//! pathspec magic (`*`, `:(glob)`), and blobs are read through one
//! `git cat-file --batch` process per call rather than one process per file.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

/// Git's empty tree: the base of a range whose start is a root commit.
pub const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// The ignore files a walk reads in a directory and in every directory
/// above it (`.gitignore`, ripgrep's `.ignore`, and ast-bro's own file
/// under both its names, see `file_filter::add_filters`). A mirror carries
/// the ones above each path it holds, because a walk of `src/` in a
/// checkout still honours the root `.gitignore`.
const IGNORE_FILES: &[&str] = &[
  ".gitignore",
  ".ignore",
  ".ast-bro-ignore",
  ".ast-outline-ignore",
];

/// Bytes of pathspecs one `git ls-tree` call may carry before the mirror
/// lists the whole tree instead (see [`Repo::materialize`]).
pub const PATHSPEC_BUDGET: usize = 8 * 1024;

/// A repository, located from a directory inside its working tree.
#[derive(Debug, Clone)]
pub struct Repo {
  /// The working tree's top level, as git prints it.
  pub root: PathBuf,
  /// Where the directory the repository was found from sits inside it:
  /// `/`-separated, empty at the top level, `src/` below it.
  pub prefix: String,
}

/// One entry of `git ls-tree`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeEntry {
  /// `100644`, `100755`, `120000` (a symlink), `160000` (a submodule), `040000`.
  pub mode: String,
  /// `blob`, `tree` or `commit`.
  pub kind: String,
  pub oid: String,
  /// Repository-relative, `/`-separated.
  pub path: String,
}

impl TreeEntry {
  /// A regular file: a blob that is not a symlink.
  pub fn is_file(&self) -> bool {
    self.kind == "blob" && self.mode != "120000"
  }
}

impl Repo {
  /// The repository whose working tree holds `dir`.
  pub fn discover(dir: &Path) -> Result<Repo, String> {
    let mut c = Command::new("git");
    #[cfg(test)]
    test_repo::isolate(&mut c);
    let out = c
      .arg("-C")
      .arg(dir)
      .args(["rev-parse", "--show-toplevel", "--show-prefix"])
      .stdin(Stdio::null())
      .output()
      .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
      return Err(format!(
        "not inside a git repository: {} ({})",
        dir.display(),
        String::from_utf8_lossy(&out.stderr).trim()
      ));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines();
    let root = lines
      .next()
      .filter(|l| !l.is_empty())
      .ok_or_else(|| format!("not inside a git working tree: {}", dir.display()))?;
    let prefix = lines.next().unwrap_or("").to_string();
    Ok(Repo {
      root: PathBuf::from(root),
      prefix,
    })
  }

  /// The repository the current directory sits in.
  pub fn discover_cwd() -> Result<Repo, String> {
    let cwd =
      std::env::current_dir().map_err(|e| format!("cannot read the current directory: {e}"))?;
    Self::discover(&cwd)
  }

  fn command(&self) -> Command {
    let mut c = Command::new("git");
    #[cfg(test)]
    test_repo::isolate(&mut c);
    c.arg("-C")
      .arg(&self.root)
      .arg("--literal-pathspecs")
      .arg("-c")
      .arg("core.quotePath=false")
      // The user's configuration must not change what is parsed: colour
      // codes in a listing, or signature checks in `git log`'s output.
      .arg("-c")
      .arg("color.ui=never")
      .arg("-c")
      .arg("log.showSignature=false")
      .stdin(Stdio::null())
      // A read-only query must not take the index lock a concurrent
      // `git` command is holding (`git status` refreshes the index).
      .env("GIT_OPTIONAL_LOCKS", "0");
    c
  }

  /// Run `git <args>` at the top level and return its stdout.
  pub fn run(&self, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = self
      .command()
      .args(args)
      .output()
      .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
      return Err(format!(
        "git {} failed: {}",
        args.first().copied().unwrap_or(""),
        String::from_utf8_lossy(&out.stderr).trim()
      ));
    }
    Ok(out.stdout)
  }

  /// Like [`Repo::run`], as trimmed UTF-8.
  pub fn run_str(&self, args: &[&str]) -> Result<String, String> {
    self
      .run(args)
      .map(|b| String::from_utf8_lossy(&b).trim().to_string())
  }

  /// The commit `rev` names, as a full object id. `None` when it names no
  /// commit — a typo, an unknown branch, or a tree or blob id.
  pub fn resolve_commit(&self, rev: &str) -> Option<String> {
    if rev.is_empty() || rev.contains('\n') {
      return None;
    }
    let spec = format!("{rev}^{{commit}}");
    self
      .run_str(&[
        "rev-parse",
        "--verify",
        "--quiet",
        "--end-of-options",
        &spec,
      ])
      .ok()
      .filter(|s| !s.is_empty())
  }

  /// The best common ancestor of two commits.
  pub fn merge_base(&self, a: &str, b: &str) -> Result<String, String> {
    self
      .run_str(&["merge-base", a, b])
      .map_err(|_| format!("{a} and {b} have no common ancestor"))
  }

  /// The first parent of `commit`, or `None` for a root commit.
  pub fn parent(&self, commit: &str) -> Option<String> {
    self.resolve_commit(&format!("{commit}^"))
  }

  /// A commit's abbreviated id, the way `git log --oneline` prints it.
  pub fn short(&self, commit: &str) -> String {
    self
      .run_str(&["rev-parse", "--short", commit])
      .unwrap_or_else(|_| commit.chars().take(7).collect())
  }

  /// `git ls-tree` of `commit`, limited to `paths` (repository-relative)
  /// when any are given; `recursive` lists the files under a directory
  /// instead of the directory itself.
  pub fn ls_tree(
    &self,
    commit: &str,
    paths: &[String],
    recursive: bool,
  ) -> Result<Vec<TreeEntry>, String> {
    let mut args = vec!["ls-tree", "-z", "--full-tree"];
    if recursive {
      args.push("-r");
    }
    args.push(commit);
    args.push("--");
    let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
    args.extend(paths.iter());
    let out = self.run(&args)?;
    Ok(parse_ls_tree(&out))
  }

  /// Every entry of `commit`'s tree under `paths` (the whole tree when
  /// empty), directories included, each directory on the way to one listed
  /// too. Non-recursive `ls-tree` leaves a directory out when another path
  /// inside it is asked for as well (`src` beside `src/a.rs`), and a
  /// directory whose files all have names this crate cannot spell still
  /// shows here.
  pub fn ls_tree_with_dirs(
    &self,
    commit: &str,
    paths: &[String],
  ) -> Result<Vec<TreeEntry>, String> {
    let mut args = vec!["ls-tree", "-z", "--full-tree", "-r", "-t", commit, "--"];
    args.extend(paths.iter().map(String::as_str));
    let out = self.run(&args)?;
    Ok(parse_ls_tree(&out))
  }

  /// The contents of each object `specs` names (`<oid>`, `<commit>:<path>`,
  /// or `:<path>` for the index), through one `git cat-file --batch`.
  /// `None` for a name that resolves to nothing or to something other than
  /// a blob.
  pub fn read_blobs(&self, specs: &[String]) -> Result<Vec<Option<Vec<u8>>>, String> {
    let mut blobs = Vec::with_capacity(specs.len());
    self.read_blobs_with(specs, |_, blob| {
      blobs.push(blob.map(<[u8]>::to_vec));
      Ok(())
    })?;
    Ok(blobs)
  }

  /// [`Repo::read_blobs`], one answer at a time: `each(i, blob)` runs once
  /// per spec, in order, while git is still answering, so a caller that
  /// writes the bytes out never holds them all at once.
  ///
  /// An answer git cut short, or a git that exits with an error, fails the
  /// call — a missing answer must not read as a missing file — and git is
  /// stopped and reaped on every path out, `each` failing included.
  pub fn read_blobs_with(
    &self,
    specs: &[String],
    mut each: impl FnMut(usize, Option<&[u8]>) -> Result<(), String>,
  ) -> Result<(), String> {
    if specs.is_empty() {
      return Ok(());
    }
    let mut child = self
      .command()
      .args(["cat-file", "--batch"])
      .stdin(Stdio::piped())
      .stdout(Stdio::piped())
      .stderr(Stdio::null())
      .spawn()
      .map_err(|e| format!("cannot run git cat-file: {e}"))?;
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
      let _ = child.kill();
      let _ = child.wait();
      return Err("git cat-file: no pipes".to_string());
    };
    // A name with a newline in it would split into two requests and
    // desynchronise every answer after it: it is looked up on its own and
    // asked for by the id that comes back, or as something that cannot
    // exist when none does, so the answers stay one per spec.
    let input: Vec<u8> = specs
      .iter()
      .flat_map(|s| {
        let name = if s.contains('\n') {
          self
            .run_str(&["rev-parse", "--verify", "--quiet", "--end-of-options", s])
            .ok()
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| "0".to_string())
        } else {
          s.clone()
        };
        format!("{name}\n").into_bytes()
      })
      .collect();
    // Written from another thread: git answers while it reads, and a large
    // request would otherwise fill both pipes and stall the two processes.
    let writer = std::thread::spawn(move || {
      let _ = stdin.write_all(&input);
    });
    let mut out = BufReader::new(stdout);
    let mut answer = || -> Result<(), String> {
      for i in 0..specs.len() {
        let mut header = Vec::new();
        let n = out
          .read_until(b'\n', &mut header)
          .map_err(|e| format!("git cat-file: {e}"))?;
        if n == 0 {
          return Err(format!(
            "git cat-file stopped after {i} of {} answers",
            specs.len()
          ));
        }
        let header = String::from_utf8_lossy(&header);
        let header = header.trim_end_matches('\n');
        let fields: Vec<&str> = header.split(' ').collect();
        // Found: `<oid> <type> <size>`. Not found: `<name> missing` or
        // `<name> ambiguous`, where the name may itself hold spaces.
        let found = fields.len() == 3
          && fields[0].chars().all(|c| c.is_ascii_hexdigit())
          && fields[2].parse::<usize>().is_ok();
        if !found {
          each(i, None)?;
          continue;
        }
        let size: usize = fields[2].parse().unwrap_or(0);
        let mut buf = vec![0u8; size];
        out
          .read_exact(&mut buf)
          .map_err(|e| format!("git cat-file: {e}"))?;
        let mut newline = [0u8; 1];
        out
          .read_exact(&mut newline)
          .map_err(|e| format!("git cat-file: {e}"))?;
        each(i, (fields[1] == "blob").then_some(buf.as_slice()))?;
      }
      Ok(())
    };
    let result = answer();
    if result.is_err() {
      let _ = child.kill();
    }
    let _ = writer.join();
    let status = child.wait();
    result?;
    match status {
      Ok(s) if s.success() => Ok(()),
      Ok(s) => Err(format!("git cat-file failed: {s}")),
      Err(e) => Err(format!("git cat-file: {e}")),
    }
  }

  /// The empty tree's id in this repository's object format (SHA-1 or
  /// SHA-256): the base of a range that starts at a root commit.
  pub fn empty_tree(&self) -> String {
    self
      .run_str(&["hash-object", "-t", "tree", "--stdin"])
      .unwrap_or_else(|_| EMPTY_TREE.to_string())
  }

  /// One blob, `<commit>:<path>`. `None` when the path holds no file there.
  pub fn read_file(&self, commit: &str, path: &str) -> Option<Vec<u8>> {
    self
      .read_blobs(&[format!("{commit}:{path}")])
      .ok()?
      .pop()
      .flatten()
  }

  /// Where `path`, as the caller typed it, sits inside the repository:
  /// `/`-separated and lexically normalised, `""` for the top level. A
  /// relative path is read against the directory the repository was found
  /// from; `None` when the path leads outside the working tree.
  ///
  /// Lexical, not canonical, because the point of a revision is that the
  /// path need not exist on disk.
  pub fn repo_rel(&self, path: &Path) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    let rest: Vec<Component> = if path.is_absolute() {
      return self.repo_rel_absolute(path);
    } else {
      parts.extend(
        self
          .prefix
          .split('/')
          .filter(|s| !s.is_empty())
          .map(str::to_string),
      );
      path.components().collect()
    };
    for c in rest {
      match c {
        Component::CurDir => {}
        Component::ParentDir => {
          parts.pop()?;
        }
        Component::Normal(s) => parts.push(s.to_string_lossy().into_owned()),
        Component::RootDir | Component::Prefix(_) => return None,
      }
    }
    Some(parts.join("/"))
  }

  /// [`Repo::repo_rel`] for an absolute path. It is related to the top level
  /// through its own spelling first, then through the one ancestor that is
  /// the top level once canonicalised (a symlinked spelling of the root,
  /// such as `/var` for `/private/var`) — never by canonicalising anything
  /// inside the repository, where a symlink in today's checkout says
  /// nothing about the revision being read.
  fn repo_rel_absolute(&self, path: &Path) -> Option<String> {
    let mut lexical = PathBuf::new();
    for c in path.components() {
      match c {
        Component::CurDir => {}
        Component::ParentDir => {
          lexical.pop();
        }
        other => lexical.push(other),
      }
    }
    let root = std::fs::canonicalize(&self.root).ok()?;
    for base in [&self.root, &root] {
      if let Ok(rest) = lexical.strip_prefix(base) {
        return Some(normalise_components(rest.components()).ok()?.join("/"));
      }
    }
    let mut ancestor = lexical.as_path();
    loop {
      if ancestor.exists() && std::fs::canonicalize(ancestor).ok().as_ref() == Some(&root) {
        let rest = lexical.strip_prefix(ancestor).ok()?;
        return Some(normalise_components(rest.components()).ok()?.join("/"));
      }
      ancestor = ancestor.parent()?;
    }
  }

  /// Write the files under `paths` at `commit` into `dest`, keeping their
  /// repository-relative layout, plus the ignore files of every directory
  /// above them. Symlinks and submodules are left out: a walk skips the
  /// first and finds nothing in the second, so leaving them out answers
  /// the way a checkout does. An empty `paths` means the whole tree.
  pub fn materialize(&self, commit: &str, paths: &[String], dest: &Path) -> Result<usize, String> {
    let whole = paths.is_empty() || paths.iter().any(|p| p.is_empty());
    let mut extra: Vec<String> = Vec::new();
    if !whole {
      for p in paths {
        for dir in ancestors(p) {
          for name in IGNORE_FILES {
            extra.push(if dir.is_empty() {
              name.to_string()
            } else {
              format!("{dir}/{name}")
            });
          }
        }
      }
      extra.sort();
      extra.dedup();
    }
    // Pathspecs ride the command line, which Windows caps at 32 KiB. Past a
    // modest budget (a shell-expanded glob of a few hundred files), one
    // listing of the whole tree filtered here costs less than failing.
    let budget: usize = paths.iter().chain(&extra).map(|p| p.len() + 1).sum();
    let mut entries = if whole || budget > PATHSPEC_BUDGET {
      let all = self.ls_tree(commit, &[], true)?;
      all
        .into_iter()
        .filter(|e| {
          whole
            || paths.iter().any(|p| under(&e.path, p))
            || IGNORE_FILES
              .iter()
              .any(|n| e.path.rsplit('/').next() == Some(n))
        })
        .collect()
    } else {
      let mut e = self.ls_tree(commit, paths, true)?;
      e.extend(self.ls_tree(commit, &extra, false)?);
      e
    };
    entries.retain(TreeEntry::is_file);
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    entries.dedup_by(|a, b| a.path == b.path);
    let oids: Vec<String> = entries.iter().map(|e| e.oid.clone()).collect();
    // Each file is written as git hands it over: a revision of a large tree
    // is never held in memory whole.
    let mut written = 0;
    self.read_blobs_with(&oids, |i, blob| {
      // Every id came out of the tree: one git cannot hand over is a broken
      // or partial object store, and a mirror without it would answer for
      // a revision that has the file as if it had not.
      let Some(bytes) = blob else {
        return Err(format!(
          "git cannot read {} (blob {})",
          entries[i].path, entries[i].oid
        ));
      };
      let Some(target) = safe_join(dest, &entries[i].path) else {
        return Ok(());
      };
      if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
      }
      std::fs::write(&target, bytes).map_err(|e| format!("{}: {e}", target.display()))?;
      written += 1;
      Ok(())
    })?;
    // The `ignore` crate applies `.gitignore` only inside a repository,
    // which it recognises by a `.git` entry; without one the mirror would
    // walk files a checkout's walk skips.
    std::fs::create_dir_all(dest.join(".git")).map_err(|e| format!("{}: {e}", dest.display()))?;
    Ok(written)
  }
}

/// `git ls-tree -z` output as entries; a name that is not UTF-8 is left out.
fn parse_ls_tree(out: &[u8]) -> Vec<TreeEntry> {
  let mut entries = Vec::new();
  for record in out.split(|b| *b == 0) {
    if record.is_empty() {
      continue;
    }
    let Some(tab) = record.iter().position(|b| *b == b'\t') else {
      continue;
    };
    let meta = String::from_utf8_lossy(&record[..tab]);
    // A name that is not UTF-8 has no faithful spelling in the paths this
    // crate passes around; a lossy one could merge it with another file.
    let Ok(path) = String::from_utf8(record[tab + 1..].to_vec()) else {
      continue;
    };
    let mut parts = meta.split(' ');
    let (Some(mode), Some(kind), Some(oid)) = (parts.next(), parts.next(), parts.next()) else {
      continue;
    };
    entries.push(TreeEntry {
      mode: mode.to_string(),
      kind: kind.to_string(),
      oid: oid.to_string(),
      path,
    });
  }
  entries
}

/// `a/b/c` → `["", "a", "a/b"]`: the directories that hold `path`, top first.
fn ancestors(path: &str) -> Vec<String> {
  let mut out = vec![String::new()];
  let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
  for i in 1..parts.len() {
    out.push(parts[..i].join("/"));
  }
  out
}

fn normalise_components<'a>(
  components: impl Iterator<Item = Component<'a>>,
) -> Result<Vec<String>, ()> {
  let mut parts: Vec<String> = Vec::new();
  for c in components {
    match c {
      Component::CurDir => {}
      Component::ParentDir => {
        parts.pop().ok_or(())?;
      }
      Component::Normal(s) => parts.push(s.to_string_lossy().into_owned()),
      Component::RootDir | Component::Prefix(_) => return Err(()),
    }
  }
  Ok(parts)
}

/// `dest/<rel>`, refusing a repository path that would climb out of `dest`
/// (git refuses to create one too; this keeps a crafted tree from writing
/// anywhere else through us).
fn safe_join(dest: &Path, rel: &str) -> Option<PathBuf> {
  let mut out = dest.to_path_buf();
  for part in rel.split('/') {
    // `\` and `:` are ordinary filename characters on Unix, and a drive
    // or a separator on Windows.
    let unsafe_here = cfg!(windows) && (part.contains('\\') || part.contains(':'));
    if part.is_empty() || part == "." || part == ".." || unsafe_here {
      return None;
    }
    out.push(part);
  }
  Some(out)
}

/// Whether `path` is `prefix` or lies under it (`""` holds everything).
fn under(path: &str, prefix: &str) -> bool {
  prefix.is_empty()
    || path == prefix
    || (path.starts_with(prefix) && path.as_bytes().get(prefix.len()) == Some(&b'/'))
}

#[cfg(test)]
pub(crate) mod test_repo {
  //! A throwaway repository for tests: fixed author, fixed dates, no
  //! user configuration.

  use std::path::{Path, PathBuf};
  use std::process::Command;

  /// Git's repository-locating variables (`git rev-parse --local-env-vars`).
  /// A test run from a git hook inherits them, and they would point git at
  /// the hook's repository instead of the fixture: its index included.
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

  /// `c` with none of [`LOCAL_ENV`]: git finds the repository from its
  /// directory, as a test means it to.
  pub fn isolate(c: &mut Command) {
    for v in LOCAL_ENV {
      c.env_remove(v);
    }
  }

  pub struct TestRepo {
    pub dir: tempfile::TempDir,
    clock: std::cell::Cell<u64>,
  }

  impl TestRepo {
    pub fn new() -> Self {
      let dir = tempfile::tempdir().unwrap();
      let r = TestRepo {
        dir,
        clock: std::cell::Cell::new(1_700_000_000),
      };
      // `--template=`: none of the developer's template hooks in the fixture.
      r.git(&["init", "-q", "-b", "main", "--template="]);
      let head = std::fs::read_to_string(r.path().join(".git/HEAD")).unwrap();
      assert_eq!(
        head.trim(),
        "ref: refs/heads/main",
        "the fixture is its own repository"
      );
      r
    }

    pub fn path(&self) -> &Path {
      self.dir.path()
    }

    pub fn git(&self, args: &[&str]) -> String {
      let t = self.clock.get();
      let date = format!("{t} +0000");
      let mut c = Command::new("git");
      isolate(&mut c);
      let out = c
        .current_dir(self.path())
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
          "GIT_CONFIG_GLOBAL",
          if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_AUTHOR_NAME", "Ada")
        .env("GIT_AUTHOR_EMAIL", "ada@example.com")
        .env("GIT_COMMITTER_NAME", "Ada")
        .env("GIT_COMMITTER_EMAIL", "ada@example.com")
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date)
        .output()
        .unwrap();
      assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
      );
      String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    pub fn write(&self, rel: &str, text: &str) -> PathBuf {
      let p = self.path().join(rel);
      std::fs::create_dir_all(p.parent().unwrap()).unwrap();
      std::fs::write(&p, text).unwrap();
      p
    }

    /// Stage everything and commit; returns the new commit's id.
    pub fn commit(&self, message: &str) -> String {
      self.clock.set(self.clock.get() + 60);
      self.git(&["add", "-A"]);
      self.git(&["commit", "-q", "--allow-empty", "-m", message]);
      self.git(&["rev-parse", "HEAD"])
    }
  }
}

#[cfg(test)]
mod tests {
  use super::test_repo::TestRepo;
  use super::*;

  #[test]
  fn reads_files_and_trees_at_a_commit() {
    let r = TestRepo::new();
    r.write("src/a.rs", "fn a() {}\n");
    r.write("src/deep/b.rs", "fn b() {}\n");
    let first = r.commit("one");
    r.write("src/a.rs", "fn a2() {}\n");
    r.commit("two");

    let repo = Repo::discover(r.path()).unwrap();
    assert_eq!(repo.prefix, "");
    let c = repo.resolve_commit(&first).unwrap();
    assert_eq!(c, first);
    assert!(repo.resolve_commit("no-such-branch").is_none());
    assert_eq!(repo.read_file(&c, "src/a.rs").unwrap(), b"fn a() {}\n");
    assert!(repo.read_file(&c, "src/missing.rs").is_none());

    let files = repo.ls_tree(&c, &["src".to_string()], true).unwrap();
    let paths: Vec<&str> = files.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(paths, ["src/a.rs", "src/deep/b.rs"]);
    let top = repo.ls_tree(&c, &["src".to_string()], false).unwrap();
    assert_eq!(top.len(), 1);
    assert_eq!(top[0].kind, "tree");
  }

  #[test]
  fn read_blobs_keeps_one_answer_per_name() {
    let r = TestRepo::new();
    r.write("a b.txt", "spaced\n");
    r.write("c.txt", "plain\n");
    #[cfg(unix)]
    r.write("line\nbreak.txt", "broken\n");
    let c = r.commit("one");
    let repo = Repo::discover(r.path()).unwrap();
    #[allow(unused_mut)]
    let mut specs = vec![
      format!("{c}:a b.txt"),
      format!("{c}:nope.txt"),
      format!("{c}:bad\nname"),
      format!("{c}:c.txt"),
      c.clone(),
    ];
    #[cfg(unix)]
    specs.push(format!("{c}:line\nbreak.txt"));
    let got = repo.read_blobs(&specs).unwrap();
    assert_eq!(got[0].as_deref(), Some(&b"spaced\n"[..]));
    assert!(got[1].is_none());
    assert!(got[2].is_none());
    assert_eq!(got[3].as_deref(), Some(&b"plain\n"[..]));
    assert!(got[4].is_none(), "a commit is not a blob");
    #[cfg(unix)]
    assert_eq!(got[5].as_deref(), Some(&b"broken\n"[..]));
  }

  #[test]
  fn materialize_fails_on_a_blob_git_cannot_read() {
    let r = TestRepo::new();
    r.write("a.rs", "fn a() {}\n");
    r.write("b.rs", "fn b() {}\n");
    let c = r.commit("one");
    let oid = r.git(&["rev-parse", &format!("{c}:b.rs")]);
    let loose = r
      .path()
      .join(".git/objects")
      .join(&oid[..2])
      .join(&oid[2..]);
    std::fs::remove_file(loose).unwrap();
    let repo = Repo::discover(r.path()).unwrap();
    let dest = tempfile::tempdir().unwrap();
    let err = repo.materialize(&c, &[], dest.path()).unwrap_err();
    assert!(err.contains("b.rs") && err.contains(&oid), "{err}");
  }

  #[test]
  fn repo_rel_reads_a_relative_path_against_the_directory_found_from() {
    let r = TestRepo::new();
    r.write("src/x/a.rs", "");
    r.commit("one");
    let repo = Repo::discover(&r.path().join("src")).unwrap();
    assert_eq!(repo.prefix, "src/");
    assert_eq!(repo.repo_rel(Path::new("x/a.rs")).unwrap(), "src/x/a.rs");
    assert_eq!(repo.repo_rel(Path::new("./x/../y.rs")).unwrap(), "src/y.rs");
    assert_eq!(repo.repo_rel(Path::new("..")).unwrap(), "");
    assert!(repo.repo_rel(Path::new("../..")).is_none());
    let abs = r.path().join("src").join("gone").join("z.rs");
    assert_eq!(repo.repo_rel(&abs).unwrap(), "src/gone/z.rs");
  }

  #[test]
  fn materialize_writes_the_paths_and_the_ignore_files_above_them() {
    let r = TestRepo::new();
    r.write(".gitignore", "gen/\n");
    r.write("src/.ast-bro-ignore", "skip.rs\n");
    r.write("src/a.rs", "fn a() {}\n");
    r.write("other/b.rs", "fn b() {}\n");
    let c = r.commit("one");
    let repo = Repo::discover(r.path()).unwrap();
    let dest = tempfile::tempdir().unwrap();
    repo
      .materialize(&c, &["src/a.rs".to_string()], dest.path())
      .unwrap();
    assert!(dest.path().join("src/a.rs").is_file());
    assert!(dest.path().join(".gitignore").is_file());
    assert!(dest.path().join("src/.ast-bro-ignore").is_file());
    assert!(!dest.path().join("other/b.rs").exists());
    assert!(dest.path().join(".git").is_dir());
  }

  #[test]
  fn ancestors_lists_the_directories_above_a_path() {
    assert_eq!(ancestors("a/b/c.rs"), ["", "a", "a/b"]);
    assert_eq!(ancestors("c.rs"), [""]);
  }

  #[test]
  fn safe_join_refuses_to_climb() {
    let d = Path::new("/tmp/x");
    assert!(safe_join(d, "a/../b").is_none());
    assert!(safe_join(d, "../b").is_none());
    assert_eq!(safe_join(d, "a/b").unwrap(), Path::new("/tmp/x/a/b"));
  }
}
