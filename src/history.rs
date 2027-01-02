//! `log` and `blame`: a declaration's history, by syntax tree rather than by
//! line range.
//!
//! `git log -L :name:file` follows a line range, and a range outlives the
//! function in it: asked for `load_ts_config`, it returns 7 commits, 4 from
//! before the function existed, because it tracks the lines back into the
//! function `load_ts_config` replaced. Here each commit that touched the
//! file is read as two versions matched declaration by declaration (the
//! `diff` matching), so the history follows the declaration itself —
//! through renames, and through a move from another file — and stops at the
//! commit that added it.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::changes::compare::{self, Located, Part, Version};
use crate::changes::range::{Range, Side};
use crate::changes::render::printable;
use crate::cli_error::ErrorKind;
use crate::core::SymbolMatch;
use crate::git::Repo;

pub const JSON_SCHEMA_LOG: &str = "ast-bro.log.v1";
pub const JSON_SCHEMA_BLAME: &str = "ast-bro.blame.v1";

/// A commit that touched a file, and where the file was then.
#[derive(Debug, Clone)]
pub struct FileCommit {
  pub sha: String,
  pub short: String,
  pub date: String,
  pub author: String,
  pub subject: String,
  /// `A`, `M`, `R`, `C`, `T` or `D`.
  pub status: char,
  /// The file's path at this commit.
  pub path: String,
  /// Its path at the parent, when the commit renamed it.
  pub old_path: Option<String>,
  /// The commit's parents, first parent first.
  pub parents: Vec<String>,
}

/// The commits that touched `path`, newest first, from `start` back,
/// following the file through renames.
pub fn file_history(repo: &Repo, start: &str, path: &str) -> Result<Vec<FileCommit>, String> {
  let out = repo.run(&[
    "log",
    "-z",
    "--follow",
    "-M",
    // A child before its parents, whatever the commit dates say: a merge
    // decides whose commits a declaration's history goes on with before
    // any of them is read.
    "--topo-order",
    // A merge is listed when its result differs from every parent, which
    // a clean merge of edits from both sides does too; `taken_from` tells
    // a declaration it took from another parent from one it changed.
    "--diff-merges=dense-combined",
    "--name-status",
    "--format=%x1e%H%x1f%h%x1f%as%x1f%an%x1f%P%x1f%s",
    start,
    "--",
    path,
  ])?;
  Ok(parse_file_history(&out, path))
}

/// [`file_history`]'s output, read. NUL-terminated fields: a header, opened
/// by the record mark, then each status with its one or two paths. The
/// paths are taken by count and never read for a mark, so a name holding
/// any byte stays whole.
fn parse_file_history(out: &[u8], path: &str) -> Vec<FileCommit> {
  let fields: Vec<&[u8]> = out.split(|b| *b == 0).collect();
  let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
  let trimmed = |b: &'_ [u8]| -> Vec<u8> {
    let start = b.iter().position(|c| *c != b'\n').unwrap_or(b.len());
    b[start..].to_vec()
  };
  let mut commits = Vec::new();
  // The file's path at the record being read: the one asked for, then
  // whatever a rename further up made it.
  let mut current = path.to_string();
  let mut i = 0;
  while i < fields.len() {
    let field = trimmed(fields[i]);
    i += 1;
    let Some(header) = field.strip_prefix(&[0x1e]) else {
      continue;
    };
    let header = text(header);
    let f: Vec<&str> = header.split('\u{1f}').collect();
    if f.len() < 6 {
      continue;
    }
    let mut row: Option<(char, String, Option<String>)> = None;
    while i < fields.len() {
      let field = trimmed(fields[i]);
      if field.is_empty() {
        i += 1;
        continue;
      }
      if field.first() == Some(&0x1e) {
        break;
      }
      let status = text(&field).chars().next().unwrap_or('M');
      let two = matches!(status, 'R' | 'C');
      let first = fields.get(i + 1).map(|b| text(b)).unwrap_or_default();
      let second = fields.get(i + 2).map(|b| text(b)).unwrap_or_default();
      i += if two { 3 } else { 2 };
      if row.is_none() {
        row = Some(if two {
          (status, second, Some(first))
        } else {
          (status, first, None)
        });
      }
    }
    let parents: Vec<String> = f[4].split_whitespace().map(str::to_string).collect();
    let (status, file, old_path) = match row {
      Some(r) => r,
      // A merge that kept one parent's file whole lists no row, and the
      // commits of the parent it did not keep follow it: a declaration's
      // history still turns at it.
      None if parents.len() > 1 => ('M', current.clone(), None),
      None => continue,
    };
    current = old_path.clone().unwrap_or_else(|| file.clone());
    commits.push(FileCommit {
      sha: f[0].to_string(),
      short: f[1].to_string(),
      date: f[2].to_string(),
      author: f[3].to_string(),
      subject: f[5..].join("\u{1f}"),
      status,
      path: file,
      old_path,
      parents,
    });
  }
  commits
}

/// Parsed versions of files at commits, each read and parsed once.
struct Versions<'r> {
  repo: &'r Repo,
  cache: HashMap<String, Option<Rc<Version>>>,
}

impl<'r> Versions<'r> {
  fn new(repo: &'r Repo) -> Self {
    Versions {
      repo,
      cache: HashMap::new(),
    }
  }

  /// The file at `<commit>:<path>`; `None` when it is not there, or is
  /// not in a language an adapter reads. A file the tree lists that git
  /// cannot read is an error: read as absent, it would make the commit
  /// after it look like the one that added everything in it.
  fn at(&mut self, commit: &str, path: &str) -> Result<Option<Rc<Version>>, String> {
    let key = format!("{commit}:{path}");
    if let Some(v) = self.cache.get(&key) {
      return Ok(v.clone());
    }
    let bytes = self
      .repo
      .read_blobs(std::slice::from_ref(&key))?
      .pop()
      .flatten();
    if bytes.is_none()
      && self
        .repo
        .ls_tree(commit, &[path.to_string()], false)?
        .iter()
        .any(|e| e.path == path && e.is_file())
    {
      return Err(format!("git cannot read {path} at {commit}"));
    }
    let v = bytes
      .and_then(|bytes| Version::parse(path, bytes))
      .map(Rc::new);
    self.cache.insert(key, v.clone());
    Ok(v)
  }

  /// The file as it was before `c`, at its first parent.
  fn before(&mut self, c: &FileCommit) -> Result<Option<Rc<Version>>, String> {
    if c.status == 'A' {
      return Ok(None);
    }
    let parent = format!("{}^", c.sha);
    let path = c.old_path.clone().unwrap_or_else(|| c.path.clone());
    self.at(&parent, &path)
  }
}

/// What one commit did to the declaration.
#[derive(Debug, Clone)]
pub struct Event {
  pub commit: FileCommit,
  /// `added`, `modified`, `renamed` or `moved`.
  pub what: &'static str,
  pub parts: Vec<Part>,
  /// The declaration's lines at this commit.
  pub lines: (usize, usize),
  pub path: String,
  /// Its name before this commit, when it changed.
  pub old_name: Option<String>,
  /// Its file before this commit, when it moved from another one.
  pub old_path: Option<String>,
  /// The declaration's hunk, with real file line numbers (`-p`).
  pub patch: Option<String>,
}

pub struct Log {
  pub symbol: String,
  pub path: String,
  pub kind: String,
  pub start: String,
  pub events: Vec<Event>,
  /// Whether `--limit` stopped the walk before the commit that added it.
  pub truncated: bool,
}

/// A rejected `log` or `blame`.
pub struct Rejected {
  pub kind: ErrorKind,
  pub detail: String,
  pub hint: Option<String>,
  /// Names the rejected one could have been (#297), for the JSON envelope;
  /// the hint already words them.
  pub suggestions: Vec<String>,
}

fn reject(kind: ErrorKind, detail: impl Into<String>) -> Rejected {
  Rejected {
    kind,
    detail: detail.into(),
    hint: None,
    suggestions: Vec::new(),
  }
}

/// The one declaration `symbol` names under `path` (the whole repository
/// when absent) at `start`: repository-relative path, dotted name, kind.
fn locate(
  repo: &Repo,
  symbol: &str,
  path: Option<&Path>,
  start: &str,
) -> Result<(String, String, String), Rejected> {
  let mut tree = crate::rev::RevTree::open(start).map_err(|e| reject(ErrorKind::BadArgument, e))?;
  // No path is the whole repository, wherever the command runs from: its
  // top level spelled from here (`.`, `../..`), which no glob reading can
  // take apart the way it would an absolute root holding a `[`.
  let target = path.map(Path::to_path_buf).unwrap_or_else(|| {
    match repo.prefix.split('/').filter(|s| !s.is_empty()).count() {
      0 => PathBuf::from("."),
      up => (0..up).map(|_| "..").collect(),
    }
  });
  let resolved = tree
    .resolve_paths(std::slice::from_ref(&target))
    .map_err(|e| reject(ErrorKind::IndexError, e))?;
  if resolved.typed.is_empty() {
    return Err(reject(
      ErrorKind::PathNotFound,
      format!("path not found at {}: {}", tree.label(), target.display()),
    ));
  }
  let symbols = [symbol.to_string()];
  let crate::show::Collected {
    mut results,
    skipped,
  } = crate::show::collect(&resolved.mirrored, &symbols);
  tree.remap(&mut results);
  let outcome = crate::show::resolve(results, skipped, &symbols, crate::UNLIMITED, true);
  let mut found: Vec<(String, String, String, usize)> = Vec::new();
  // A prototype in a header names the function that another file defines, under its full
  // name or with the rest of its scopes in front of the name: `void Alpha::run() { … }`.
  let all = outcome.files.iter().flat_map(|f| &f.matches);
  let defined: Vec<&SymbolMatch> = all.filter(|m| !m.is_prototype).collect();
  let is_defined = |name: &str| {
    let parts: Vec<&str> = name.split('.').collect();
    let (bare, scopes) = parts.split_last().unwrap_or((&name, &[]));
    (0..=scopes.len()).any(|n| {
      let around = [&scopes[..n], &[*bare]].concat().join(".");
      let written = [&scopes[n..], &[*bare]].concat().join("::");
      let is_written = |m: &SymbolMatch| {
        let head = m.source.split('{').next().unwrap_or_default();
        let mut found = head.match_indices(&written);
        found.any(|(at, _)| !head[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_'))
      };
      let mut all = defined.iter().filter(|m| m.qualified_name == around);
      all.any(|m| n == scopes.len() || is_written(m))
    })
  };
  for f in &outcome.files {
    let rel = repo
      .repo_rel(&f.result.path)
      .unwrap_or_else(|| f.result.path.to_string_lossy().into_owned());
    let stands_back = |m: &&SymbolMatch| m.is_prototype && is_defined(&m.qualified_name);
    for m in f.matches.iter().filter(|m| !stands_back(m)) {
      found.push((
        rel.clone(),
        m.qualified_name.clone(),
        m.kind.clone(),
        m.start_line,
      ));
    }
  }
  match found.len() {
    0 => {
      let near = crate::show::suggestions(&resolved.mirrored, &outcome.unmatched);
      let mut r = reject(
        ErrorKind::SymbolNotFound,
        format!(
          "no symbol matching '{symbol}' in {} file(s) searched at {}",
          outcome.files_scanned,
          tree.label()
        ),
      );
      r.hint = crate::near_miss::lines(&near);
      r.suggestions = crate::near_miss::all_names(&near);
      Err(r)
    }
    1 => {
      let (p, q, k, _) = found.remove(0);
      Ok((p, q, k))
    }
    n => {
      let list: Vec<String> = found
        .iter()
        .take(10)
        .map(|(p, q, k, l)| format!("{p}:{l} {q} ({k})"))
        .collect();
      Err(Rejected {
        kind: ErrorKind::BadArgument,
        detail: format!("{n} declarations match '{symbol}'; `log` follows one"),
        hint: Some(format!(
          "Name it more closely (`Type.method`) or pass its file:\n{}",
          list.join("\n")
        )),
        suggestions: Vec::new(),
      })
    }
  }
}

/// Lines of a declaration including its doc comment and attributes.
fn region(v: &Version, d: &crate::core::Declaration) -> (usize, usize, String) {
  let start = if (!d.docs.is_empty() || !d.attrs.is_empty()) && d.doc_start_byte <= d.start_byte {
    d.doc_start_byte
  } else {
    d.start_byte
  };
  let src = &v.result.source;
  let end = d.end_byte.min(src.len());
  let first_line = src[..start.min(end)]
    .iter()
    .filter(|b| **b == b'\n')
    .count()
    + 1;
  (
    first_line,
    d.end_line,
    String::from_utf8_lossy(&src[start.min(end)..end]).into_owned(),
  )
}

/// A unified diff of one declaration, its hunk headers on real file lines.
fn patch(old: Option<(usize, &str)>, new: (usize, &str)) -> String {
  use similar::{ChangeTag, TextDiff};
  let (old_first, old_text) = old.unwrap_or((0, ""));
  let (new_first, new_text) = new;
  let diff = TextDiff::from_lines(old_text, new_text);
  let mut out = String::new();
  for group in diff.grouped_ops(3) {
    let (Some(first), Some(last)) = (group.first(), group.last()) else {
      continue;
    };
    let o = first.old_range().start..last.old_range().end;
    let n = first.new_range().start..last.new_range().end;
    let at = |base: usize, r: &std::ops::Range<usize>| {
      if r.is_empty() {
        format!("{},0", (base + r.start).saturating_sub(1))
      } else {
        format!("{},{}", base + r.start, r.len())
      }
    };
    out.push_str(&format!(
      "@@ -{} +{} @@\n",
      at(old_first, &o),
      at(new_first, &n)
    ));
    for op in &group {
      for change in diff.iter_changes(op) {
        let sign = match change.tag() {
          ChangeTag::Equal => ' ',
          ChangeTag::Delete => '-',
          ChangeTag::Insert => '+',
        };
        out.push(sign);
        out.push_str(change.value());
        if !change.value().ends_with('\n') {
          out.push('\n');
        }
      }
    }
  }
  out
}

/// Whether `a` is `b` or holds it.
fn holds(a: &[String], b: &[String]) -> bool {
  a.len() <= b.len() && a == &b[..a.len()]
}

/// The history of one declaration.
pub fn log(
  repo: &Repo,
  symbol: &str,
  path: Option<&Path>,
  start: &str,
  limit: usize,
  with_patch: bool,
) -> Result<Log, Rejected> {
  let (rel, qualified, kind) = locate(repo, symbol, path, start)?;
  let start_commit = repo
    .resolve_commit(start)
    .ok_or_else(|| reject(ErrorKind::BadArgument, format!("unknown revision: {start}")))?;
  let mut versions = Versions::new(repo);
  // Overloads share a name, so the declaration is followed by its name and
  // its place among the declarations that share it. `locate` refused a
  // name more than one declaration answers to, so the one it found is the
  // only declaration of that name in its file but for the prototypes that
  // stood back; its identity is read off the parsed file rather than off
  // its dotted name, which a Markdown heading's own dots (`Release 1.2`)
  // would split.
  let cur: Ident = versions
    .at(&start_commit, &rel)
    .map_err(index_error)?
    .and_then(|v| {
      let all = idents(&v).at.into_iter();
      let named = all.filter(|(_, l)| l.qualified_name() == qualified);
      let found = named.min_by_key(|(_, l)| crate::adapters::cpp::is_prototype(l.decl));
      found.map(|(id, _)| id)
    })
    .ok_or_else(|| {
      reject(
        ErrorKind::SymbolNotFound,
        format!("{qualified} is not in {rel} at {start}"),
      )
    })?;
  let (events, truncated) = walk_back(
    repo,
    &mut versions,
    rel.clone(),
    cur,
    start_commit.clone(),
    limit,
    with_patch,
    &mut |_| false,
  )?;
  Ok(Log {
    symbol: qualified,
    path: rel,
    kind,
    start: repo.short(&start_commit),
    events,
    truncated,
  })
}

fn index_error(e: String) -> Rejected {
  reject(ErrorKind::IndexError, e)
}

/// One declaration followed back from `from`, where it is `cur` in `path`:
/// what each commit did to it, newest first, until the commit that added
/// it, `limit` events, or an event `enough` accepts (nothing older is read,
/// so a version past it that git cannot read does not matter). The flag
/// says whether `limit` stopped the walk.
#[allow(clippy::too_many_arguments)]
fn walk_back(
  repo: &Repo,
  versions: &mut Versions,
  mut cur_path: String,
  mut cur: Ident,
  mut from: String,
  limit: usize,
  with_patch: bool,
  enough: &mut dyn FnMut(&Event) -> bool,
) -> Result<(Vec<Event>, bool), Rejected> {
  let mut events: Vec<Event> = Vec::new();
  let mut truncated = false;
  'files: loop {
    let commits = file_history(repo, &from, &cur_path).map_err(index_error)?;
    for c in commits {
      if events.len() >= limit {
        truncated = true;
        break 'files;
      }
      let head = versions.at(&c.sha, &c.path).map_err(index_error)?;
      let base = versions.before(&c).map_err(index_error)?;
      let m = compare::match_file(base.as_deref(), head.as_deref());
      let head_ids = head.as_deref().map(idents);
      let base_ids = base.as_deref().map(idents);
      let event = |what: &'static str,
                   parts: Vec<Part>,
                   h: &Located,
                   b: Option<&Located>,
                   old_path: Option<String>| {
        let hv = head.as_deref().expect("a head version");
        let (hs, he, htext) = region(hv, h.decl);
        let patch_text = with_patch.then(|| {
          let old = b.and_then(|b| base.as_deref().map(|bv| region(bv, b.decl)));
          patch(old.as_ref().map(|(s, _, t)| (*s, t.as_str())), (hs, &htext))
        });
        Event {
          commit: c.clone(),
          what,
          parts,
          lines: (h.decl.start_line, he.max(h.decl.start_line)),
          path: c.path.clone(),
          old_name: b
            .map(|b| b.qualified_name())
            .filter(|n| *n != h.qualified_name()),
          old_path,
          patch: patch_text,
        }
      };
      let pair = m
        .pairs
        .iter()
        .find(|p| head_ids.as_ref().and_then(|ids| ids.of(p.head.decl)) == Some(&cur));
      if let Some(p) = pair {
        // A file git followed through a rename or copy took the declaration
        // with it: a move, even when nothing else about it changed.
        let from_file = c.old_path.clone().filter(|o| *o != c.path);
        let changed =
          !p.parts.is_empty() || p.renamed || p.base.trail != p.head.trail || from_file.is_some();
        // A merge lists the commits of every parent after it. The
        // declaration's history goes on along the parent it came from —
        // one that already had it as the merge has it, else the first — and
        // a change another parent made that the merge did not keep is no
        // part of it, so the walk starts again from that parent alone.
        if c.parents.len() > 1 && changed {
          if let Some((id, k)) =
            taken_from(versions, &c, head.as_deref(), &cur).map_err(index_error)?
          {
            cur = id;
            cur_path = c.path.clone();
            from = c.parents[k].clone();
            continue 'files;
          }
        }
        if changed {
          let what = if from_file.is_some() {
            "moved"
          } else if p.base.trail != p.head.trail {
            "renamed"
          } else {
            "modified"
          };
          events.push(event(
            what,
            p.parts.clone(),
            &p.head,
            Some(&p.base),
            from_file,
          ));
          if events.last().is_some_and(&mut *enough) {
            break 'files;
          }
        }
        cur = base_ids
          .as_ref()
          .and_then(|ids| ids.of(p.base.decl).cloned())
          .unwrap_or_else(|| (p.base.trail.clone(), 0));
        if c.parents.len() > 1 {
          cur_path = c.old_path.clone().unwrap_or_else(|| c.path.clone());
          from = c.parents[0].clone();
          continue 'files;
        }
      } else if m.added.iter().any(|a| holds(&a.trail, &cur.0)) {
        // New against the first parent of a merge: it can come from another.
        if c.parents.len() > 1 {
          if let Some((id, k)) =
            taken_from(versions, &c, head.as_deref(), &cur).map_err(index_error)?
          {
            cur = id;
            cur_path = c.path.clone();
            from = c.parents[k].clone();
            continue 'files;
          }
        }
        // Added here, on its own or inside something added: unless it
        // moved in, from another file or from another parent in this one.
        let h = head_ids.as_ref().and_then(|ids| ids.at.get(&cur).cloned());
        let head_start = h.as_ref().map(|h| h.decl.start_line);
        if let Some(mv) = moved_in(repo, &c, &cur.0, head_start).map_err(index_error)? {
          if let Some(h) = &h {
            let from_file = (mv.old_path != c.path).then(|| mv.old_path.clone());
            let mut e = event("moved", mv.parts.clone(), h, None, from_file);
            e.old_name = Some(mv.old_trail.join(".")).filter(|n| *n != h.qualified_name());
            events.push(e);
            if events.last().is_some_and(&mut *enough) {
              break 'files;
            }
          }
          cur = old_ident(versions, &c, &mv, cur.1).map_err(index_error)?;
          cur_path = mv.old_path;
          from = format!("{}^", c.sha);
          continue 'files;
        }
        if let Some(h) = h {
          events.push(event("added", Vec::new(), &h, None, None));
        }
        break 'files;
      } else {
        // The declaration is not in this version of the file under the
        // name being followed: nothing further can be said about it.
        break 'files;
      }
    }
    break;
  }
  Ok((events, truncated))
}

/// When `c` is a merge and a parent other than the first already had the
/// declaration (`cur` in `head`) as the merge has it, which parent (its
/// index in `c.parents`) and its identity there: the merge took it from
/// there, and the commits that made it so are that parent's history. A
/// declaration the merge left different from every parent (a conflict
/// resolved by hand) is the merge's own change.
fn taken_from(
  versions: &mut Versions,
  c: &FileCommit,
  head: Option<&Version>,
  cur: &Ident,
) -> Result<Option<(Ident, usize)>, String> {
  Ok(supplied_by_others(versions, c, head)?.remove(cur))
}

/// [`taken_from`] for every declaration of `head` at once: by identity at
/// the merge, the first parent after the first that had it as the merge
/// has it, and its identity there. Each parent is compared once.
fn supplied_by_others(
  versions: &mut Versions,
  c: &FileCommit,
  head: Option<&Version>,
) -> Result<HashMap<Ident, (Ident, usize)>, String> {
  let mut out: HashMap<Ident, (Ident, usize)> = HashMap::new();
  let Some(head) = head else {
    return Ok(out);
  };
  let head_ids = idents(head);
  for (k, parent) in c.parents.iter().enumerate().skip(1) {
    let Some(pv) = versions.at(parent, &c.path)? else {
      continue;
    };
    let m = compare::match_file(Some(&pv), Some(head));
    let pv_ids = idents(&pv);
    for p in &m.pairs {
      if !p.parts.is_empty() || p.renamed || p.base.trail != p.head.trail {
        continue;
      }
      let Some(at_merge) = head_ids.of(p.head.decl) else {
        continue;
      };
      let there = pv_ids
        .of(p.base.decl)
        .cloned()
        .unwrap_or_else(|| (p.base.trail.clone(), 0));
      out.entry(at_merge.clone()).or_insert((there, k));
    }
  }
  Ok(out)
}

/// The commits only the parents of merge `c` other than `parents[k]`
/// reach: what a declaration that came through `parents[k]` must not be
/// credited to. Read once per merge and parent.
fn only_other_parents(
  repo: &Repo,
  c: &FileCommit,
  k: usize,
  cache: &mut HashMap<(String, usize), Rc<HashSet<String>>>,
) -> Result<Rc<HashSet<String>>, String> {
  if let Some(set) = cache.get(&(c.sha.clone(), k)) {
    return Ok(set.clone());
  }
  let mut args: Vec<String> = vec!["rev-list".into()];
  args.extend(
    c.parents
      .iter()
      .enumerate()
      .filter(|(j, _)| *j != k)
      .map(|(_, p)| p.clone()),
  );
  args.push(format!("^{}", c.parents[k]));
  let refs: Vec<&str> = args.iter().map(String::as_str).collect();
  let set: HashSet<String> = repo.run_str(&refs)?.lines().map(str::to_string).collect();
  let set = Rc::new(set);
  cache.insert((c.sha.clone(), k), set.clone());
  Ok(set)
}

/// A declaration's identity within one version of a file: its dotted name,
/// and which of the declarations sharing that name it is (an overload), in
/// file order.
type Ident = (Vec<String>, usize);

/// Every declaration of a version, by identity.
struct Idents<'v> {
  /// Identity by declaration (its address in the parsed version).
  by_decl: HashMap<*const crate::core::Declaration, Ident>,
  at: HashMap<Ident, Located<'v>>,
}

impl<'v> Idents<'v> {
  fn of(&self, d: &crate::core::Declaration) -> Option<&Ident> {
    self.by_decl.get(&(d as *const _))
  }
}

/// The identities of every declaration in `v`, outermost first, in order.
fn idents(v: &Version) -> Idents<'_> {
  let mut ids = Idents {
    by_decl: HashMap::new(),
    at: HashMap::new(),
  };
  let mut seen: HashMap<Vec<String>, usize> = HashMap::new();
  let mut stack: Vec<Located> = compare::top_level(v).into_iter().rev().collect();
  while let Some(l) = stack.pop() {
    let n = seen.entry(l.trail.clone()).or_insert(0);
    let id = (l.trail.clone(), *n);
    *n += 1;
    ids.by_decl.insert(l.decl as *const _, id.clone());
    for m in compare::members(v, &l).into_iter().rev() {
      stack.push(m);
    }
    ids.at.insert(id, l);
  }
  ids
}

/// Where a declaration a commit moved in came from.
struct MovedIn {
  old_path: String,
  old_trail: Vec<String>,
  /// What else changed about it, when the row is the declaration itself.
  parts: Vec<Part>,
  /// Its first line there, when the row is the declaration itself.
  old_start: Option<usize>,
}

/// When commit `c` moved the declaration at `trail` (in `c.path`, from
/// line `head_start`) in — from another file, or from another parent in
/// this one, on its own or inside a type that moved: where it was, and its
/// name there. A row that names the declaration itself has to sit where it
/// does, since an overload added beside a moved one shares its name. A
/// change set that cannot be read is an error, not "no move".
fn moved_in(
  repo: &Repo,
  c: &FileCommit,
  trail: &[String],
  head_start: Option<usize>,
) -> Result<Option<MovedIn>, String> {
  let Some(cs) = commit_changes(repo, c)? else {
    return Ok(None);
  };
  let found = cs.rows().find_map(|(f, r)| {
    let moved = r.old_path.is_some() || r.old_qualified_name.is_some();
    let row_trail = r.trail.clone();
    if f.path() != c.path || !moved || !holds(&row_trail, trail) {
      return None;
    }
    if row_trail.len() == trail.len() && head_start.is_some() && r.lines.map(|l| l.0) != head_start
    {
      return None;
    }
    // The row is the declaration or a type holding it: its old name, with
    // the rest of the declaration's name under it.
    let itself = row_trail.len() == trail.len();
    let mut old_trail = r.old_trail.clone().unwrap_or_else(|| r.trail.clone());
    old_trail.extend(trail[row_trail.len()..].iter().cloned());
    Some(MovedIn {
      old_path: r.old_path.clone().unwrap_or_else(|| c.path.clone()),
      old_trail,
      parts: if itself { r.parts.clone() } else { Vec::new() },
      old_start: if itself {
        r.old_lines.map(|l| l.0)
      } else {
        None
      },
    })
  });
  Ok(found)
}

/// What `c` changed against its first parent, every file of it: a move is
/// a declaration whose text matches exactly one removed and one added
/// declaration, so every file that could hold a copy has to be read.
/// `None` for a root commit.
fn commit_changes(
  repo: &Repo,
  c: &FileCommit,
) -> Result<Option<crate::changes::ChangeSet>, String> {
  let Some(parent) = repo.parent(&c.sha) else {
    return Ok(None);
  };
  let range = Range {
    base: Side::Commit(parent),
    head: Side::Commit(c.sha.clone()),
    spec: format!("{}^!", c.short),
    label: String::new(),
  };
  crate::changes::compute(repo, range, &[]).map(Some)
}

/// The identity, in the file it came from, of a declaration `c` moved in:
/// the row's own declaration when the row is it, else the same place among
/// the old type's members (a type moves with its members in order).
fn old_ident(
  versions: &mut Versions,
  c: &FileCommit,
  mv: &MovedIn,
  ordinal: usize,
) -> Result<Ident, String> {
  let fallback = (mv.old_trail.clone(), 0);
  let Some(ov) = versions.at(&format!("{}^", c.sha), &mv.old_path)? else {
    return Ok(fallback);
  };
  let ids = idents(&ov);
  let same: Vec<(&Ident, &Located)> = ids
    .at
    .iter()
    .filter(|(id, _)| id.0 == mv.old_trail)
    .collect();
  if let Some(line) = mv.old_start {
    if let Some((id, _)) = same.iter().find(|(_, l)| l.decl.start_line == line) {
      return Ok((*id).clone());
    }
  }
  if same.iter().any(|(id, _)| id.1 == ordinal) {
    return Ok((mv.old_trail.clone(), ordinal));
  }
  Ok(fallback)
}

/// One declaration's blame: the newest commit that changed it beyond
/// formatting.
pub struct Blamed {
  pub qualified_name: String,
  pub kind: String,
  pub lines: (usize, usize),
  pub depth: usize,
  pub commit: Option<FileCommit>,
  /// `added`, `modified`, `renamed`, or `moved` when it came from another file.
  pub what: &'static str,
}

pub struct Blame {
  pub path: String,
  pub at: String,
  pub rows: Vec<Blamed>,
  /// Commits passed over because they only reformatted, or because the
  /// repository lists them in `.git-blame-ignore-revs`.
  pub ignored: usize,
  pub listed_ignored: usize,
}

/// The names, in `c.path`, of the declarations commit `c` moved there,
/// with the line each starts on.
fn moved_trails(repo: &Repo, c: &FileCommit) -> Result<Vec<(Vec<String>, usize)>, String> {
  let Some(cs) = commit_changes(repo, c)? else {
    return Ok(Vec::new());
  };
  Ok(
    cs.rows()
      .filter(|(f, r)| f.path() == c.path && r.status == crate::changes::Status::Moved)
      .map(|(_, r)| (r.trail.clone(), r.lines.map_or(0, |l| l.0)))
      .collect(),
  )
}

/// Commit ids `.git-blame-ignore-revs` lists, in the working tree or at
/// `at`: one per line, `#` comments allowed.
fn ignore_revs(repo: &Repo, at: &str) -> HashSet<String> {
  let text = crate::file_filter::read_regular(repo.root.join(".git-blame-ignore-revs"))
    .ok()
    .or_else(|| repo.read_file(at, ".git-blame-ignore-revs"))
    .unwrap_or_default();
  String::from_utf8_lossy(&text)
    .lines()
    .map(|l| l.split('#').next().unwrap_or("").trim())
    .filter(|l| !l.is_empty())
    .filter_map(|l| repo.resolve_commit(l))
    .collect()
}

/// Every declaration of `path` at `at`, with the commit that last changed
/// it in more than formatting.
pub fn blame(repo: &Repo, path: &Path, at: &str) -> Result<Blame, Rejected> {
  let at_commit = repo
    .resolve_commit(at)
    .ok_or_else(|| reject(ErrorKind::BadArgument, format!("unknown revision: {at}")))?;
  let rel = repo.repo_rel(path).ok_or_else(|| {
    reject(
      ErrorKind::PathNotFound,
      format!("{} is outside the repository", path.display()),
    )
  })?;
  let mut versions = Versions::new(repo);
  let Some(top) = versions.at(&at_commit, &rel).map_err(index_error)? else {
    return Err(reject(
      ErrorKind::PathNotFound,
      format!(
        "no file of a supported language at {}: {}",
        repo.short(&at_commit),
        path.display()
      ),
    ));
  };

  // Every declaration, outermost first, with its identity being followed.
  let top_ids = idents(&top);
  let mut rows: Vec<Blamed> = Vec::new();
  let mut follow: Vec<Ident> = Vec::new();
  let mut stack: Vec<(Located, usize)> = compare::top_level(&top)
    .into_iter()
    .rev()
    .map(|l| (l, 0))
    .collect();
  while let Some((l, depth)) = stack.pop() {
    rows.push(Blamed {
      qualified_name: l.qualified_name(),
      kind: l.kind_label(),
      lines: (l.decl.start_line, l.decl.end_line),
      depth,
      commit: None,
      what: "added",
    });
    follow.push(
      top_ids
        .of(l.decl)
        .cloned()
        .unwrap_or_else(|| (l.trail.clone(), 0)),
    );
    for m in compare::members(&top, &l).into_iter().rev() {
      stack.push((m, depth + 1));
    }
  }

  let ignored_revs = ignore_revs(repo, &at_commit);
  // Commits passed over for some declaration they touched: reformats, and
  // commits the repository lists. Sets, since a declaration followed into
  // another file can pass over a commit another one did.
  let mut reformats: HashSet<String> = HashSet::new();
  let mut listed_passed: HashSet<String> = HashSet::new();
  let commits = file_history(repo, &at_commit, &rel).map_err(index_error)?;
  let mut open: Vec<usize> = (0..rows.len()).collect();
  // Per declaration, the commits it came past a merge without: those only
  // the parents it did not come through reach. The history lists them all,
  // and a change a merge did not keep must not take the credit.
  let mut excluded: Vec<Vec<Rc<HashSet<String>>>> = vec![Vec::new(); rows.len()];
  let mut side_only: HashMap<(String, usize), Rc<HashSet<String>>> = HashMap::new();
  for c in commits {
    if open.is_empty() {
      break;
    }
    let head = versions.at(&c.sha, &c.path).map_err(index_error)?;
    let base = versions.before(&c).map_err(index_error)?;
    let m = compare::match_file(base.as_deref(), head.as_deref());
    let head_ids = head.as_deref().map(idents);
    let base_ids = base.as_deref().map(idents);
    let listed = ignored_revs.contains(&c.sha);
    // Whether this commit was passed over for some declaration it touched.
    let mut passed_over = false;
    // Moves in this commit, read once if any declaration needs them.
    let mut moves: Option<Vec<(Vec<String>, usize)>> = None;
    // At a merge, what the other parents supplied, read once for all rows.
    let mut supplied: Option<HashMap<Ident, (Ident, usize)>> = None;
    let mut still_open = Vec::new();
    let merge = c.parents.len() > 1;
    for i in open {
      if excluded[i].iter().any(|set| set.contains(&c.sha)) {
        still_open.push(i);
        continue;
      }
      let pair = m
        .pairs
        .iter()
        .find(|p| head_ids.as_ref().and_then(|ids| ids.of(p.head.decl)) == Some(&follow[i]));
      // At a merge, a declaration another parent already had as the merge
      // has it came from there: no credit for the merge, and the history it
      // follows is that parent's.
      let taken = if merge
        && pair.is_none_or(|p| !p.parts.is_empty() || p.renamed || p.base.trail != p.head.trail)
      {
        if supplied.is_none() {
          supplied =
            Some(supplied_by_others(&mut versions, &c, head.as_deref()).map_err(index_error)?);
        }
        supplied.as_ref().and_then(|s| s.get(&follow[i]).cloned())
      } else {
        None
      };
      if let Some((id, k)) = taken {
        follow[i] = id;
        excluded[i].push(only_other_parents(repo, &c, k, &mut side_only).map_err(index_error)?);
        still_open.push(i);
        continue;
      }
      if let Some(p) = pair {
        let renamed = p.base.trail != p.head.trail;
        // A file git followed through a rename took the declaration with
        // it: a move, as `log` reports it, even with nothing else changed.
        let moved = c.old_path.as_deref().is_some_and(|o| o != c.path);
        let real = renamed || moved || p.parts.iter().any(|x| *x != Part::Format);
        if real && !listed {
          rows[i].commit = Some(c.clone());
          rows[i].what = if moved {
            "moved"
          } else if renamed {
            "renamed"
          } else {
            "modified"
          };
          continue;
        }
        passed_over |= real || !p.parts.is_empty();
        follow[i] = base_ids
          .as_ref()
          .and_then(|ids| ids.of(p.base.decl).cloned())
          .unwrap_or_else(|| (p.base.trail.clone(), 0));
        if merge {
          excluded[i].push(only_other_parents(repo, &c, 0, &mut side_only).map_err(index_error)?);
        }
        still_open.push(i);
      } else {
        // Added here, or moved in from elsewhere: this commit made it what
        // it is here.
        if moves.is_none() {
          moves = Some(moved_trails(repo, &c).map_err(index_error)?);
        }
        // A row naming the declaration itself has to sit where it does: an
        // overload added beside a moved one shares its name.
        let head_start = head_ids
          .as_ref()
          .and_then(|ids| ids.at.get(&follow[i]))
          .map(|l| l.decl.start_line);
        let moved = moves.as_ref().is_some_and(|m| {
          m.iter().any(|(t, line)| {
            holds(t, &follow[i].0) && (t.len() < follow[i].0.len() || Some(*line) == head_start)
          })
        });
        if moved && listed {
          // A listed commit is passed over, moves included: the
          // declaration is followed to where it came from and credited to
          // the first commit there that is neither a reformat nor listed.
          passed_over = true;
          if let Some(credit) = blame_before_move(
            repo,
            &mut versions,
            &c,
            (&follow[i], head_start),
            &ignored_revs,
            &mut reformats,
            &mut listed_passed,
          )? {
            rows[i].commit = Some(credit.commit);
            rows[i].what = credit.what;
            continue;
          }
        }
        rows[i].commit = Some(c.clone());
        rows[i].what = if moved { "moved" } else { "added" };
      }
    }
    if passed_over {
      if listed {
        listed_passed.insert(c.sha.clone());
      } else {
        reformats.insert(c.sha.clone());
      }
    }
    open = still_open;
  }
  Ok(Blame {
    path: rel,
    at: repo.short(&at_commit),
    rows,
    ignored: reformats.len(),
    listed_ignored: listed_passed.len(),
  })
}

/// The credit for a declaration a listed commit `c` moved in (`cur`, at
/// line `head_start` there): its history in the file it came from, from
/// before `c`, passing over reformats and listed commits the way `blame`
/// does, and read no further than the first commit that takes the credit.
/// `None` when the move cannot be traced, which leaves the credit with `c`.
fn blame_before_move(
  repo: &Repo,
  versions: &mut Versions,
  c: &FileCommit,
  (cur, head_start): (&Ident, Option<usize>),
  listed: &HashSet<String>,
  reformats: &mut HashSet<String>,
  listed_passed: &mut HashSet<String>,
) -> Result<Option<Event>, Rejected> {
  let Some(mv) = moved_in(repo, c, &cur.0, head_start).map_err(index_error)? else {
    return Ok(None);
  };
  let id = old_ident(versions, c, &mv, cur.1).map_err(index_error)?;
  // Where it began takes the credit, listed or not; before that, the first
  // commit that is neither listed nor a reformat does.
  let credits = |e: &Event| {
    e.what == "added"
      || !(listed.contains(&e.commit.sha)
        || (e.what == "modified" && e.parts.iter().all(|p| *p == Part::Format)))
  };
  let (events, _) = walk_back(
    repo,
    versions,
    mv.old_path.clone(),
    id,
    format!("{}^", c.sha),
    crate::UNLIMITED,
    false,
    &mut |e| credits(e),
  )?;
  for e in events {
    if credits(&e) {
      return Ok(Some(e));
    }
    if listed.contains(&e.commit.sha) {
      listed_passed.insert(e.commit.sha.clone());
    } else {
      reformats.insert(e.commit.sha.clone());
    }
  }
  Ok(None)
}

// ---------------------------------------------------------------- render

fn lines(r: (usize, usize)) -> String {
  if r.0 == r.1 {
    format!("L{}", r.0)
  } else {
    format!("L{}-{}", r.0, r.1)
  }
}

pub fn log_text(l: &Log) -> String {
  let mut out = format!(
    "# log {} {} in {} from {}: {} commit(s){}\n",
    l.kind,
    l.symbol,
    printable(&l.path),
    l.start,
    l.events.len(),
    if l.truncated {
      " (stopped at --limit; raise it to go further back)"
    } else {
      ""
    }
  );
  for e in &l.events {
    let mut what = e.what.to_string();
    if !e.parts.is_empty() {
      let parts: Vec<&str> = e.parts.iter().map(|p| p.as_str()).collect();
      what = if e.what == "modified" {
        parts.join(",")
      } else {
        format!("{} {}", e.what, parts.join(","))
      };
    }
    if let Some(n) = &e.old_name {
      what.push_str(&format!(" (was {n})"));
    }
    if let Some(p) = &e.old_path {
      what.push_str(&format!(" (from {})", printable(p)));
    }
    out.push_str(&format!(
      "{} {} {}  {}  {}:{}  {}\n",
      e.commit.short,
      e.commit.date,
      printable(&e.commit.author),
      what,
      printable(&e.path),
      lines(e.lines),
      printable(&e.commit.subject)
    ));
    if let Some(p) = &e.patch {
      out.push_str(p);
    }
  }
  out
}

pub fn log_json(l: &Log, pretty: bool) -> String {
  let events: Vec<serde_json::Value> = l
    .events
    .iter()
    .map(|e| {
      let mut v = serde_json::json!({
        "commit": e.commit.sha,
        "short": e.commit.short,
        "date": e.commit.date,
        "author": e.commit.author,
        "subject": e.commit.subject,
        "what": e.what,
        "parts": e.parts.iter().map(|p| p.as_str()).collect::<Vec<_>>(),
        "path": e.path,
        "lines": [e.lines.0, e.lines.1],
      });
      let o = v.as_object_mut().expect("an object");
      if let Some(n) = &e.old_name {
        o.insert("old_name".into(), serde_json::json!(n));
      }
      if let Some(p) = &e.old_path {
        o.insert("old_path".into(), serde_json::json!(p));
      }
      if let Some(p) = &e.patch {
        o.insert("patch".into(), serde_json::json!(p));
      }
      v
    })
    .collect();
  let doc = serde_json::json!({
    "schema": JSON_SCHEMA_LOG,
    "symbol": l.symbol,
    "kind": l.kind,
    "path": l.path,
    "from": l.start,
    "truncated": l.truncated,
    "events": events,
  });
  if pretty {
    serde_json::to_string_pretty(&doc).unwrap_or_else(|_| doc.to_string())
  } else {
    doc.to_string()
  }
}

pub fn blame_text(b: &Blame) -> String {
  let mut skipped = Vec::new();
  if b.ignored > 0 {
    skipped.push(format!("{} formatting-only commit(s)", b.ignored));
  }
  if b.listed_ignored > 0 {
    skipped.push(format!(
      "{} listed in .git-blame-ignore-revs",
      b.listed_ignored
    ));
  }
  let mut out = format!(
    "# blame {} at {}: {} declaration(s){}\n",
    printable(&b.path),
    b.at,
    b.rows.len(),
    if skipped.is_empty() {
      String::new()
    } else {
      format!("; passed over {}", skipped.join(" and "))
    }
  );
  for r in &b.rows {
    let who = match &r.commit {
      Some(c) => format!("{} {} {}", c.short, c.date, printable(&c.author)),
      None => "(not committed)".to_string(),
    };
    let what = if r.what == "modified" {
      String::new()
    } else {
      format!(" ({})", r.what)
    };
    out.push_str(&format!(
      "{}{} {}  {}  {}{}  {}\n",
      "  ".repeat(r.depth),
      r.kind,
      r.qualified_name,
      lines(r.lines),
      who,
      what,
      printable(r.commit.as_ref().map(|c| c.subject.as_str()).unwrap_or(""))
    ));
  }
  out
}

pub fn blame_json(b: &Blame, pretty: bool) -> String {
  let rows: Vec<serde_json::Value> = b
    .rows
    .iter()
    .map(|r| {
      serde_json::json!({
        "qualified_name": r.qualified_name,
        "kind": r.kind,
        "lines": [r.lines.0, r.lines.1],
        "depth": r.depth,
        "what": r.what,
        "commit": r.commit.as_ref().map(|c| serde_json::json!({
          "commit": c.sha, "short": c.short, "date": c.date, "author": c.author, "subject": c.subject,
        })),
      })
    })
    .collect();
  let doc = serde_json::json!({
    "schema": JSON_SCHEMA_BLAME,
    "path": b.path,
    "at": b.at,
    "formatting_only_passed_over": b.ignored,
    "ignore_revs_passed_over": b.listed_ignored,
    "declarations": rows,
  });
  if pretty {
    serde_json::to_string_pretty(&doc).unwrap_or_else(|_| doc.to_string())
  } else {
    doc.to_string()
  }
}

// ---------------------------------------------------------------- entry points

fn emit(command: &str, r: Rejected, json: bool) -> i32 {
  let mut e = crate::cli_error::CliError::new(command, r.kind, r.detail);
  if let Some(h) = r.hint {
    e = e.hint(h);
  }
  if !r.suggestions.is_empty() {
    e = e.extra("suggestions", serde_json::json!(r.suggestions));
  }
  e.emit(json)
}

/// `log` on the command line; returns the exit code.
pub fn run_log(
  symbol: &str,
  path: Option<&Path>,
  rev: &str,
  limit: usize,
  patch: bool,
  json: bool,
  compact: bool,
) -> i32 {
  let repo = match Repo::discover_cwd() {
    Ok(r) => r,
    Err(e) => return emit("log", reject(ErrorKind::BadArgument, e), json),
  };
  match log(&repo, symbol, path, rev, limit, patch) {
    Ok(l) => {
      if json {
        println!("{}", log_json(&l, !compact));
      } else {
        print!("{}", log_text(&l));
      }
      0
    }
    Err(r) => emit("log", r, json),
  }
}

/// `blame` on the command line; returns the exit code.
pub fn run_blame(path: &Path, rev: &str, json: bool, compact: bool) -> i32 {
  let repo = match Repo::discover_cwd() {
    Ok(r) => r,
    Err(e) => return emit("blame", reject(ErrorKind::BadArgument, e), json),
  };
  match blame(&repo, path, rev) {
    Ok(b) => {
      if json {
        println!("{}", blame_json(&b, !compact));
      } else {
        print!("{}", blame_text(&b));
      }
      0
    }
    Err(r) => emit("blame", r, json),
  }
}

fn message(r: Rejected) -> String {
  match r.hint {
    Some(h) => format!("{}\n{}", r.detail, h),
    None => r.detail,
  }
}

#[derive(serde::Deserialize)]
struct LogArgs {
  symbol: String,
  #[serde(default)]
  path: Option<PathBuf>,
  #[serde(default = "crate::defaults::head")]
  rev: String,
  #[serde(default = "crate::defaults::limit")]
  limit: usize,
  #[serde(default)]
  patch: bool,
  #[serde(default)]
  json: bool,
}

/// `log` over MCP.
pub fn run_log_mcp(args: serde_json::Value) -> Result<String, String> {
  let a: LogArgs = serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
  let repo = Repo::discover_cwd()?;
  let l = log(
    &repo,
    &a.symbol,
    a.path.as_deref(),
    &a.rev,
    a.limit,
    a.patch,
  )
  .map_err(message)?;
  Ok(if a.json {
    log_json(&l, true)
  } else {
    log_text(&l)
  })
}

#[derive(serde::Deserialize)]
struct BlameArgs {
  path: PathBuf,
  #[serde(default = "crate::defaults::head")]
  rev: String,
  #[serde(default)]
  json: bool,
}

/// `blame` over MCP.
pub fn run_blame_mcp(args: serde_json::Value) -> Result<String, String> {
  let a: BlameArgs = serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
  let repo = Repo::discover_cwd()?;
  let b = blame(&repo, &a.path, &a.rev).map_err(message)?;
  Ok(if a.json {
    blame_json(&b, true)
  } else {
    blame_text(&b)
  })
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn file_history_reads_paths_whole_and_keeps_a_merge_without_rows() {
    let header = |sha: &str, parents: &str| {
      format!(
        "\x1e{sha}\x1f{}\x1f2026-01-01\x1fAda\x1f{parents}\x1fsubject",
        &sha[..7]
      )
    };
    let mut out: Vec<u8> = Vec::new();
    // A merge that kept one parent's file: a header and no row.
    out.extend(
      header(
        &"m".repeat(40),
        &format!("{} {}", "p".repeat(40), "q".repeat(40)),
      )
      .bytes(),
    );
    out.extend(b"\0\0");
    // A rename into a name holding the record mark itself.
    out.extend(header(&"r".repeat(40), &"o".repeat(40)).bytes());
    out.extend(b"\0\nR100\0old.rs\0new\x1ename.rs\0");
    out.extend(header(&"o".repeat(40), "").bytes());
    out.extend(b"\0\nA\0old.rs\0");
    let commits = parse_file_history(&out, "new\x1ename.rs");
    let got: Vec<(char, &str, Option<&str>, usize)> = commits
      .iter()
      .map(|c| {
        (
          c.status,
          c.path.as_str(),
          c.old_path.as_deref(),
          c.parents.len(),
        )
      })
      .collect();
    assert_eq!(
      got,
      [
        ('M', "new\x1ename.rs", None, 2),
        ('R', "new\x1ename.rs", Some("old.rs"), 1),
        ('A', "old.rs", None, 0),
      ]
    );
  }

  #[test]
  fn patch_headers_use_file_lines() {
    let p = patch(Some((10, "fn f() {\n  1\n}\n")), (12, "fn f() {\n  2\n}\n"));
    assert!(p.starts_with("@@ -10,3 +12,3 @@\n"), "{p}");
    assert!(p.contains("-  1\n+  2\n"), "{p}");
  }

  #[test]
  fn holds_is_a_prefix_test() {
    let t = |s: &str| s.split('.').map(str::to_string).collect::<Vec<_>>();
    assert!(holds(&t("A"), &t("A.b")));
    assert!(holds(&t("A.b"), &t("A.b")));
    assert!(!holds(&t("A.b"), &t("A")));
    assert!(!holds(&t("B"), &t("A.b")));
  }
}
