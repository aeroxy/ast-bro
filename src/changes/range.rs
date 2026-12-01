//! The two sides of a comparison and what git says changed between them.

use crate::git::Repo;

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
  /// `git diff` arguments selecting the two sides.
  fn diff_sides(&self, repo: &Repo) -> Vec<String> {
    let base = match &self.base {
      Side::Commit(c) => c.clone(),
      // A root commit's base, in the repository's own object format.
      _ => repo.empty_tree(),
    };
    let mut v = Vec::new();
    match &self.head {
      Side::Index => {
        v.push("--cached".to_string());
        v.push(base);
      }
      Side::Commit(h) => {
        v.push(base);
        v.push(h.clone());
      }
      Side::Worktree | Side::Empty => v.push(base),
    }
    v
  }
}

/// Resolve what the caller asked to compare.
///
/// No range compares the working tree with `HEAD` (what an agent checks
/// after its own edit), `staged` the index with `HEAD`. A range is read the
/// way git reads one: `A..B`, `A...B` (from the merge base). `R^!` is the
/// commit `R` against its first parent, a merge too (git would show a
/// combined diff); one ref `R` means `R...HEAD`, what a branch changed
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
  /// A path with an unresolved merge conflict.
  Unmerged,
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
      Self::Unmerged => "unmerged",
    }
  }
}

/// One file that changed between the two sides.
#[derive(Debug, Clone)]
pub struct FileChange {
  pub status: FileStatus,
  /// Git's file modes at the base and the head (`100644`, `120000` for a
  /// symlink, `160000` for a submodule); empty where the file is absent.
  pub old_mode: String,
  pub new_mode: String,
  /// The blob ids git listed, so each side is read as listed rather than
  /// as it may be a moment later. All zeros for a working-tree file git
  /// has not hashed, which is then read from disk.
  pub old_oid: String,
  pub new_oid: String,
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

/// What a mode makes a file, when it is not a file to parse: a symlink's
/// text is a path, and a submodule's is a commit.
fn special_kind(mode: &str) -> Option<&'static str> {
  match mode {
    "120000" => Some("symlink"),
    "160000" => Some("submodule"),
    _ => None,
  }
}

impl FileChange {
  /// What the file is at the base, when not a file to parse there.
  pub fn base_special(&self) -> Option<&'static str> {
    special_kind(&self.old_mode)
  }

  /// What the file is at the head, when not a file to parse there.
  pub fn head_special(&self) -> Option<&'static str> {
    special_kind(&self.new_mode)
  }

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
  // The listing and the hunks are two calls, matched up by position: the
  // patch's file headers are never parsed, which is what a path with a
  // space or a removed line reading `--- x` would otherwise break. The two
  // only line up when the tree did not change between them, so a listing
  // that disagrees with its hunks is read again.
  for _ in 0..3 {
    if let Some(files) = listing(repo, range, paths)? {
      return Ok(files);
    }
  }
  Err("the files changed while they were being compared; run it again".to_string())
}

/// One consistent listing, or `None` when the hunks do not line up with it.
fn listing(
  repo: &Repo,
  range: &Range,
  paths: &[String],
) -> Result<Option<Vec<FileChange>>, String> {
  let mut common: Vec<String> = vec![
    "-M".into(),
    "--no-ext-diff".into(),
    "--no-textconv".into(),
    "--no-abbrev".into(),
    // `diff.submodule=log` would print a submodule as a summary rather
    // than a `diff --git` block, and every listing would disagree with
    // its hunks.
    "--submodule=short".into(),
  ];
  common.extend(range.diff_sides(repo));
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

  // Status, modes and blob ids, and the line counts, from one call.
  let raw = run(with(&["-z", "--raw", "--numstat"]))?;
  let (mut files, counts, representable) = parse_raw_numstat(&raw);
  if counts.len() != files.len() {
    return Ok(None);
  }
  for (f, (ins, del)) in files.iter_mut().zip(counts) {
    f.insertions = ins;
    f.deletions = del;
  }
  let patch = run(with(&["-U0", "--inter-hunk-context=0", "--no-color"]))?;
  let blocks = parse_hunks(&patch);
  // A file that changed type prints as two patches (the old file deleted,
  // the new one added) and an unmerged one as none.
  let expected: usize = files
    .iter()
    .map(|f| match f.status {
      FileStatus::TypeChanged => 2,
      FileStatus::Unmerged => 0,
      _ => 1,
    })
    .sum();
  if blocks.len() != expected {
    return Ok(None);
  }
  let mut blocks = blocks.into_iter();
  for f in &mut files {
    match f.status {
      FileStatus::TypeChanged => {
        let gone = blocks.next().unwrap_or_default();
        let came = blocks.next().unwrap_or_default();
        f.hunks = gone.into_iter().chain(came).collect();
      }
      FileStatus::Unmerged => {}
      _ => f.hunks = blocks.next().unwrap_or_default(),
    }
  }
  // A path that is not UTF-8 has no faithful spelling in the strings this
  // crate passes around; it is left out only now, once the counts and the
  // hunks have lined up with every record git listed.
  let mut keep = representable.into_iter();
  files.retain(|_| keep.next().unwrap_or(false));

  // The working tree holds files git does not track yet; they are part of
  // the change an agent just made.
  if range.head == Side::Worktree {
    let mut args: Vec<&str> = vec!["ls-files", "-z", "--others", "--exclude-standard", "--"];
    args.extend(paths.iter().map(String::as_str));
    let out = repo.run(&args)?;
    // A file HEAD has and the index dropped (`git rm --cached`) is listed
    // by both: git's own `diff HEAD` calls it deleted, and so does this. A
    // rename's old path is not such a file: a new one there is new.
    let deleted: std::collections::HashSet<String> = files
      .iter()
      .filter(|f| f.status == FileStatus::Deleted)
      .map(|f| f.path().to_string())
      .collect();
    for p in out.split(|b| *b == 0).filter(|p| !p.is_empty()) {
      let Ok(path) = String::from_utf8(p.to_vec()) else {
        continue;
      };
      // A nested repository nobody added is listed as `dir/`: not a file.
      if deleted.contains(&path) || path.ends_with('/') {
        continue;
      }
      let full = repo.root.join(&path);
      let link = std::fs::symlink_metadata(&full)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false);
      let n = if link {
        None
      } else {
        crate::file_filter::read_regular(&full)
          .ok()
          .filter(|b| !b.contains(&0))
          .map(|b| line_count(&b))
      };
      files.push(FileChange {
        status: FileStatus::Added,
        old_mode: String::new(),
        new_mode: if link { "120000" } else { "100644" }.to_string(),
        old_oid: String::new(),
        new_oid: ZERO_OID.to_string(),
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
  Ok(Some(files))
}

/// The id git gives a working-tree file it has not hashed.
pub const ZERO_OID: &str = "0000000000000000000000000000000000000000";

/// Whether `oid` is git's placeholder for "not hashed" (any length).
pub fn is_zero_oid(oid: &str) -> bool {
  !oid.is_empty() && oid.bytes().all(|b| b == b'0')
}

fn line_count(bytes: &[u8]) -> usize {
  if bytes.is_empty() {
    return 0;
  }
  bytes.iter().filter(|b| **b == b'\n').count() + usize::from(!bytes.ends_with(b"\n"))
}

/// Lines added and removed per file, `None` for a binary one.
type LineCounts = Vec<(Option<usize>, Option<usize>)>;

/// `git diff -z --raw --numstat`: the raw records (`:<old mode> <new mode>
/// <old id> <new id> <status>\0<path>\0`, two paths for a rename or copy)
/// and then the numstat ones (`<add>\t<del>\t<path>\0`, or for a rename
/// `<add>\t<del>\t\0<old>\0<new>\0`; a binary file counts as `-`), both in
/// diff order.
fn parse_raw_numstat(out: &[u8]) -> (Vec<FileChange>, LineCounts, Vec<bool>) {
  let raw: Vec<&[u8]> = out.split(|b| *b == 0).collect();
  let fields: Vec<String> = raw
    .iter()
    .map(|f| String::from_utf8_lossy(f).into_owned())
    .collect();
  let utf8 = |i: usize| raw.get(i).is_none_or(|f| std::str::from_utf8(f).is_ok());
  let mut files = Vec::new();
  let mut counts = Vec::new();
  // Per record: whether its paths are UTF-8.
  let mut representable = Vec::new();
  let mut i = 0;
  while i < fields.len() {
    let f = fields[i].trim_start_matches('\n');
    if let Some(meta) = f.strip_prefix(':') {
      let m: Vec<&str> = meta.split(' ').collect();
      if m.len() < 5 {
        i += 1;
        continue;
      }
      let code = m[4];
      let letter = code.chars().next().unwrap_or('M');
      let two_paths = matches!(letter, 'R' | 'C');
      let (old, new) = if two_paths {
        let o = fields.get(i + 1).cloned();
        let n = fields.get(i + 2).cloned();
        representable.push(utf8(i + 1) && utf8(i + 2));
        i += 3;
        (o, n)
      } else {
        let p = fields.get(i + 1).cloned();
        representable.push(utf8(i + 1));
        i += 2;
        (p.clone(), p)
      };
      let status = match letter {
        'A' => FileStatus::Added,
        'D' => FileStatus::Deleted,
        'R' => FileStatus::Renamed,
        'C' => FileStatus::Copied,
        'T' => FileStatus::TypeChanged,
        'U' => FileStatus::Unmerged,
        _ => FileStatus::Modified,
      };
      let absent = |mode: &str| mode.bytes().all(|b| b == b'0');
      files.push(FileChange {
        status,
        old_mode: if absent(m[0]) {
          String::new()
        } else {
          m[0].to_string()
        },
        new_mode: if absent(m[1]) {
          String::new()
        } else {
          m[1].to_string()
        },
        old_oid: m[2].to_string(),
        new_oid: m[3].to_string(),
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
      continue;
    }
    let mut parts = f.splitn(3, '\t');
    if let (Some(add), Some(del), Some(path)) = (parts.next(), parts.next(), parts.next()) {
      let n = |s: &str| s.parse::<usize>().ok();
      counts.push((n(add), n(del)));
      // A rename's paths follow as two fields of their own.
      i += if path.is_empty() { 3 } else { 1 };
      continue;
    }
    i += 1;
  }
  (files, counts, representable)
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
  fn raw_and_numstat_read_together() {
    let z = "0".repeat(40);
    let a = "a".repeat(40);
    let b = "b".repeat(40);
    let out = format!(
      ":100644 100644 {a} {b} M\0src/a.rs\0:100644 100644 {a} {b} R087\0old.rs\0new.rs\0:100644 000000 {a} {z} D\0gone.rs\0:000000 120000 {z} {b} A\0link\0\
       3\t1\tsrc/a.rs\x002\t0\t\0old.rs\0new.rs\x000\t4\tgone.rs\x00-\t-\tlink\0"
    );
    let (files, counts, representable) = parse_raw_numstat(out.as_bytes());
    assert!(representable.iter().all(|ok| *ok));
    assert_eq!(files.len(), 4);
    assert_eq!(files[1].status, FileStatus::Renamed);
    assert_eq!(files[1].old_path.as_deref(), Some("old.rs"));
    assert_eq!(files[1].new_path.as_deref(), Some("new.rs"));
    assert_eq!(files[2].new_path, None);
    assert_eq!(files[2].new_mode, "");
    assert_eq!(files[3].head_special(), Some("symlink"));
    assert_eq!(files[0].new_oid, b);
    assert_eq!(
      counts,
      vec![
        (Some(3), Some(1)),
        (Some(2), Some(0)),
        (Some(0), Some(4)),
        (None, None)
      ]
    );
  }

  #[test]
  fn a_path_that_is_not_utf8_keeps_its_place_and_is_marked() {
    let a = "a".repeat(40);
    let b = "b".repeat(40);
    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(format!(":100644 100644 {a} {b} M\0bad").as_bytes());
    out.push(0xff);
    out.extend_from_slice(format!("\0:100644 100644 {a} {b} M\0ok.rs\0").as_bytes());
    out.extend_from_slice(b"1\t1\tbad");
    out.push(0xff);
    out.extend_from_slice(b"\x001\t0\tok.rs\0");
    let (files, counts, representable) = parse_raw_numstat(&out);
    assert_eq!(files.len(), 2);
    assert_eq!(counts.len(), 2);
    assert_eq!(representable, [false, true]);
  }

  #[test]
  fn a_submodule_summary_setting_does_not_break_the_listing() {
    let r = TestRepo::new();
    r.write("a.rs", "fn a() {}\n");
    let one = r.commit("one");
    r.write("a.rs", "fn a() {}\nfn b() {}\n");
    let two = r.commit("two");
    // A gitlink needs no submodule checked out to be in the tree (and
    // `add -A` would drop one that is not, so these commit the index).
    r.git(&[
      "update-index",
      "--add",
      "--cacheinfo",
      &format!("160000,{one},sub"),
    ]);
    r.git(&["commit", "-q", "-m", "three"]);
    r.git(&["update-index", "--cacheinfo", &format!("160000,{two},sub")]);
    r.git(&["commit", "-q", "-m", "four"]);
    r.git(&["config", "diff.submodule", "log"]);
    let repo = Repo::discover(r.path()).unwrap();
    let rg = resolve(&repo, Some("HEAD~1..HEAD"), false).unwrap();
    let files = changed_files(&repo, &rg, &[]).unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path(), "sub");
    assert_eq!(files[0].head_special(), Some("submodule"));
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

  #[test]
  fn a_file_the_index_dropped_is_listed_once() {
    let r = TestRepo::new();
    r.write("a.rs", "fn a() {}\n");
    r.commit("one");
    r.git(&["rm", "-q", "--cached", "a.rs"]);
    let repo = Repo::discover(r.path()).unwrap();
    let rg = resolve(&repo, None, false).unwrap();
    let files = changed_files(&repo, &rg, &[]).unwrap();
    let got: Vec<(&str, FileStatus)> = files.iter().map(|f| (f.path(), f.status)).collect();
    assert_eq!(got, [("a.rs", FileStatus::Deleted)]);
  }

  #[test]
  fn an_untracked_nested_repository_is_not_a_file() {
    let r = TestRepo::new();
    r.write("a.rs", "fn a() {}\n");
    r.commit("one");
    r.git(&["init", "-q", "--template=", "sub"]);
    r.write("sub/x.rs", "fn x() {}\n");
    let repo = Repo::discover(r.path()).unwrap();
    let rg = resolve(&repo, None, false).unwrap();
    let files = changed_files(&repo, &rg, &[]).unwrap();
    assert!(
      files.iter().all(|f| !f.path().starts_with("sub")),
      "{:?}",
      files.iter().map(|f| f.path()).collect::<Vec<_>>()
    );
  }

  #[test]
  fn a_new_file_where_a_renamed_one_was_is_added() {
    let r = TestRepo::new();
    r.write("a.rs", "fn a() {\n  let x = 1;\n  let y = 2;\n}\n");
    r.commit("one");
    r.git(&["mv", "a.rs", "b.rs"]);
    r.write("a.rs", "fn replacement() {}\n");
    let repo = Repo::discover(r.path()).unwrap();
    let rg = resolve(&repo, None, false).unwrap();
    let files = changed_files(&repo, &rg, &[]).unwrap();
    let got: Vec<(&str, FileStatus)> = files.iter().map(|f| (f.path(), f.status)).collect();
    assert_eq!(
      got,
      [("a.rs", FileStatus::Added), ("b.rs", FileStatus::Renamed)]
    );
  }
}
