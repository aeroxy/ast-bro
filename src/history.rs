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
}

/// The commits that touched `path`, newest first, from `start` back,
/// following the file through renames.
pub fn file_history(repo: &Repo, start: &str, path: &str) -> Result<Vec<FileCommit>, String> {
  let out = repo.run(&[
    "log",
    "-z",
    "--follow",
    "-M",
    // A merge whose result differs from every parent resolved something by
    // hand, which can change a declaration; a clean merge only repeats its
    // parents' commits, which are listed themselves.
    "--diff-merges=dense-combined",
    "--name-status",
    "--format=%x1e%H%x1f%h%x1f%as%x1f%an%x1f%s",
    start,
    "--",
    path,
  ])?;
  let mut commits = Vec::new();
  for chunk in out.split(|b| *b == 0x1e).filter(|c| !c.is_empty()) {
    let Some(end) = chunk.iter().position(|b| *b == 0) else {
      continue;
    };
    let header = String::from_utf8_lossy(&chunk[..end]);
    let f: Vec<&str> = header.split('\u{1f}').collect();
    if f.len() < 5 {
      continue;
    }
    let rest: Vec<String> = chunk[end + 1..]
      .split(|b| *b == 0)
      .map(|s| {
        String::from_utf8_lossy(s)
          .trim_start_matches('\n')
          .to_string()
      })
      .filter(|s| !s.is_empty())
      .collect();
    let Some(code) = rest.first() else {
      continue;
    };
    let status = code.chars().next().unwrap_or('M');
    let (path, old_path) = if matches!(status, 'R' | 'C') {
      (
        rest.get(2).cloned().unwrap_or_default(),
        rest.get(1).cloned(),
      )
    } else {
      (rest.get(1).cloned().unwrap_or_default(), None)
    };
    commits.push(FileCommit {
      sha: f[0].to_string(),
      short: f[1].to_string(),
      date: f[2].to_string(),
      author: f[3].to_string(),
      subject: f[4..].join("\u{1f}"),
      status,
      path,
      old_path,
    });
  }
  Ok(commits)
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

  /// The file at `<commit>:<path>`.
  fn at(&mut self, commit: &str, path: &str) -> Option<Rc<Version>> {
    let key = format!("{commit}:{path}");
    if let Some(v) = self.cache.get(&key) {
      return v.clone();
    }
    let v = self
      .repo
      .read_file(commit, path)
      .and_then(|bytes| Version::parse(path, bytes))
      .map(Rc::new);
    self.cache.insert(key, v.clone());
    v
  }

  /// The file as it was before `c`, at its first parent.
  fn before(&mut self, c: &FileCommit) -> Option<Rc<Version>> {
    if c.status == 'A' {
      return None;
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
}

fn reject(kind: ErrorKind, detail: impl Into<String>) -> Rejected {
  Rejected {
    kind,
    detail: detail.into(),
    hint: None,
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
  let target = path
    .map(Path::to_path_buf)
    .unwrap_or_else(|| PathBuf::from("."));
  let resolved = tree
    .resolve_paths(std::slice::from_ref(&target))
    .map_err(|e| reject(ErrorKind::IndexError, e))?;
  if resolved.typed.is_empty() {
    return Err(reject(
      ErrorKind::PathNotFound,
      format!("path not found at {}: {}", tree.label(), target.display()),
    ));
  }
  let mut results = crate::show::collect(&resolved.mirrored);
  tree.remap(&mut results);
  let outcome = crate::show::resolve(results, &[symbol.to_string()], crate::UNLIMITED, true);
  let mut found: Vec<(String, String, String, usize)> = Vec::new();
  for f in &outcome.files {
    let rel = repo
      .repo_rel(&f.result.path)
      .unwrap_or_else(|| f.result.path.to_string_lossy().into_owned());
    for m in &f.matches {
      found.push((
        rel.clone(),
        m.qualified_name.clone(),
        m.kind.clone(),
        m.start_line,
      ));
    }
  }
  match found.len() {
    0 => Err(reject(
      ErrorKind::SymbolNotFound,
      format!(
        "no symbol matching '{symbol}' in {} file(s) searched at {}",
        outcome.files_scanned,
        tree.label()
      ),
    )),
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
  let mut events: Vec<Event> = Vec::new();
  let mut truncated = false;
  let mut cur_path = rel.clone();
  // Overloads share a name, so the declaration is followed by its name and
  // its place among the declarations that share it. `locate` refused a
  // name more than one declaration answers to, so the one it found is the
  // only declaration of that name in its file; its identity is read off
  // the parsed file rather than off its dotted name, which a Markdown
  // heading's own dots (`Release 1.2`) would split.
  let mut cur: Ident = versions
    .at(&start_commit, &rel)
    .and_then(|v| {
      idents(&v)
        .at
        .into_iter()
        .find(|(_, l)| l.qualified_name() == qualified)
        .map(|(id, _)| id)
    })
    .ok_or_else(|| {
      reject(
        ErrorKind::SymbolNotFound,
        format!("{qualified} is not in {rel} at {start}"),
      )
    })?;
  let mut from = start_commit.clone();

  'files: loop {
    let commits =
      file_history(repo, &from, &cur_path).map_err(|e| reject(ErrorKind::IndexError, e))?;
    for c in commits {
      if events.len() >= limit {
        truncated = true;
        break 'files;
      }
      let head = versions.at(&c.sha, &c.path);
      let base = versions.before(&c);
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
        if !p.parts.is_empty() || p.renamed || p.base.trail != p.head.trail || from_file.is_some() {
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
        }
        cur = base_ids
          .as_ref()
          .and_then(|ids| ids.of(p.base.decl).cloned())
          .unwrap_or_else(|| (p.base.trail.clone(), 0));
      } else if m.added.iter().any(|a| holds(&a.trail, &cur.0)) {
        // Added here, on its own or inside something added: unless it
        // moved in, from another file or from another parent in this one.
        let h = head_ids.as_ref().and_then(|ids| ids.at.get(&cur).cloned());
        if let Some((old_path, old_trail, row_parts)) = moved_in(repo, &c, &cur.0) {
          if let Some(h) = &h {
            let from_file = (old_path != c.path).then(|| old_path.clone());
            let mut e = event("moved", row_parts, h, None, from_file);
            e.old_name = Some(old_trail.join(".")).filter(|n| *n != h.qualified_name());
            events.push(e);
          }
          cur_path = old_path;
          cur = (old_trail, 0);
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
  Ok(Log {
    symbol: qualified,
    path: rel,
    kind,
    start: repo.short(&start_commit),
    events,
    truncated,
  })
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

/// When commit `c` moved the declaration at `trail` (in `c.path`) in — from
/// another file, or from another parent in this one, on its own or inside
/// a type that moved: where it was, and its name there.
fn moved_in(
  repo: &Repo,
  c: &FileCommit,
  trail: &[String],
) -> Option<(String, Vec<String>, Vec<Part>)> {
  let parent = repo.parent(&c.sha)?;
  let range = Range {
    base: Side::Commit(parent),
    head: Side::Commit(c.sha.clone()),
    spec: format!("{}^!", c.short),
    label: String::new(),
  };
  let cs = crate::changes::compute(repo, range, &[]).ok()?;
  let found = cs.rows().find_map(|(f, r)| {
    let moved = r.old_path.is_some() || r.old_qualified_name.is_some();
    let row_trail = r.trail.clone();
    if f.path() != c.path || !moved || !holds(&row_trail, trail) {
      return None;
    }
    // The row is the declaration or a type holding it: its old name, with
    // the rest of the declaration's name under it.
    let old_container = r.old_trail.clone().unwrap_or_else(|| r.trail.clone());
    let mut old_trail = old_container;
    old_trail.extend(trail[row_trail.len()..].iter().cloned());
    Some((
      r.old_path.clone().unwrap_or_else(|| c.path.clone()),
      old_trail,
      if row_trail.len() == trail.len() {
        r.parts.clone()
      } else {
        Vec::new()
      },
    ))
  });
  found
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

/// The names, in `c.path`, of the declarations commit `c` moved there.
fn moved_trails(repo: &Repo, c: &FileCommit) -> Vec<Vec<String>> {
  let Some(parent) = repo.parent(&c.sha) else {
    return Vec::new();
  };
  let range = Range {
    base: Side::Commit(parent),
    head: Side::Commit(c.sha.clone()),
    spec: format!("{}^!", c.short),
    label: String::new(),
  };
  let Ok(cs) = crate::changes::compute(repo, range, &[]) else {
    return Vec::new();
  };
  let trails: Vec<Vec<String>> = cs
    .rows()
    .filter(|(f, r)| f.path() == c.path && r.status == crate::changes::Status::Moved)
    .map(|(_, r)| r.trail.clone())
    .collect();
  trails
}

/// Commit ids `.git-blame-ignore-revs` lists, in the working tree or at
/// `at`: one per line, `#` comments allowed.
fn ignore_revs(repo: &Repo, at: &str) -> HashSet<String> {
  let text = std::fs::read(repo.root.join(".git-blame-ignore-revs"))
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
  let Some(top) = versions.at(&at_commit, &rel) else {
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
  let (mut ignored, mut listed_ignored) = (0, 0);
  let commits =
    file_history(repo, &at_commit, &rel).map_err(|e| reject(ErrorKind::IndexError, e))?;
  let mut open: Vec<usize> = (0..rows.len()).collect();
  for c in commits {
    if open.is_empty() {
      break;
    }
    let head = versions.at(&c.sha, &c.path);
    let base = versions.before(&c);
    let m = compare::match_file(base.as_deref(), head.as_deref());
    let head_ids = head.as_deref().map(idents);
    let base_ids = base.as_deref().map(idents);
    let listed = ignored_revs.contains(&c.sha);
    // Whether this commit was passed over for some declaration it touched.
    let mut passed_over = false;
    // Moves in this commit, read once if any declaration needs them.
    let mut moves: Option<HashMap<Vec<String>, ()>> = None;
    let mut still_open = Vec::new();
    for i in open {
      let pair = m
        .pairs
        .iter()
        .find(|p| head_ids.as_ref().and_then(|ids| ids.of(p.head.decl)) == Some(&follow[i]));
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
        still_open.push(i);
      } else {
        // Added here, or moved in from elsewhere: this commit made it what
        // it is here.
        let moved = moves
          .get_or_insert_with(|| {
            moved_trails(repo, &c)
              .into_iter()
              .map(|t| (t, ()))
              .collect()
          })
          .keys()
          .any(|t| holds(t, &follow[i].0));
        rows[i].commit = Some(c.clone());
        rows[i].what = if moved { "moved" } else { "added" };
      }
    }
    if passed_over {
      if listed {
        listed_ignored += 1;
      } else {
        ignored += 1;
      }
    }
    open = still_open;
  }
  Ok(Blame {
    path: rel,
    at: repo.short(&at_commit),
    rows,
    ignored,
    listed_ignored,
  })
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
