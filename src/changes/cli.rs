//! `diff` on the command line and over MCP.

use std::path::{Path, PathBuf};

use crate::cli_error::{CliError, ErrorKind};
use crate::git::Repo;

use super::range::{self, Range, Side};

/// A rejected call: what kind, and what to say.
pub struct Rejected {
  pub kind: ErrorKind,
  pub detail: String,
  pub hint: Option<String>,
}

impl Rejected {
  fn new(kind: ErrorKind, detail: impl Into<String>) -> Self {
    Rejected {
      kind,
      detail: detail.into(),
      hint: None,
    }
  }

  fn hint(mut self, h: impl Into<String>) -> Self {
    self.hint = Some(h.into());
    self
  }

  pub fn into_cli(self, command: &str) -> CliError {
    let mut e = CliError::new(command, self.kind, self.detail);
    if let Some(h) = self.hint {
      e = e.hint(h);
    }
    e
  }

  pub fn message(&self) -> String {
    match &self.hint {
      Some(h) => format!("{}\n{}", self.detail, h),
      None => self.detail.clone(),
    }
  }
}

/// Range syntax (`A..B`, `A...B`, `R^!`). A `.` or `..` path component is a
/// path (`../Cargo.toml`, `./x..y`): no ref can hold one.
fn looks_like_range(s: &str) -> bool {
  let explicit_path = s.split(['/', '\\']).any(|c| c == "." || c == "..");
  !explicit_path && (s.contains("..") || s.ends_with("^!"))
}

/// Split `diff`'s positionals into a range and paths: `[RANGE] [PATH…]`,
/// or `RANGE -- PATH…` when a name could be either. A first argument that
/// exists on disk (or in HEAD or the index) is a path, even one named like
/// a range (`config..old.rs`); otherwise range syntax is a range, and
/// anything else has to name a commit.
pub fn split_args(
  repo: &Repo,
  args: &[String],
  after_dashes: &[PathBuf],
) -> Result<(Option<String>, Vec<PathBuf>), Rejected> {
  if !after_dashes.is_empty() {
    if args.len() > 1 {
      return Err(Rejected::new(
        ErrorKind::BadArgument,
        format!("`diff` takes one range before `--`, got {}", args.len()),
      ));
    }
    return Ok((args.first().cloned(), after_dashes.to_vec()));
  }
  let Some(first) = args.first() else {
    return Ok((None, Vec::new()));
  };
  let rest: Vec<PathBuf> = args[1..].iter().map(PathBuf::from).collect();
  let range_like = looks_like_range(first);
  // A path is one that exists on disk, or that HEAD or the index still has:
  // `diff deleted.rs` asks about a file the working tree no longer holds.
  if Path::new(first).exists() || tracked(repo, Path::new(first)) {
    let also_revision = if range_like {
      range::resolve(repo, Some(first), false).is_ok()
    } else {
      repo.resolve_commit(first).is_some()
    };
    if also_revision {
      eprintln!(
        "# note: '{first}' names both a path and a revision; read as a path. \
         For the revision, write `diff {first} -- <paths>`."
      );
    }
    return Ok((None, args.iter().map(PathBuf::from).collect()));
  }
  if range_like {
    return Ok((Some(first.clone()), rest));
  }
  if repo.resolve_commit(first).is_some() {
    return Ok((Some(first.clone()), rest));
  }
  Err(
    Rejected::new(
      ErrorKind::BadArgument,
      format!("'{first}' is neither a revision nor a path"),
    )
    .hint("Name a range (`main..HEAD`, `main...HEAD`, `<sha>^!`), one ref (`main`, read as `main...HEAD`), or paths that exist."),
  )
}

/// Whether HEAD or the index holds `path`, as a file or a directory.
fn tracked(repo: &Repo, path: &Path) -> bool {
  let Some(rel) = repo.repo_rel(path) else {
    return false;
  };
  if rel.is_empty() {
    return true;
  }
  let in_head = repo
    .resolve_commit("HEAD")
    .and_then(|h| repo.ls_tree(&h, std::slice::from_ref(&rel), false).ok())
    .is_some_and(|e| !e.is_empty());
  in_head || in_index(repo, &rel)
}

/// Whether the index holds `rel` or anything under it.
fn in_index(repo: &Repo, rel: &str) -> bool {
  repo
    .run(&["ls-files", "-z", "--cached", "--", rel])
    .is_ok_and(|out| !out.is_empty())
}

/// Resolve the range and the paths, and read the change.
pub fn change_set(
  repo: &Repo,
  spec: Option<&str>,
  staged: bool,
  paths: &[PathBuf],
) -> Result<super::ChangeSet, Rejected> {
  let range =
    range::resolve(repo, spec, staged).map_err(|e| Rejected::new(ErrorKind::BadArgument, e))?;
  let specs = pathspecs(repo, &range, paths)?;
  super::compute(repo, range, &specs).map_err(|e| Rejected::new(ErrorKind::IndexError, e))
}

/// Repository-relative pathspecs for `paths`, rejecting a path that is
/// nowhere — not on disk, not at either side — since an empty diff of it
/// would read as "nothing changed there".
fn pathspecs(repo: &Repo, range: &Range, paths: &[PathBuf]) -> Result<Vec<String>, Rejected> {
  let mut specs = Vec::new();
  let mut missing = Vec::new();
  for p in paths {
    let Some(rel) = repo.repo_rel(p) else {
      return Err(Rejected::new(
        ErrorKind::PathNotFound,
        format!("{} is outside the repository", p.display()),
      ));
    };
    if rel.is_empty() {
      // The top level: every file, which is no pathspec at all (git takes
      // an empty one as an error).
      return Ok(Vec::new());
    }
    let somewhere = p.exists()
      || [&range.base, &range.head].iter().any(|side| match side {
        Side::Commit(c) => repo
          .ls_tree(c, std::slice::from_ref(&rel), false)
          .map(|e| !e.is_empty())
          .unwrap_or(false),
        Side::Index => in_index(repo, &rel),
        _ => false,
      });
    if !somewhere {
      missing.push(p.display().to_string());
    }
    specs.push(rel);
  }
  if !missing.is_empty() {
    return Err(Rejected::new(
      ErrorKind::PathNotFound,
      format!(
        "path not found on disk or at either side: {}",
        missing.join(", ")
      ),
    ));
  }
  Ok(specs)
}

/// `diff` on the command line; returns the exit code.
pub fn run(
  args: &[String],
  after_dashes: &[PathBuf],
  staged: bool,
  limit: usize,
  json: bool,
  compact: bool,
) -> i32 {
  let repo = match Repo::discover_cwd() {
    Ok(r) => r,
    Err(e) => return CliError::new("diff", ErrorKind::BadArgument, e).emit(json),
  };
  let cs = split_args(&repo, args, after_dashes)
    .and_then(|(spec, paths)| change_set(&repo, spec.as_deref(), staged, &paths));
  match cs {
    Ok(cs) => {
      if json {
        println!("{}", super::render::json(&cs, limit, !compact));
      } else {
        print!("{}", super::render::text(&cs, &repo.prefix, limit));
      }
      0
    }
    Err(r) => r.into_cli("diff").emit(json),
  }
}

#[derive(serde::Deserialize)]
pub struct McpArgs {
  #[serde(default)]
  range: Option<String>,
  #[serde(default)]
  paths: Vec<PathBuf>,
  #[serde(default)]
  staged: bool,
  #[serde(default = "crate::defaults::limit")]
  limit: usize,
  #[serde(default)]
  json: bool,
}

/// `diff` over MCP: the same answer, errors on the error channel.
pub fn run_mcp(args: serde_json::Value) -> Result<String, String> {
  let a: McpArgs = serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
  let repo = Repo::discover_cwd()?;
  let cs = change_set(&repo, a.range.as_deref(), a.staged, &a.paths).map_err(|r| r.message())?;
  Ok(if a.json {
    super::render::json(&cs, a.limit, true)
  } else {
    super::render::text(&cs, &repo.prefix, a.limit)
  })
}
