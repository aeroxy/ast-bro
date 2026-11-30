//! `--rev <REV>` on `map`, `digest` and `show`: the answer as of a commit,
//! with no checkout.
//!
//! The paths a call names are written out of the object store into a
//! temporary mirror that keeps their repository-relative layout, together
//! with the ignore files of every directory above them
//! ([`crate::git::Repo::materialize`]). The unchanged walk / parse / match
//! pipeline then runs over the mirror, and every result is spelled back the
//! way the caller typed its path. Running the same pipeline over real files
//! is what keeps `map --rev X src` identical to `map src` in a checkout of
//! `X`: a git-backed walker would be a second set of filter rules to keep in
//! step with the first.
//!
//! The mirror is a [`tempfile::TempDir`], removed when the [`RevTree`] that
//! owns it drops — which is why the callers return their errors instead of
//! exiting while one is alive (`process::exit` runs no destructors).

use std::path::{Component, Path, PathBuf};

use crate::core::ParseResult;
use crate::git::Repo;

/// What a path the caller typed names at the revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum At {
  File,
  Dir,
  /// A glob pattern; whether it matches anything is known once mirrored.
  Glob,
  Missing,
}

/// The paths of a call, split by what they name at a revision.
#[derive(Debug, Default)]
pub struct Resolved {
  /// The paths that name something there, as typed.
  pub typed: Vec<PathBuf>,
  /// Where each of them sits in the mirror.
  pub mirrored: Vec<PathBuf>,
  /// What each of them is.
  pub kinds: Vec<At>,
  /// The paths that name nothing there, as typed.
  pub missing: Vec<String>,
}

/// A revision the caller named, resolved to a commit, and the mirror of the
/// paths read at it.
pub struct RevTree {
  repo: Repo,
  /// The revision as typed.
  pub rev: String,
  /// The commit it names.
  pub commit: String,
  short: String,
  mirror: Option<tempfile::TempDir>,
  /// `(typed prefix, mirrored prefix)` for each mirrored path: how a result
  /// found under the second is spelled back as the first.
  prefixes: Vec<(PathBuf, PathBuf)>,
}

impl RevTree {
  /// Resolve `rev` in the repository around the current directory.
  pub fn open(rev: &str) -> Result<RevTree, String> {
    let repo = Repo::discover_cwd()?;
    let commit = repo.resolve_commit(rev).ok_or_else(|| {
      format!("unknown revision: {rev} (no commit by that name in this repository)")
    })?;
    let short = repo.short(&commit);
    Ok(RevTree {
      repo,
      rev: rev.to_string(),
      commit,
      short,
      mirror: None,
      prefixes: Vec::new(),
    })
  }

  /// `4.7.1 (578264a)`: the revision as typed, and the commit it named.
  pub fn label(&self) -> String {
    if self.commit.starts_with(&self.rev) {
      self.short.clone()
    } else {
      format!("{} ({})", self.rev, self.short)
    }
  }

  /// The text header every `--rev` answer starts with, so it cannot be
  /// mistaken for the working tree's.
  pub fn header(&self) -> String {
    format!("# at {}\n", self.label())
  }

  /// `json` with a `rev` object (`{"name", "commit"}`) added at the top.
  pub fn with_json(&self, json: &str, pretty: bool) -> String {
    let Ok(mut v) = serde_json::from_str::<serde_json::Value>(json) else {
      return json.to_string();
    };
    if let Some(obj) = v.as_object_mut() {
      obj.insert(
        "rev".to_string(),
        serde_json::json!({ "name": self.rev, "commit": self.commit }),
      );
    }
    if pretty {
      serde_json::to_string_pretty(&v).unwrap_or_else(|_| json.to_string())
    } else {
      v.to_string()
    }
  }

  /// What each typed path names at the revision. A lookup git could not
  /// answer is an error, never a set of missing paths.
  pub fn classify(&self, paths: &[PathBuf]) -> Result<Vec<At>, String> {
    let rels: Vec<Option<String>> = paths
      .iter()
      .map(|p| {
        if crate::show::looks_like_glob(p) {
          None
        } else {
          self.repo.repo_rel(p)
        }
      })
      .collect();
    let asked: Vec<String> = rels
      .iter()
      .flatten()
      .filter(|r| !r.is_empty())
      .cloned()
      .collect();
    // Many paths (a shell-expanded glob) would overflow the command line;
    // past the budget the whole tree is listed once instead. Directories
    // are listed as entries either way, so a path is classified the same.
    let budget: usize = asked.iter().map(|p| p.len() + 1).sum();
    let entries = if asked.is_empty() {
      Vec::new()
    } else if budget > crate::git::PATHSPEC_BUDGET {
      self.repo.ls_tree_with_dirs(&self.commit, &[])?
    } else {
      self.repo.ls_tree_with_dirs(&self.commit, &asked)?
    };
    let by_path: std::collections::HashMap<&str, &crate::git::TreeEntry> =
      entries.iter().map(|e| (e.path.as_str(), e)).collect();
    Ok(
      paths
        .iter()
        .zip(&rels)
        .map(|(p, rel)| {
          if crate::show::looks_like_glob(p) {
            return glob_at(&self.repo, p);
          }
          match rel {
            None => At::Missing,
            Some(r) if r.is_empty() => At::Dir,
            Some(r) => match by_path.get(r.as_str()) {
              Some(e) if e.kind == "tree" => At::Dir,
              Some(e) if e.is_file() => At::File,
              _ => At::Missing,
            },
          }
        })
        .collect(),
    )
  }

  /// Write `paths` (as classified by [`RevTree::classify`]) into the mirror
  /// and return where each one sits there. A missing path comes back as
  /// where it would sit, which holds nothing, so every check after this one
  /// finds it missing — including one that would otherwise find the same
  /// path in the working tree and answer for the wrong commit.
  pub fn mirror(&mut self, paths: &[PathBuf], kinds: &[At]) -> Result<Vec<PathBuf>, String> {
    let dir = match &self.mirror {
      Some(d) => d.path().to_path_buf(),
      None => {
        let d = tempfile::Builder::new()
          .prefix("ast-bro-rev-")
          .tempdir()
          .map_err(|e| format!("cannot create a temporary directory: {e}"))?;
        let p = d.path().to_path_buf();
        self.mirror = Some(d);
        p
      }
    };
    let mut specs: Vec<String> = Vec::new();
    let mut out: Vec<PathBuf> = Vec::new();
    for (i, (p, kind)) in paths.iter().zip(kinds).enumerate() {
      match kind {
        At::Missing => out.push(match self.repo.repo_rel(p) {
          Some(rel) if !rel.is_empty() => join_rel(&dir, &rel),
          // Outside the repository: a name nothing in the mirror can hold.
          _ => dir.join(".ast-bro-missing").join(i.to_string()),
        }),
        At::File | At::Dir => {
          let rel = self.repo.repo_rel(p).unwrap_or_default();
          let mirrored = join_rel(&dir, &rel);
          if *kind == At::Dir {
            // A directory holding only symlinks or submodules gets no file
            // written under it, and is still a directory at the revision.
            std::fs::create_dir_all(&mirrored)
              .map_err(|e| format!("cannot write the revision's files: {e}"))?;
          }
          specs.push(rel);
          self.prefixes.push((p.clone(), mirrored.clone()));
          out.push(mirrored);
        }
        At::Glob => {
          let (typed_prefix, pattern) = split_glob(p);
          // `classify` let through only a glob whose prefix is inside the
          // repository and whose pattern never climbs back out of it.
          let Some(rel_prefix) = self.repo.repo_rel(&typed_prefix) else {
            out.push(dir.join(".ast-bro-missing").join(i.to_string()));
            continue;
          };
          let mirrored_prefix = join_rel(&dir, &rel_prefix);
          specs.push(rel_prefix);
          self.prefixes.push((typed_prefix, mirrored_prefix.clone()));
          out.push(mirrored_prefix.join(pattern));
        }
      }
    }
    if !specs.is_empty() {
      self.repo.materialize(&self.commit, &specs, &dir)?;
    }
    // Longest mirrored prefix first, so a result under both `src` and
    // `src/a` is spelled from the more specific of the two.
    self
      .prefixes
      .sort_by_key(|(_, m)| std::cmp::Reverse(m.components().count()));
    Ok(out)
  }

  /// Split `paths` the way a walk of the working tree splits them
  /// (`split_existing`): the ones that name something at the revision,
  /// mirrored, and the ones that do not, as typed. A glob that matches
  /// nothing there is missing, as it is on disk.
  pub fn resolve_paths(&mut self, paths: &[PathBuf]) -> Result<Resolved, String> {
    let kinds = self.classify(paths)?;
    let wanted: Vec<(PathBuf, At)> = paths
      .iter()
      .cloned()
      .zip(kinds)
      .filter(|(_, k)| *k != At::Missing)
      .collect();
    let (typed, kinds): (Vec<PathBuf>, Vec<At>) = wanted.into_iter().unzip();
    let mirrored = self.mirror(&typed, &kinds)?;
    let mut out = Resolved::default();
    for ((t, m), k) in typed.into_iter().zip(mirrored).zip(&kinds) {
      if *k == At::Glob && !crate::path_glob::pattern_matches_any(&m) {
        continue;
      }
      out.kinds.push(*k);
      out.typed.push(t);
      out.mirrored.push(m);
    }
    out.missing = paths
      .iter()
      .filter(|p| !out.typed.contains(p))
      .map(|p| p.display().to_string())
      .collect();
    Ok(out)
  }

  /// The caller's spelling of a path inside the mirror.
  pub fn display(&self, mirrored: &Path) -> PathBuf {
    for (typed, m) in &self.prefixes {
      if let Ok(rest) = mirrored.strip_prefix(m) {
        return if rest.as_os_str().is_empty() {
          typed.clone()
        } else {
          typed.join(rest)
        };
      }
    }
    mirrored.to_path_buf()
  }

  /// Spell every result's path the way the caller typed it.
  pub fn remap(&self, results: &mut [ParseResult]) {
    for r in results {
      r.path = self.display(&r.path);
    }
  }

  /// Whether `path` exists in the working tree, for the hint that a path
  /// missing at the revision is only missing there.
  pub fn in_worktree_hint(&self, path: &Path) -> Option<String> {
    path.exists().then(|| {
      format!(
        "{} exists in the working tree but not at {}.",
        path.display(),
        self.label()
      )
    })
  }
}

/// What a glob names at a revision: a pattern to expand in the mirror, or
/// nothing when it cannot stay inside the repository — a literal prefix
/// outside it, or a `..` after the first wildcard, which would expand
/// above the mirror into whatever the machine holds there.
fn glob_at(repo: &Repo, p: &Path) -> At {
  let (prefix, pattern) = split_glob(p);
  let climbs = pattern
    .components()
    .any(|c| matches!(c, Component::ParentDir));
  if climbs || repo.repo_rel(&prefix).is_none() {
    At::Missing
  } else {
    At::Glob
  }
}

/// `dir/<rel>`, where `rel` is `/`-separated and may be empty.
fn join_rel(dir: &Path, rel: &str) -> PathBuf {
  let mut p = dir.to_path_buf();
  for part in rel.split('/').filter(|s| !s.is_empty()) {
    p.push(part);
  }
  p
}

/// `src/**/*.rs` → (`src`, `**/*.rs`): the components before the first one
/// carrying a glob metacharacter, and the rest.
fn split_glob(p: &Path) -> (PathBuf, PathBuf) {
  let mut prefix = PathBuf::new();
  let mut rest = PathBuf::new();
  let mut in_pattern = false;
  for c in p.components() {
    let is_glob =
      matches!(c, Component::Normal(s) if s.to_string_lossy().contains(['*', '?', '[']));
    if is_glob {
      in_pattern = true;
    }
    if in_pattern {
      rest.push(c);
    } else {
      prefix.push(c);
    }
  }
  (prefix, rest)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn split_glob_keeps_the_literal_directories() {
    let (a, b) = split_glob(Path::new("src/**/*.rs"));
    assert_eq!(a, Path::new("src"));
    assert_eq!(b, Path::new("**/*.rs"));
    let (a, b) = split_glob(Path::new("*.rs"));
    assert_eq!(a, Path::new(""));
    assert_eq!(b, Path::new("*.rs"));
  }

  #[test]
  fn a_path_is_classified_the_same_past_the_pathspec_budget() {
    let r = crate::git::test_repo::TestRepo::new();
    r.write("src/deep/a.rs", "fn a() {}\n");
    let c = r.commit("one");
    let tree = RevTree {
      repo: Repo::discover(r.path()).unwrap(),
      rev: c.clone(),
      commit: c,
      short: String::new(),
      mirror: None,
      prefixes: Vec::new(),
    };
    let few = vec![
      r.path().join("src"),
      r.path().join("src/deep"),
      r.path().join("src/deep/a.rs"),
      r.path().join("nope.rs"),
    ];
    let small = tree.classify(&few).unwrap();
    assert_eq!(small, [At::Dir, At::Dir, At::File, At::Missing]);
    // Enough names to be listed from the whole tree instead.
    let mut many = few.clone();
    many.extend((0..400).map(|i| r.path().join(format!("filler/{}/x{i}.rs", "y".repeat(20)))));
    let big = tree.classify(&many).unwrap();
    assert_eq!(big[..4], small[..]);
    assert!(big[4..].iter().all(|k| *k == At::Missing));
  }

  #[test]
  fn join_rel_skips_empty_parts() {
    assert_eq!(join_rel(Path::new("/m"), ""), Path::new("/m"));
    assert_eq!(join_rel(Path::new("/m"), "a/b"), Path::new("/m/a/b"));
  }
}
