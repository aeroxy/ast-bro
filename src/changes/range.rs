//! The two sides of a comparison and what git says changed between them.

use crate::git::{Repo, EMPTY_TREE};

/// One side of a comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Side {
  /// A commit, by full object id.
  Commit(String),
  /// The index (`--staged`).
  Index,
  /// The working tree, untracked files included.
  Worktree,
  /// Nothing: the base of a range that starts at a root commit, or of a
  /// repository with no commit yet.
  Empty,
}

/// A comparison, resolved: which two sides, and how to name them.
#[derive(Debug, Clone)]
pub struct Range {
  pub base: Side,
  pub head: Side,
  /// The range as the caller wrote it (`4.7.1..4.7.2`), or a description
  /// of the default one.
  pub spec: String,
  /// `578264a..1bc6eb1`, `HEAD (abbf490) → working tree`.
  pub label: String,
}

impl Range {
  /// The base as git names it in a diff.
  fn base_ref(&self) -> &str {
    match &self.base {
      Side::Commit(c) => c,
      _ => EMPTY_TREE,
    }
  }

  /// The head commit, when the head is one.
  pub fn head_commit(&self) -> Option<&str> {
    match &self.head {
      Side::Commit(c) => Some(c),
      _ => None,
    }
  }

  /// The base commit, when the base is one.
  pub fn base_commit(&self) -> Option<&str> {
    match &self.base {
      Side::Commit(c) => Some(c),
      _ => None,
    }
  }

  /// `git diff` arguments selecting the two sides.
  fn diff_sides(&self) -> Vec<String> {
    let mut v = Vec::new();
    match &self.head {
      Side::Index => {
        v.push("--cached".to_string());
        v.push(self.base_ref().to_string());
      }
      Side::Worktree => v.push(self.base_ref().to_string()),
      Side::Commit(h) => {
        v.push(self.base_ref().to_string());
        v.push(h.clone());
      }
      Side::Empty => v.push(self.base_ref().to_string()),
    }
    v
  }
}

/// Resolve what the caller asked to compare.
///
/// No range compares the working tree with `HEAD` (what an agent checks
/// after its own edit), `staged` the index with `HEAD`. A range is read the
/// way git reads one: `A..B`, `A...B` (from the merge base), `R^!` (the
/// commit `R` alone); one ref `R` means `R...HEAD`, what a branch changed
/// since it left `R`.
pub fn resolve(repo: &Repo, spec: Option<&str>, staged: bool) -> Result<Range, String> {
  let head_now = repo.resolve_commit("HEAD");
  let short = |c: &str| repo.short(c);
  let commit = |r: &str| -> Result<String, String> {
    repo
      .resolve_commit(r)
      .ok_or_else(|| format!("unknown revision: {r} (no commit by that name in this repository)"))
  };
  let Some(spec) = spec else {
    let base = match &head_now {
      Some(h) => Side::Commit(h.clone()),
      None => Side::Empty,
    };
    let base_label = match &head_now {
      Some(h) => format!("HEAD ({})", short(h)),
      None => "an empty repository".to_string(),
    };
    let (head, what) = if staged {
      (Side::Index, "the index")
    } else {
      (Side::Worktree, "the working tree")
    };
    return Ok(Range {
      base,
      head,
      spec: if staged { "--staged" } else { "HEAD" }.to_string(),
      label: format!("{base_label} → {what}"),
    });
  };
  if staged {
    return Err("--staged compares the index with HEAD; a range names its own two sides".into());
  }
  let (base, head) = if let Some((a, b)) = spec.split_once("...") {
    let a = commit(if a.is_empty() { "HEAD" } else { a })?;
    let b = commit(if b.is_empty() { "HEAD" } else { b })?;
    (Side::Commit(repo.merge_base(&a, &b)?), Side::Commit(b))
  } else if let Some((a, b)) = spec.split_once("..") {
    let a = commit(if a.is_empty() { "HEAD" } else { a })?;
    let b = commit(if b.is_empty() { "HEAD" } else { b })?;
    (Side::Commit(a), Side::Commit(b))
  } else if let Some(r) = spec.strip_suffix("^!") {
    let c = commit(r)?;
    let base = match repo.parent(&c) {
      Some(p) => Side::Commit(p),
      None => Side::Empty,
    };
    (base, Side::Commit(c))
  } else {
    let r = commit(spec)?;
    let h = head_now
      .clone()
      .ok_or_else(|| "HEAD names no commit yet".to_string())?;
    (Side::Commit(repo.merge_base(&r, &h)?), Side::Commit(h))
  };
  let name = |s: &Side| match s {
    Side::Commit(c) => short(c),
    _ => "(empty)".to_string(),
  };
  Ok(Range {
    label: format!("{}..{}", name(&base), name(&head)),
    base,
    head,
    spec: spec.to_string(),
  })
}

/// How git says a file changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileStatus {
  Added,
  Deleted,
  Modified,
  Renamed,
  Copied,
  /// A file became a symlink or the other way round.
  TypeChanged,
}

impl FileStatus {
  pub fn as_str(self) -> &'static str {
    match self {
      Self::Added => "added",
      Self::Deleted => "deleted",
      Self::Modified => "modified",
      Self::Renamed => "renamed",
      Self::Copied => "copied",
      Self::TypeChanged => "typechanged",
    }
  }
}

/// One file that changed between the two sides.
#[derive(Debug, Clone)]
pub struct FileChange {
  pub status: FileStatus,
  /// The path at the base, for a file that existed there.
  pub old_path: Option<String>,
  /// The path at the head, for a file that exists there.
  pub new_path: Option<String>,
  /// Lines added and removed; `None` for a binary file.
  pub insertions: Option<usize>,
  pub deletions: Option<usize>,
  /// The hunks of `git diff -U0`, each side's line range inclusive and
  /// `None` where the hunk only adds (no base lines) or only removes.
  pub hunks: Vec<Hunk>,
}

/// One hunk: the lines it removes at the base and adds at the head.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hunk {
  pub base: Option<(usize, usize)>,
  pub head: Option<(usize, usize)>,
}

impl FileChange {
  /// The path the file is known by: the head's, or the base's when deleted.
  pub fn path(&self) -> &str {
    self
      .new_path
      .as_deref()
      .or(self.old_path.as_deref())
      .unwrap_or("")
  }
}

/// The files that changed between the two sides of `range`, under `paths`
/// (repository-relative; empty for the whole tree).
pub fn changed_files(
  repo: &Repo,
  range: &Range,
  paths: &[String],
) -> Result<Vec<FileChange>, String> {
  let sides = range.diff_sides();
  let mut common: Vec<String> = vec!["-M".into(), "--no-ext-diff".into(), "--no-textconv".into()];
  common.extend(sides);
  let with = |extra: &[&str]| -> Vec<String> {
    let mut a: Vec<String> = vec!["diff".into()];
    a.extend(extra.iter().map(|s| s.to_string()));
    a.extend(common.iter().cloned());
    a.push("--".into());
    a.extend(paths.iter().cloned());
    a
  };
  let run = |args: Vec<String>| -> Result<Vec<u8>, String> {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    repo.run(&refs)
  };

  // The three listings come out of one diff queue in one order, so they
  // are matched up by position: the patch's file headers are never parsed,
  // which is what a path with a space or a removed line reading `--- x`
  // would otherwise break.
  let status = run(with(&["-z", "--name-status"]))?;
  let mut files = parse_name_status(&status);
  let numstat = run(with(&["-z", "--numstat"]))?;
  let counts = parse_numstat(&numstat);
  let hunks = run(with(&["-U0", "--no-color"]))?;
  let lines = parse_hunks(&hunks);
  if counts.len() == files.len() {
    for (f, (ins, del)) in files.iter_mut().zip(counts) {
      f.insertions = ins;
      f.deletions = del;
    }
  }
  if lines.len() == files.len() {
    for (f, hunks) in files.iter_mut().zip(lines) {
      f.hunks = hunks;
    }
  }

  // The working tree holds files git does not track yet; they are part of
  // the change an agent just made.
  if range.head == Side::Worktree {
    let mut args: Vec<&str> = vec!["ls-files", "-z", "--others", "--exclude-standard", "--"];
    args.extend(paths.iter().map(String::as_str));
    let out = repo.run(&args)?;
    for p in out.split(|b| *b == 0).filter(|p| !p.is_empty()) {
      let path = String::from_utf8_lossy(p).into_owned();
      let n = std::fs::read(repo.root.join(&path))
        .ok()
        .filter(|b| !b.contains(&0))
        .map(|b| line_count(&b));
      files.push(FileChange {
        status: FileStatus::Added,
        old_path: None,
        new_path: Some(path),
        insertions: n,
        deletions: n.map(|_| 0),
        hunks: n
          .filter(|n| *n > 0)
          .map(|n| {
            vec![Hunk {
              base: None,
              head: Some((1, n)),
            }]
          })
          .unwrap_or_default(),
      });
    }
  }
  files.sort_by(|a, b| a.path().cmp(b.path()));
  Ok(files)
}

fn line_count(bytes: &[u8]) -> usize {
  if bytes.is_empty() {
    return 0;
  }
  bytes.iter().filter(|b| **b == b'\n').count() + usize::from(!bytes.ends_with(b"\n"))
}

/// The content of `path` on one side, or `None` where it does not exist.
pub fn read_side(repo: &Repo, side: &Side, path: &str) -> Option<Vec<u8>> {
  match side {
    Side::Commit(c) => repo.read_file(c, path),
    Side::Index => repo.read_blobs(&[format!(":{path}")]).ok()?.pop().flatten(),
    Side::Worktree => std::fs::read(repo.root.join(path)).ok(),
    Side::Empty => None,
  }
}

/// `git diff -z --name-status`: `M\0path\0`, or `R100\0old\0new\0`.
fn parse_name_status(out: &[u8]) -> Vec<FileChange> {
  let fields: Vec<String> = out
    .split(|b| *b == 0)
    .map(|f| String::from_utf8_lossy(f).into_owned())
    .collect();
  let mut files = Vec::new();
  let mut i = 0;
  while i < fields.len() {
    let code = &fields[i];
    if code.is_empty() {
      i += 1;
      continue;
    }
    let letter = code.chars().next().unwrap_or('M');
    let two_paths = matches!(letter, 'R' | 'C');
    let (old, new) = if two_paths {
      let o = fields.get(i + 1).cloned();
      let n = fields.get(i + 2).cloned();
      i += 3;
      (o, n)
    } else {
      let p = fields.get(i + 1).cloned();
      i += 2;
      (p.clone(), p)
    };
    let status = match letter {
      'A' => FileStatus::Added,
      'D' => FileStatus::Deleted,
      'R' => FileStatus::Renamed,
      'C' => FileStatus::Copied,
      'T' => FileStatus::TypeChanged,
      _ => FileStatus::Modified,
    };
    files.push(FileChange {
      status,
      old_path: if status == FileStatus::Added {
        None
      } else {
        old
      },
      new_path: if status == FileStatus::Deleted {
        None
      } else {
        new
      },
      insertions: None,
      deletions: None,
      hunks: Vec::new(),
    });
  }
  files
}

/// `git diff -z --numstat`, one entry per file in diff order: `add\tdel\tpath\0`,
/// or for a rename `add\tdel\t\0old\0new\0`. A binary file counts as `-`.
fn parse_numstat(out: &[u8]) -> Vec<(Option<usize>, Option<usize>)> {
  let fields: Vec<String> = out
    .split(|b| *b == 0)
    .map(|f| String::from_utf8_lossy(f).into_owned())
    .collect();
  let mut counts = Vec::new();
  let mut i = 0;
  while i < fields.len() {
    let mut parts = fields[i].splitn(3, '\t');
    let (Some(add), Some(del), Some(path)) = (parts.next(), parts.next(), parts.next()) else {
      i += 1;
      continue;
    };
    let n = |s: &str| s.parse::<usize>().ok();
    counts.push((n(add), n(del)));
    // A rename's paths follow as two fields of their own.
    i += if path.is_empty() { 3 } else { 1 };
  }
  counts
}

/// `git diff -U0`, one entry per `diff --git` block in diff order: the
/// hunks its headers name.
fn parse_hunks(out: &[u8]) -> Vec<Vec<Hunk>> {
  let text = String::from_utf8_lossy(out);
  let mut files: Vec<Vec<Hunk>> = Vec::new();
  for line in text.lines() {
    if line.starts_with("diff --git ") {
      files.push(Vec::new());
      continue;
    }
    // Content lines start with `+`, `-`, ` ` or `\`, so only a header can
    // start with `@@ -`.
    let Some(rest) = line.strip_prefix("@@ -") else {
      continue;
    };
    let Some(entry) = files.last_mut() else {
      continue;
    };
    let mut it = rest.split(' ');
    let (Some(old), Some(new)) = (it.next(), it.next()) else {
      continue;
    };
    let span = |s: &str| -> Option<(usize, usize)> {
      let (start, len) = match s.split_once(',') {
        Some((a, b)) => (a.parse::<usize>().ok()?, b.parse::<usize>().ok()?),
        None => (s.parse::<usize>().ok()?, 1),
      };
      (len > 0).then(|| (start, start + len - 1))
    };
    entry.push(Hunk {
      base: span(old),
      head: new.strip_prefix('+').and_then(span),
    });
  }
  files
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::git::test_repo::TestRepo;

  #[test]
  fn name_status_reads_renames_and_plain_entries() {
    let out = b"M\0src/a.rs\0R087\0old.rs\0new.rs\0D\0gone.rs\0A\0fresh.rs\0";
    let files = parse_name_status(out);
    assert_eq!(files.len(), 4);
    assert_eq!(files[1].status, FileStatus::Renamed);
    assert_eq!(files[1].old_path.as_deref(), Some("old.rs"));
    assert_eq!(files[1].new_path.as_deref(), Some("new.rs"));
    assert_eq!(files[2].new_path, None);
    assert_eq!(files[3].old_path, None);
  }

  #[test]
  fn numstat_reads_renames_and_binaries() {
    let out = b"3\t1\tsrc/a.rs\0-\t-\timg.png\x002\t0\t\0old.rs\0new.rs\0";
    let c = parse_numstat(out);
    assert_eq!(
      c,
      vec![(Some(3), Some(1)), (None, None), (Some(2), Some(0))]
    );
  }

  #[test]
  fn hunks_read_both_sides_and_skip_empty_spans() {
    // The second file removes a line reading `-- x`, which shows as `--- x`.
    let out = b"diff --git a/x.rs b/x.rs\n--- a/x.rs\n+++ b/x.rs\n@@ -3,2 +3,0 @@\n-a\n-b\n@@ -10 +8,3 @@ fn f\n-c\n+d\n+e\n+f\ndiff --git a/q.sql b/q.sql\n--- a/q.sql\n+++ b/q.sql\n@@ -1 +0,0 @@\n--- x\n";
    let h = parse_hunks(out);
    assert_eq!(h.len(), 2);
    assert_eq!(
      h[0],
      vec![
        Hunk {
          base: Some((3, 4)),
          head: None
        },
        Hunk {
          base: Some((10, 10)),
          head: Some((8, 10))
        }
      ]
    );
    assert_eq!(
      h[1],
      vec![Hunk {
        base: Some((1, 1)),
        head: None
      }]
    );
  }

  #[test]
  fn ranges_read_the_way_git_reads_them() {
    let r = TestRepo::new();
    r.write("a.rs", "fn a() {}\n");
    let one = r.commit("one");
    r.write("a.rs", "fn a() { 1 }\n");
    let two = r.commit("two");
    let repo = Repo::discover(r.path()).unwrap();

    let rg = resolve(&repo, Some(&format!("{one}..{two}")), false).unwrap();
    assert_eq!(rg.base, Side::Commit(one.clone()));
    assert_eq!(rg.head, Side::Commit(two.clone()));
    let rg = resolve(&repo, Some("HEAD^!"), false).unwrap();
    assert_eq!(rg.base, Side::Commit(one.clone()));
    let rg = resolve(&repo, Some(&one), false).unwrap();
    assert_eq!(
      (rg.base, rg.head),
      (Side::Commit(one.clone()), Side::Commit(two.clone()))
    );
    let rg = resolve(&repo, Some(&format!("{one}^!")), false).unwrap();
    assert_eq!(
      rg.base,
      Side::Empty,
      "a root commit's base is the empty tree"
    );
    let rg = resolve(&repo, None, false).unwrap();
    assert_eq!(rg.head, Side::Worktree);
    assert!(resolve(&repo, Some("nope"), false).is_err());
    assert!(resolve(&repo, Some("HEAD"), true).is_err());
  }

  #[test]
  fn changed_files_include_untracked_ones_in_the_working_tree() {
    let r = TestRepo::new();
    r.write("a.rs", "fn a() {}\n");
    r.write("b.rs", "fn b() {}\n");
    r.commit("one");
    r.write("a.rs", "fn a() {}\nfn a2() {}\n");
    std::fs::remove_file(r.path().join("b.rs")).unwrap();
    r.write("c.rs", "fn c() {}\n");
    let repo = Repo::discover(r.path()).unwrap();
    let rg = resolve(&repo, None, false).unwrap();
    let files = changed_files(&repo, &rg, &[]).unwrap();
    let got: Vec<(&str, FileStatus)> = files.iter().map(|f| (f.path(), f.status)).collect();
    assert_eq!(
      got,
      [
        ("a.rs", FileStatus::Modified),
        ("b.rs", FileStatus::Deleted),
        ("c.rs", FileStatus::Added)
      ]
    );
    assert_eq!(files[0].hunks[0].head, Some((2, 2)));
    assert_eq!(files[0].insertions, Some(1));
    assert_eq!(files[2].hunks[0].head, Some((1, 1)));
  }
}
