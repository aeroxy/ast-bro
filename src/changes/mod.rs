//! `diff`: the declarations a change added, removed, modified, moved or
//! renamed, and what changed about each — the table of contents of a
//! change. The code itself stays with `git diff` and `show --rev`.
//!
//! [`compute`] is shared with `review`, which reads the same rows against
//! the call graph.

pub mod cli;
pub mod compare;
pub mod range;
pub mod render;

use std::collections::HashMap;

use crate::core::DeclarationKind;
use crate::git::Repo;
use compare::{FileMatch, Located, Part, Version};
use range::{FileChange, Range, Side};

/// What happened to a declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
  Added,
  Removed,
  Modified,
  /// Same text, new name.
  Renamed,
  /// Found in another file, or under another parent.
  Moved,
}

impl Status {
  pub fn as_str(self) -> &'static str {
    match self {
      Self::Added => "added",
      Self::Removed => "removed",
      Self::Modified => "modified",
      Self::Renamed => "renamed",
      Self::Moved => "moved",
    }
  }

  pub fn mark(self) -> char {
    match self {
      Self::Added => '+',
      Self::Removed => '-',
      Self::Modified => '~',
      Self::Renamed | Self::Moved => '>',
    }
  }
}

/// Which part of the answer a row belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Section {
  Code,
  Tests,
  Docs,
  /// Files no adapter reads: lockfiles, manifests, data.
  Other,
}

impl Section {
  pub fn as_str(self) -> &'static str {
    match self {
      Self::Code => "code",
      Self::Tests => "tests",
      Self::Docs => "docs",
      Self::Other => "other",
    }
  }
}

/// One declaration that changed.
#[derive(Debug, Clone)]
pub struct Change {
  pub status: Status,
  /// `function`, `struct`, `trait`, …: the kind `map` prints.
  pub kind: String,
  pub decl_kind: DeclarationKind,
  pub name: String,
  /// The dotted name `show` accepts, at the head (the base when removed).
  pub qualified_name: String,
  /// The call graph's scope for it (`Store::get`), at the head.
  pub scope: Vec<String>,
  /// The dotted name it had at the base, when renamed or moved.
  pub old_qualified_name: Option<String>,
  /// The segments of `qualified_name` as matched, and of the old one: a
  /// Markdown heading's name can hold a dot (`Release 1.2`), so the dotted
  /// form does not split back into them.
  pub trail: Vec<String>,
  pub old_trail: Option<Vec<String>>,
  /// The file it was in at the base, when moved from another file.
  pub old_path: Option<String>,
  /// Lines at the head, and at the base (both inclusive).
  pub lines: Option<(usize, usize)>,
  pub old_lines: Option<(usize, usize)>,
  pub parts: Vec<Part>,
  /// Both signatures, when `sig` changed.
  pub signature: Option<(String, String)>,
  /// Declarations inside an added or removed one.
  pub members: usize,
  /// The dotted name of the declaration this one is a member of.
  pub parent: Option<String>,
  pub parent_kind: Option<DeclarationKind>,
  pub section: Section,
  /// Calls the head makes that the base did not, and the other way round.
  pub calls_added: Vec<String>,
  pub calls_removed: Vec<String>,
}

/// One file that changed.
#[derive(Debug)]
pub struct FileDiff {
  pub change: FileChange,
  /// The file's own section: `other` when no adapter reads either side.
  pub section: Section,
  pub language: Option<&'static str>,
  pub rows: Vec<Change>,
  /// Changed lines at the head that no declaration covers (imports,
  /// module-level statements), and lines removed at the base the same way
  /// where nothing replaced them.
  pub outside: Vec<(usize, usize)>,
  pub outside_base: Vec<(usize, usize)>,
  /// Of a file that calls something in no declaration (#345): see
  /// [`compare::changed_calls`].
  pub changed_calls: HashMap<usize, Vec<(String, bool)>>,
  /// The names the file imports, at the head and then at the base: what a
  /// call's receiver can be an alias of (`Settings` for `Config`).
  pub imports: Vec<crate::core::ImportBinding>,
}

impl FileDiff {
  pub fn path(&self) -> &str {
    self.change.path()
  }
}

/// A change, read declaration by declaration.
pub struct ChangeSet {
  pub range: Range,
  pub files: Vec<FileDiff>,
}

impl ChangeSet {
  pub fn rows(&self) -> impl Iterator<Item = (&FileDiff, &Change)> {
    self
      .files
      .iter()
      .flat_map(|f| f.rows.iter().map(move |r| (f, r)))
  }
}

/// Read both sides of every changed file under `paths` and match them.
pub fn compute(repo: &Repo, range: Range, paths: &[String]) -> Result<ChangeSet, String> {
  let changes = range::changed_files(repo, &range, paths)?;
  // A symlink's text is a path and a submodule's a commit: that side is
  // not read as source, and a symlink is never followed out of the tree.
  // A file that became one (or stopped being one) is read on its other
  // side, so its declarations read as removed (or added).
  let base_texts = read_all(
    repo,
    &range.base,
    changes.iter().map(|c| {
      (c.base_special().is_none())
        .then(|| c.old_path.as_deref().map(|p| (p, c.old_oid.as_str())))
        .flatten()
    }),
  )?;
  let head_texts = read_all(
    repo,
    &range.head,
    changes.iter().map(|c| {
      (c.head_special().is_none())
        .then(|| c.new_path.as_deref().map(|p| (p, c.new_oid.as_str())))
        .flatten()
    }),
  )?;
  // Parsing is the bulk of the work and each file is its own: in parallel.
  use rayon::prelude::*;
  let texts: Vec<_> = base_texts.into_iter().zip(head_texts).collect();
  let versions: Vec<(Option<Version>, Option<Version>)> = changes
    .par_iter()
    .zip(texts.into_par_iter())
    .map(|(c, (b, h))| {
      let (sides, gave_up) = crate::parse::gave_up_during(|| {
        let bv = c
          .old_path
          .as_deref()
          .zip(b)
          .and_then(|(p, bytes)| Version::parse(p, bytes));
        let hv = c
          .new_path
          .as_deref()
          .zip(h)
          .and_then(|(p, bytes)| Version::parse(p, bytes));
        (bv, hv)
      });
      // A side whose parse gave up is not a side with no declarations: the
      // file is left out of the comparison, as the note on stderr says,
      // instead of reading as all removed or all added.
      if gave_up {
        (None, None)
      } else {
        sides
      }
    })
    .collect();

  let mut matches: Vec<FileMatch> = versions
    .iter()
    .map(|(b, h)| compare::match_file(b.as_ref(), h.as_ref()))
    .collect();
  let moved = pair_moves(&versions, &mut matches);

  let mut files = Vec::with_capacity(changes.len());
  for (i, change) in changes.into_iter().enumerate() {
    let (bv, hv) = &versions[i];
    let m = &matches[i];
    let language = hv.as_ref().or(bv.as_ref()).map(|v| v.result.language);
    let file_section = match language {
      None => Section::Other,
      Some("markdown") => Section::Docs,
      Some(_) if is_test_path(repo, change.path()) => Section::Tests,
      Some(_) => Section::Code,
    };
    let section = |l: &Located| -> Section {
      if file_section != Section::Code {
        file_section
      } else if l.test {
        Section::Tests
      } else {
        Section::Code
      }
    };

    let mut rows = Vec::new();
    for p in &m.pairs {
      if p.parts.is_empty() && !p.renamed {
        continue;
      }
      rows.push(pair_row(p, None, section(&p.head)));
    }
    for (from, p) in moved.iter().filter(|(mv, _)| mv.head_file == i) {
      let old_path = (from.base_file != i)
        .then(|| versions[from.base_file].0.as_ref().map(|v| v.path.clone()))
        .flatten();
      rows.push(pair_row(p, old_path, section(&p.head)));
    }
    for r in &m.removed {
      rows.push(lone_row(r, Status::Removed, section(r)));
    }
    for a in &m.added {
      rows.push(lone_row(a, Status::Added, section(a)));
    }
    rows.sort_by_key(|r| {
      (
        r.lines.or(r.old_lines).unwrap_or((0, 0)),
        r.qualified_name.clone(),
      )
    });

    // Changed lines no declaration covers: at the head, and at the base
    // where a hunk only removed lines. An added file's imports and a
    // deleted file's count as much as a modified one's.
    let (mut outside, mut outside_base) = (Vec::new(), Vec::new());
    let head_cover = hv.as_ref().map(compare::covered_lines);
    let base_cover = bv.as_ref().map(compare::covered_lines);
    for h in &change.hunks {
      match (h.head, h.base, hv, bv) {
        (Some(r), _, Some(hv), _) => outside.extend(compare::uncovered(
          &[r],
          head_cover.as_deref().unwrap_or_default(),
          |l| hv.is_blank(l),
        )),
        (None, Some(r), _, Some(bv)) => outside_base.extend(compare::uncovered(
          &[r],
          base_cover.as_deref().unwrap_or_default(),
          |l| bv.is_blank(l),
        )),
        _ => {}
      }
    }
    let changed_calls = match hv {
      Some(hv) if !hv.result.calls.is_empty() => compare::changed_calls(hv, &change.hunks),
      _ => HashMap::new(),
    };
    let imports = hv
      .iter()
      .chain(bv.iter())
      .flat_map(|v| v.result.imports.iter().cloned())
      .collect();
    files.push(FileDiff {
      change,
      section: file_section,
      language,
      rows,
      outside,
      outside_base,
      changed_calls,
      imports,
    });
  }
  Ok(ChangeSet { range, files })
}

/// One side's bytes for each `(path, blob id)`, `None` where the file is
/// absent there. A side git listed by blob id is read by that id, so the
/// answer is the state git compared; a working-tree file git did not hash
/// is read from disk, never through a symlink. A failed read fails the
/// call: an unreadable side must not read as a removed file.
fn read_all<'p>(
  repo: &Repo,
  side: &Side,
  files: impl Iterator<Item = Option<(&'p str, &'p str)>>,
) -> Result<Vec<Option<Vec<u8>>>, String> {
  let files: Vec<Option<(&str, &str)>> = files.collect();
  let mut out: Vec<Option<Vec<u8>>> = vec![None; files.len()];
  let mut specs: Vec<String> = Vec::new();
  let mut slots: Vec<usize> = Vec::new();
  for (i, f) in files.iter().enumerate() {
    let Some((path, oid)) = f else { continue };
    match side {
      Side::Empty => {}
      Side::Worktree if oid.is_empty() || range::is_zero_oid(oid) => {
        out[i] = read_worktree(repo, path)?;
      }
      _ => {
        specs.push(if oid.is_empty() || range::is_zero_oid(oid) {
          match side {
            Side::Commit(c) => format!("{c}:{path}"),
            _ => format!(":{path}"),
          }
        } else {
          oid.to_string()
        });
        slots.push(i);
      }
    }
  }
  repo.read_blobs_with(&specs, |k, blob| {
    // A blob git listed by id has to be there: missing, it is a broken
    // object store, not a file the side does not have.
    if blob.is_none() && !specs[k].contains(':') {
      let path = files[slots[k]].map_or("", |(p, _)| p);
      return Err(format!("git cannot read {path} (blob {})", specs[k]));
    }
    out[slots[k]] = blob.map(<[u8]>::to_vec);
    Ok(())
  })?;
  Ok(out)
}

/// A working-tree file's bytes, `None` for a symlink or a missing file.
fn read_worktree(repo: &Repo, path: &str) -> Result<Option<Vec<u8>>, String> {
  let full = repo.root.join(path);
  match std::fs::symlink_metadata(&full) {
    Ok(m) if m.file_type().is_symlink() || !m.is_file() => Ok(None),
    Ok(_) => std::fs::read(&full)
      .map(Some)
      .map_err(|e| format!("{}: {e}", full.display())),
    // Gone, or a directory on its way became a file: absent either way.
    Err(e)
      if matches!(
        e.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
      ) =>
    {
      Ok(None)
    }
    Err(e) => Err(format!("{}: {e}", full.display())),
  }
}

fn is_test_path(repo: &Repo, path: &str) -> bool {
  crate::file_filter::is_test_file(&repo.root.join(path), &repo.root)
}

/// A declaration matched across the two sides of different files, or of
/// the same file under a different parent.
struct Moved {
  base_file: usize,
  head_file: usize,
}

/// Pair up, across every file, what matching left as a removal and an
/// addition with the same text apart from the name — and only when exactly
/// one of each shares it, so two look-alike helpers never trade places.
fn pair_moves<'a>(
  versions: &'a [(Option<Version>, Option<Version>)],
  matches: &mut [FileMatch<'a>],
) -> Vec<(Moved, compare::Pair<'a>)> {
  let mut removed: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
  let mut added: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
  for (fi, m) in matches.iter().enumerate() {
    if let Some(bv) = &versions[fi].0 {
      for (ri, r) in m.removed.iter().enumerate() {
        if compare::movable(r.decl) {
          if let Some(fp) = compare::fingerprint(bv, r.decl) {
            removed
              .entry(format!("{}\u{0}{fp}", r.decl.kind))
              .or_default()
              .push((fi, ri));
          }
        }
      }
    }
    if let Some(hv) = &versions[fi].1 {
      for (ai, a) in m.added.iter().enumerate() {
        if compare::movable(a.decl) {
          if let Some(fp) = compare::fingerprint(hv, a.decl) {
            added
              .entry(format!("{}\u{0}{fp}", a.decl.kind))
              .or_default()
              .push((fi, ai));
          }
        }
      }
    }
  }
  let mut taken_removed: std::collections::HashSet<(usize, usize)> = Default::default();
  let mut taken_added: std::collections::HashSet<(usize, usize)> = Default::default();
  let mut out = Vec::new();
  let mut keys: Vec<&String> = added.keys().collect();
  keys.sort();
  for key in keys {
    let (Some([r]), Some([a])) = (
      removed.get(key).map(Vec::as_slice),
      added.get(key).map(Vec::as_slice),
    ) else {
      continue;
    };
    let (bv, hv) = match (&versions[r.0].0, &versions[a.0].1) {
      (Some(b), Some(h)) => (b, h),
      _ => continue,
    };
    let b = matches[r.0].removed[r.1].clone();
    let h = matches[a.0].added[a.1].clone();
    let mut sub = FileMatch::default();
    compare::match_pair(bv, hv, b, h, false, &mut sub);
    taken_removed.insert(*r);
    taken_added.insert(*a);
    let mut pairs = sub.pairs.into_iter();
    if let Some(first) = pairs.next() {
      out.push((
        Moved {
          base_file: r.0,
          head_file: a.0,
        },
        first,
      ));
    }
    // Members of a moved type that changed on the way stay rows of their own.
    let m = &mut matches[a.0];
    m.pairs.extend(pairs);
    m.removed.extend(sub.removed);
    m.added.extend(sub.added);
  }
  for (fi, m) in matches.iter_mut().enumerate() {
    let mut i = 0;
    m.removed.retain(|_| {
      let keep = !taken_removed.contains(&(fi, i));
      i += 1;
      keep
    });
    let mut i = 0;
    m.added.retain(|_| {
      let keep = !taken_added.contains(&(fi, i));
      i += 1;
      keep
    });
  }
  out
}

fn parent_name(l: &Located) -> Option<String> {
  l.parent?;
  (l.trail.len() > 1).then(|| l.trail[..l.trail.len() - 1].join("."))
}

fn pair_row(p: &compare::Pair, old_path: Option<String>, section: Section) -> Change {
  let (b, h) = (&p.base, &p.head);
  let moved_parent = parent_name(b) != parent_name(h);
  let status = if old_path.is_some() || moved_parent {
    Status::Moved
  } else if p.renamed || b.decl.name != h.decl.name {
    Status::Renamed
  } else {
    Status::Modified
  };
  let signature = p
    .parts
    .contains(&Part::Sig)
    .then(|| (compare::signature(b.decl), compare::signature(h.decl)));
  // A getter and an initializer call too, and their change is a `value` (#369), or the
  // `sig` or the `vis` that changed beside it.
  let may_call = |part: &Part| !matches!(part, Part::Format | Part::Docs);
  let (calls_added, calls_removed) = if p.parts.iter().any(may_call) {
    let before = compare::calls_of(b.decl);
    let after = compare::calls_of(h.decl);
    (
      after
        .iter()
        .filter(|c| !before.contains(c))
        .cloned()
        .collect(),
      before
        .iter()
        .filter(|c| !after.contains(c))
        .cloned()
        .collect(),
    )
  } else {
    (Vec::new(), Vec::new())
  };
  Change {
    status,
    kind: h.kind_label(),
    decl_kind: h.decl.kind,
    name: h.decl.name.clone(),
    qualified_name: h.qualified_name(),
    scope: h.scope.clone(),
    old_qualified_name: (b.qualified_name() != h.qualified_name()).then(|| b.qualified_name()),
    trail: h.trail.clone(),
    old_trail: (b.trail != h.trail).then(|| b.trail.clone()),
    old_path,
    lines: Some((h.decl.start_line, h.decl.end_line)),
    old_lines: Some((b.decl.start_line, b.decl.end_line)),
    parts: p.parts.clone(),
    signature,
    members: 0,
    parent: parent_name(h),
    parent_kind: h.parent.map(|d| d.kind),
    section,
    calls_added,
    calls_removed,
  }
}

fn lone_row(l: &Located, status: Status, section: Section) -> Change {
  let lines = Some((l.decl.start_line, l.decl.end_line));
  Change {
    status,
    kind: l.kind_label(),
    decl_kind: l.decl.kind,
    name: l.decl.name.clone(),
    qualified_name: l.qualified_name(),
    scope: l.scope.clone(),
    old_qualified_name: None,
    trail: l.trail.clone(),
    old_trail: None,
    old_path: None,
    lines: (status == Status::Added).then_some(lines).flatten(),
    old_lines: (status == Status::Removed).then_some(lines).flatten(),
    parts: Vec::new(),
    signature: None,
    members: compare::descendants(l.decl),
    parent: parent_name(l),
    parent_kind: l.parent.map(|d| d.kind),
    section,
    calls_added: Vec::new(),
    calls_removed: Vec::new(),
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::git::test_repo::TestRepo;

  #[test]
  fn a_blob_listed_by_id_that_git_cannot_read_fails_the_read() {
    let r = TestRepo::new();
    r.write("a.rs", "fn a() {}\n");
    let c = r.commit("one");
    let repo = Repo::discover(r.path()).unwrap();
    let side = Side::Commit(c.clone());
    let gone = "1".repeat(c.len());
    let err = read_all(&repo, &side, [Some(("a.rs", gone.as_str()))].into_iter()).unwrap_err();
    assert!(err.contains("a.rs") && err.contains(&gone), "{err}");
    // Asked for by path, a file the side does not have is just absent.
    let got = read_all(&repo, &side, [Some(("nope.rs", ""))].into_iter()).unwrap();
    assert!(got[0].is_none());
  }
}
