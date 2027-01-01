//! Shared file-walk filtering used by every ast-bro subcommand.
//!
//! Two layers on top of `ignore::WalkBuilder`'s default `.gitignore` handling:
//!
//! 1. **`.ast-bro-ignore`** — a custom gitignore-syntax file that lets a
//!    repo exclude paths from ast-bro specifically without polluting
//!    `.gitignore`. Useful for things like generated fixtures that you want
//!    git-tracked but not analysed.
//! 2. **Hardcoded denylist** — directories almost no one wants ast-bro to
//!    walk into (build outputs, dependency caches, vendored deps). A safety
//!    net for repos that forget to gitignore these.
//!
//! Both are applied uniformly across `outline`, `digest`, `show`,
//! `implements`, and the new `search` / `find-related` / `index` commands.

use crate::project_root::find_root_for;
use ignore::WalkBuilder;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// Directories we always skip — even if `.gitignore` doesn't list them.
///
/// Synced with the file-selection plan. New entries should be ones that:
///   - virtually never contain searchable user code
///   - are huge enough to slow indexing meaningfully
///   - have a stable, conventional name
pub const HARDCODED_IGNORE_DIRS: &[&str] = &[
  // VCS
  ".git",
  ".hg",
  ".svn",
  ".jj",
  // Python
  "__pycache__",
  ".venv",
  "venv",
  ".tox",
  ".mypy_cache",
  ".pytest_cache",
  ".ruff_cache",
  // JS/TS
  "node_modules",
  ".next",
  ".nuxt",
  ".turbo",
  ".parcel-cache",
  // Build outputs; see also `OUTPUT_DIRS`
  "dist",
  ".eggs",
  // Other
  ".cache",
  ".gradle",
  ".idea",
  ".vscode",
  // Self (keep legacy name during transition)
  ".ast-bro",
  ".ast-outline",
];

/// Directories a Mix project fills with fetched dependencies and build
/// output. Skipped only beside a `mix.exs`: `deps` is a common name for
/// source code elsewhere, and a Mix project without `.git` gets no help
/// from its `.gitignore`.
const MIX_OUTPUT_DIRS: &[&str] = &["deps", "_build"];

/// Directories that mostly hold build output, and now and then the source of a
/// package that has such a name: `com.google.devtools.build`, Next.js's
/// `packages/next/src/build` (#354). Skipped unless [`is_source_dir`] says so.
const OUTPUT_DIRS: &[&str] = &["build", "out", "target"];

/// The files that a build writes its output beside.
const BUILD_FILES: &[&str] = &[
  "Cargo.toml",
  "package.json",
  "pom.xml",
  "build.gradle",
  "build.gradle.kts",
  "build.sbt",
  "pyproject.toml",
  "setup.py",
  "CMakeLists.txt",
  "Makefile",
];

/// Wire `.ast-bro-ignore` into a `WalkBuilder`, and keep the walk out of the
/// directories that are skipped for their name and of linked worktrees of the
/// repository it starts in ([`LinkedWorktrees::skips`]).
///
/// Call this on every walker that should observe ast-bro's per-repo
/// excludes. The `ignore` crate prunes what is left out before recursing into it —
/// much faster than visiting every entry and post-filtering. A walker that sets its
/// own `filter_entry` replaces the one set here, so it must ask
/// [`LinkedWorktrees::skips`] itself, as the walk over several roots does.
///
/// Also accepts `.ast-outline-ignore` for backward compatibility. If only the
/// old file exists, it is auto-renamed to `.ast-bro-ignore` with a stderr
/// notice.
pub fn add_filters(builder: &mut WalkBuilder, repo_root: &Path) {
  let new_name = ".ast-bro-ignore";
  let old_name = ".ast-outline-ignore";
  let rename_failed = migrate_legacy_ignore_file(repo_root, new_name, old_name);
  if rename_failed {
    builder.add_custom_ignore_filename(old_name);
  }
  builder.add_custom_ignore_filename(new_name);
  let worktrees = LinkedWorktrees::of(&[repo_root]);
  builder.filter_entry(move |entry| !worktrees.skips(entry));
}

/// The linked worktrees of the repositories a walk starts in, which the walk does
/// not enter (#187).
///
/// A worktree (`git worktree add .claude/worktrees/wt1`) is a second checkout of
/// the same repository, not more code, and git leaves its directory untracked
/// rather than ignored, so a walk from the repository's root read every file
/// twice: `callers` counted each call site twice and `show` returned each
/// definition twice. A worktree keeps a `.git` file whose `gitdir:` names
/// `<repository>/.git/worktrees/<name>`, the only kind of git directory that
/// holds a `commondir` file, which names the repository's own git directory.
/// A submodule's checkout (`.git/modules/<name>`, no `commondir`), a clone with
/// its own `.git` directory, and a worktree of an unrelated repository are
/// other code, and are walked. A worktree of a submodule is skipped too, since
/// its common git directory lies under the repository's. A walk that starts
/// inside a worktree walks it, and a file named on the command line is read
/// wherever it is. A walk over several roots leaves out the worktrees of each
/// root's repository.
///
/// Git's metadata is read only from regular files, so a FIFO standing in for
/// one cannot hold the walk (#163), and an entry that cannot be read is walked,
/// as every entry was before.
#[derive(Debug, Clone)]
pub struct LinkedWorktrees {
  /// The common git directory of each repository a root lies in, canonical;
  /// empty when none lies in a repository, where no worktree is anyone's copy.
  common_dirs: Vec<PathBuf>,
}

impl LinkedWorktrees {
  /// The worktrees of the repositories the directories among `roots` belong
  /// to. A file root has nothing beneath it to leave out.
  pub fn of<P: AsRef<Path>>(roots: &[P]) -> Self {
    let mut common_dirs = Vec::new();
    for root in roots.iter().map(AsRef::as_ref).filter(|r| r.is_dir()) {
      let common = fs::canonicalize(root).ok().and_then(|root| {
        root
          .ancestors()
          .find_map(|dir| match fs::symlink_metadata(dir.join(".git")) {
            Ok(meta) if meta.is_dir() => Some(common_git_dir(&dir.join(".git"))),
            Ok(meta) if meta.is_file() => Some(git_dir_of(dir).and_then(|g| common_git_dir(&g))),
            _ => None,
          })
          .flatten()
      });
      if let Some(common) = common.filter(|c| !common_dirs.contains(c)) {
        common_dirs.push(common);
      }
    }
    LinkedWorktrees { common_dirs }
  }

  /// Whether a walk should leave out `entry`: a directory below the walk's root
  /// that is one of these worktrees, or is skipped for its name.
  pub fn skips(&self, entry: &ignore::DirEntry) -> bool {
    entry.depth() > 0
      && entry.file_type().is_some_and(|t| t.is_dir())
      && (is_skipped_dir(entry.path()) || self.contains(entry.path()))
  }

  /// Whether `dir` is a linked worktree of one of these repositories. It costs
  /// one `stat` for a directory without a `.git` file.
  pub fn contains(&self, dir: &Path) -> bool {
    if self.common_dirs.is_empty()
      || !fs::symlink_metadata(dir.join(".git")).is_ok_and(|m| m.is_file())
    {
      return false;
    }
    let Some(git_dir) = git_dir_of(dir) else {
      return false;
    };
    // Only a linked worktree's git directory has a `commondir`.
    let Some(named) = git_metadata_line(&git_dir.join("commondir")) else {
      return false;
    };
    fs::canonicalize(git_dir.join(named))
      .is_ok_and(|c| self.common_dirs.iter().any(|common| c.starts_with(common)))
  }
}

/// The git directory a `.git` file in `dir` names (`gitdir: <path>`, relative to
/// `dir` or absolute).
fn git_dir_of(dir: &Path) -> Option<PathBuf> {
  let line = git_metadata_line(&dir.join(".git"))?;
  Some(dir.join(line.strip_prefix("gitdir:")?.trim()))
}

/// The common git directory of `git_dir`, canonical: the one its `commondir`
/// file names, for a linked worktree, or `git_dir` itself.
fn common_git_dir(git_dir: &Path) -> Option<PathBuf> {
  match git_metadata_line(&git_dir.join("commondir")) {
    Some(named) => fs::canonicalize(git_dir.join(named)).ok(),
    None => fs::canonicalize(git_dir).ok(),
  }
}

/// The first line of a git metadata file holding a path (a `.git` file,
/// `commondir`), trimmed. Read through [`open_regular`] and no further than any
/// path git writes, since the directory being walked decides what stands there.
fn git_metadata_line(path: &Path) -> Option<String> {
  use std::io::Read;
  let mut text = String::new();
  open_regular(path)
    .ok()?
    .take(8192)
    .read_to_string(&mut text)
    .ok()?;
  Some(text.lines().next()?.trim().to_string())
}

/// Per-process guard so the `.ast-outline-ignore` -> `.ast-bro-ignore`
/// rename is attempted at most once per repo root. Returns `true` when a
/// previous (or current) attempt left the legacy file in place, so the
/// caller should keep the legacy filename registered as a fallback.
fn migrate_legacy_ignore_file(repo_root: &Path, new_name: &str, old_name: &str) -> bool {
  // The walker accepts file paths too (e.g. `ast-bro run -p X a.rs b.rs`);
  // those flow in here as `repo_root`. `repo_root.join(".ast-bro-ignore")`
  // on a file path is nonsensical, so skip the migration attempt entirely
  // — and don't cache the file-path key, since it can't represent a repo.
  if !repo_root.is_dir() {
    return false;
  }
  static STATE: OnceLock<Mutex<HashMap<PathBuf, bool>>> = OnceLock::new();
  let map = STATE.get_or_init(|| Mutex::new(HashMap::new()));
  let mut guard = map.lock().unwrap();
  if let Some(&needs_fallback) = guard.get(repo_root) {
    return needs_fallback;
  }
  let new_path = repo_root.join(new_name);
  let old_path = repo_root.join(old_name);
  let needs_fallback = if old_path.exists() && !new_path.exists() {
    match fs::rename(&old_path, &new_path) {
      Err(e) => {
        eprintln!("warning: could not rename {old_name} -> {new_name}: {e}");
        true
      }
      Ok(()) => {
        eprintln!("info: auto-renamed {old_name} -> {new_name}");
        false
      }
    }
  } else {
    false
  };
  guard.insert(repo_root.to_path_buf(), needs_fallback);
  needs_fallback
}

/// A stable on-disk identity for a walked file — the key that answers "have I
/// already seen this file?" when a walk is given overlapping roots.
///
/// A path as walked is a *display* string, not an identity: results are rooted
/// at the spelling of the root they came from, so `map src ./src` reaches one
/// file as both `src/a.rs` and `./src/a.rs`, and `map src src/sub` reaches one
/// file twice by the same spelling. `PathBuf` equality compares components, so
/// it folds an interior `.` away on its own but keeps a leading `./`, a `..`
/// traversal, and of course a symlink.
///
/// `canonicalize` is the comparison that actually answers the question: it
/// resolves `.`, `..` and symlinks against the filesystem instead of guessing
/// lexically, and lexical guessing is the unsafe direction — collapsing
/// `link/../a.rs` by string surgery can declare two *different* files equal
/// and drop one. One `realpath` per walked file is noise beside the read and
/// parse that follows. It fails only for a path that went away mid-walk;
/// falling back to the spelling then keeps a duplicate rather than losing a
/// file, which is the right way round to be wrong.
pub fn file_identity(path: &Path) -> PathBuf {
  path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Whether a walk stays out of `dir` for its name: one of
/// [`HARDCODED_IGNORE_DIRS`], one of `MIX_OUTPUT_DIRS` beside a `mix.exs`, or one
/// of `OUTPUT_DIRS` that holds no source.
///
/// Names are compared case-sensitively; directory names like `node_modules` are
/// conventionally lower-case on every platform.
fn is_skipped_dir(dir: &Path) -> bool {
  let (Some(name), Some(parent)) = (dir.file_name(), dir.parent()) else {
    return false;
  };
  let is_in = |names: &[&str]| names.iter().any(|n| name == *n);
  is_in(HARDCODED_IGNORE_DIRS)
    || is_in(MIX_OUTPUT_DIRS) && parent.join("mix.exs").is_file()
    || is_in(OUTPUT_DIRS) && !is_source_dir(dir, parent)
}

/// Whether a walk from `root` leaves out `path` for the name of a directory above it.
/// The walks ask as they enter one. This is for a file that came from elsewhere, such
/// as a config that another one extends.
pub fn is_left_out(path: &Path, root: &Path) -> bool {
  let above = path.ancestors().skip(1).take_while(|d| *d != root);
  above.into_iter().any(is_skipped_dir)
}

/// Whether `dir`, in `parent`, is a source package that has the name of build
/// output: below a `src` directory of its project, or with a build file of its
/// own. Output stands beside the file that builds it, and can have a `Makefile`.
fn is_source_dir(dir: &Path, parent: &Path) -> bool {
  let has = |d: &Path, f: &str| d.join(f).is_file();
  // `Shop.csproj` for `csproj`, `Shop.xcodeproj` too for `proj`
  let has_project = |d: &Path, kinds: &[&str]| {
    let is_project = |e: fs::DirEntry| {
      let name = e.file_name();
      let extension = Path::new(&name).extension().map(|e| e.to_string_lossy());
      extension.is_some_and(|e| kinds.iter().any(|k| e.ends_with(k)))
    };
    fs::read_dir(d).is_ok_and(|all| all.flatten().any(is_project))
  };
  if BUILD_FILES.iter().any(|f| has(parent, f)) || has_project(parent, &["proj"]) {
    return false;
  }
  // CMake writes a `Makefile`, a `.vcxproj` or an `.xcodeproj` into its output. Beside
  // a directory, a `go.mod` says nothing: Go writes no output there.
  let mut own = BUILD_FILES.iter().filter(|f| **f != "Makefile");
  let dotnet = ["csproj", "fsproj", "vbproj"];
  if own.any(|f| has(dir, f)) || has(dir, "go.mod") || has_project(dir, &dotnet) {
    return true;
  }
  // Up to the project's root, as that can itself lie in a `src`: `~/src/tool`.
  let (Ok(root), Ok(parent)) = (find_root_for(parent), parent.canonicalize()) else {
    return false;
  };
  let mut within = parent.ancestors().take_while(|d| d.starts_with(&root));
  // The root counts too: Go's own sources have their `go.mod` in `src`. A repository
  // that is called `src` does not.
  within.any(|d| d.ends_with("src") && !d.join(".git").exists())
}

/// Path components that denote a test directory (case-insensitive).
///
/// Deliberately excludes bare `integration` — `src/integration/` is a
/// common home for production third-party-integration code, and a false
/// positive here silently hides real callers from `--exclude-tests`
/// output. The unambiguous `integration-tests` / `integration_tests`
/// forms are kept.
const TEST_DIR_TOKENS: &[&str] = &[
  "test",
  "tests",
  // LLVM keeps its C++ tests under `unittests/` (#186).
  "unittests",
  "__tests__",
  "e2e",
  "cypress",
  "playwright",
  "integration-tests",
  "integration_tests",
  "test-fixtures",
  "fixtures",
  "spec",
  "specs",
  "mocha",
  "jest",
];

/// File-stem suffixes (before the final extension) that mark test files.
/// Checked against the lowered stem.
const TEST_FILE_SUFFIXES: &[&str] = &[
  "_test",
  ".test",
  "_spec",
  ".spec",
  "_tests",
  ".tests",
  "_specs",
  ".specs",
  // Chromium names a C++ test `foo_unittest.cc` (#186).
  "_unittest",
  "_unittests",
];

/// C and C++ extensions, where a CamelCase `Test` or `Tests` ending a stem
/// (`APIntTest.cpp`, LLVM's naming) marks a test file. Kept to these: in
/// Java or Kotlin a production class may well be called `SpeedTest`, and a
/// file read as a test hides its callers from `--exclude-tests`.
const C_FAMILY_EXTENSIONS: &[&str] = &[
  "c", "cc", "cpp", "cxx", "c++", "h", "hh", "hpp", "hxx", "h++",
];

/// Suffixes that end a compound test-directory name, lowercased.
///
/// Held apart from [`TEST_DIR_TOKENS`], which matches a whole component:
/// a suffix counts only where [`names_a_test_dir`] finds a separator or a
/// case boundary in front of it.
const TEST_DIR_SUFFIXES: &[&str] = &["tests", "test", "specs", "spec"];

/// Reports whether `component` names a test directory.
///
/// A component qualifies two ways: it equals a token in [`TEST_DIR_TOKENS`],
/// or it ends with one of [`TEST_DIR_SUFFIXES`] introduced by `.`, `-`, `_`,
/// or a lowercase-to-uppercase boundary. Matching is ASCII case-insensitive.
///
/// That introduction rule is doing real work in both directions. Without it
/// `latest`, `contest` and `protests` become test directories; without the
/// suffixes, `ICSharpCode.Decompiler.Tests/` and every other suffixed
/// convention read as production code — on ILSpy, whole-component matching
/// classified 0 of 1768 files as tests.
fn names_a_test_dir(component: &str) -> bool {
  let lower = component.to_ascii_lowercase();
  if TEST_DIR_TOKENS.contains(&lower.as_str()) {
    return true;
  }
  for suffix in TEST_DIR_SUFFIXES {
    let Some(head) = lower.strip_suffix(suffix) else {
      continue;
    };
    if head.is_empty() {
      continue;
    }
    if head.ends_with(['.', '-', '_']) {
      return true;
    }
    // `to_ascii_lowercase` preserves length, so `head.len()` indexes the
    // same byte in the original spelling.
    let starts_upper = component.as_bytes()[head.len()].is_ascii_uppercase();
    let ends_lower = head
      .bytes()
      .next_back()
      .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    if starts_upper && ends_lower {
      return true;
    }
  }
  false
}

/// Whether `stem` ends in `Test` or `Tests` starting a CamelCase word after a
/// lowercase letter or digit: `ScaleTest`, `APIntTests`, not `Contest` or a
/// bare `Test`.
fn ends_in_camel_case_test(stem: &str) -> bool {
  ["Tests", "Test"].iter().any(|suffix| {
    stem.strip_suffix(suffix).is_some_and(|head| {
      head
        .bytes()
        .next_back()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    })
  })
}

/// Return `true` when `path` (relative to `repo_root`) looks like a test
/// file by path heuristics — covers `tests/`, `__tests__`,
/// `*.test.ts`, `*_test.go`, `*.spec.js`, `e2e/`, `cypress/`, etc.
///
/// Both directory components and the file stem are consulted. Returns
/// `false` for production-looking paths outside those directories.
pub fn is_test_file(path: &Path, repo_root: &Path) -> bool {
  let rel = path.strip_prefix(repo_root).unwrap_or(path);
  for component in rel.components() {
    let s = component.as_os_str().to_string_lossy();
    if names_a_test_dir(&s) {
      return true;
    }
  }
  let stem = rel
    .file_stem()
    .map(|s| s.to_string_lossy().to_lowercase())
    .unwrap_or_default();
  if TEST_FILE_SUFFIXES.iter().any(|suf| stem.ends_with(suf)) {
    return true;
  }
  let c_family = rel.extension().and_then(|e| e.to_str()).is_some_and(|e| {
    C_FAMILY_EXTENSIONS
      .iter()
      .any(|c| e.eq_ignore_ascii_case(c))
  });
  if c_family {
    let original = rel
      .file_stem()
      .map(|s| s.to_string_lossy().into_owned())
      .unwrap_or_default();
    if ends_in_camel_case_test(&original) {
      return true;
    }
  }
  // Python's pytest/unittest convention uses a `test_` *prefix*
  // (`test_foo.py`). Scope it to `.py` so Rust's `test_utils.rs` — a
  // build-included helper module, not a test target — isn't swept in.
  if stem.starts_with("test_")
    && rel
      .extension()
      .and_then(|e| e.to_str())
      .is_some_and(|e| e.eq_ignore_ascii_case("py"))
  {
    return true;
  }
  false
}

/// Open `path` for reading if it is a regular file, or a symlink to one.
///
/// Opening a FIFO waits for a writer that may never come, and a device can
/// stream forever, so every file a user, a tool call or a convention
/// (`Cargo.toml`, `.git-blame-ignore-revs`) names is opened through here.
/// Directory walks already keep regular files only (#163).
pub fn open_regular<P: AsRef<Path>>(path: P) -> std::io::Result<fs::File> {
  // Opened non-blocking and checked through the handle, not the path: a
  // FIFO then opens at once instead of waiting for a writer, and a FIFO
  // swapped in after a check of the path cannot slip past it.
  #[cfg(unix)]
  let file = {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
      .read(true)
      .custom_flags(libc::O_NONBLOCK)
      .open(path.as_ref())?
  };
  #[cfg(not(unix))]
  let file = fs::File::open(path.as_ref())?;
  if !file.metadata()?.is_file() {
    return Err(std::io::Error::new(
      std::io::ErrorKind::InvalidInput,
      "not a regular file",
    ));
  }
  Ok(file)
}

/// [`open_regular`] for a file ast-bro writes in its own cache, created when
/// it is missing (`truncate` empties one that is there): a FIFO standing
/// there would hold the open of a writer until a reader came (#163).
pub fn create_regular<P: AsRef<Path>>(path: P, truncate: bool) -> std::io::Result<fs::File> {
  let mut options = fs::OpenOptions::new();
  options.write(true).create(true).truncate(truncate);
  #[cfg(unix)]
  {
    use std::os::unix::fs::OpenOptionsExt;
    options.custom_flags(libc::O_NONBLOCK);
  }
  let file = options.open(path.as_ref())?;
  if !file.metadata()?.is_file() {
    return Err(std::io::Error::new(
      std::io::ErrorKind::InvalidInput,
      "not a regular file",
    ));
  }
  Ok(file)
}

/// `fs::read` through [`open_regular`].
pub fn read_regular<P: AsRef<Path>>(path: P) -> std::io::Result<Vec<u8>> {
  use std::io::Read;
  let mut bytes = Vec::new();
  open_regular(path)?.read_to_end(&mut bytes)?;
  Ok(bytes)
}

/// A source file's text, for reading it rather than writing it back: UTF-8
/// as it is, UTF-16 transcoded where a byte-order mark says so, and anything
/// else decoded lossily, so one Latin-1 `é` in a comment costs a replacement
/// character instead of the whole file (#188). No decoding here adds or
/// drops a newline, so every line keeps its number. Read through
/// [`open_regular`]. Not for a file that is written back (`run --write`),
/// which must refuse what it cannot round-trip.
pub fn read_source<P: AsRef<Path>>(path: P) -> std::io::Result<String> {
  Ok(decode_source(read_regular(path)?))
}

/// [`read_source`]'s decoding of bytes already read, which `diff`, `log`
/// and `blame` use for a file as it was at a revision. A UTF-32 mark is
/// checked before UTF-16's, which its little-endian form starts with.
pub fn decode_source(bytes: Vec<u8>) -> String {
  match bytes.as_slice() {
    [0xFF, 0xFE, 0x00, 0x00, rest @ ..] => utf32(rest, u32::from_le_bytes),
    [0x00, 0x00, 0xFE, 0xFF, rest @ ..] => utf32(rest, u32::from_be_bytes),
    [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes),
    [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes),
    _ => match String::from_utf8(bytes) {
      Ok(text) => text,
      Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    },
  }
}

/// UTF-16 units decoded lossily, a dangling final byte included as a
/// replacement character rather than dropped.
fn utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16) -> String {
  let units: Vec<u16> = bytes.chunks_exact(2).map(|c| unit([c[0], c[1]])).collect();
  let mut text = String::from_utf16_lossy(&units);
  if !bytes.len().is_multiple_of(2) {
    text.push(char::REPLACEMENT_CHARACTER);
  }
  text
}

/// UTF-32 units decoded lossily, the same way.
fn utf32(bytes: &[u8], unit: fn([u8; 4]) -> u32) -> String {
  let mut text: String = bytes
    .chunks_exact(4)
    .map(|c| char::from_u32(unit([c[0], c[1], c[2], c[3]])).unwrap_or(char::REPLACEMENT_CHARACTER))
    .collect();
  if !bytes.len().is_multiple_of(4) {
    text.push(char::REPLACEMENT_CHARACTER);
  }
  text
}

/// `fs::read_to_string` through [`open_regular`]: bytes that aren't UTF-8
/// fail the same way.
pub fn read_regular_to_string<P: AsRef<Path>>(path: P) -> std::io::Result<String> {
  use std::io::Read;
  let mut text = String::new();
  open_regular(path)?.read_to_string(&mut text)?;
  Ok(text)
}

/// Detect the programming language of `path` by inspecting its shebang line.
///
/// This is used as a fallback for extensionless files (e.g. scripts
/// like `./bin/deploy` with `#!/usr/bin/env python3`).
pub fn detect_language(path: &Path) -> Option<ast_grep_language::SupportLang> {
  use std::io::Read;

  // The head, or the whole file when shorter: one `read` may return less
  // than is there, which would cut a shebang line short.
  let file = open_regular(path).ok()?;
  let mut head = Vec::with_capacity(HEAD_BYTES);
  file.take(HEAD_BYTES as u64).read_to_end(&mut head).ok()?;
  // Decoded as the parser reads it: a script can be UTF-16 (#301).
  detect_language_from_head(decode_source(head).as_bytes())
}

/// How far into a file's text [`detect_language`] looks for a shebang line.
const SHEBANG_WINDOW: usize = 256;

/// The bytes of that much text in the widest encoding [`decode_source`] takes,
/// after its mark.
const HEAD_BYTES: usize = 4 + 4 * SHEBANG_WINDOW;

/// [`detect_language`] for a file's first bytes, as many as fit the scan
/// window. Shared with the parsing of a file as it was at a revision, so a
/// blob and a file on disk get the same answer.
pub fn detect_language_from_head(head: &[u8]) -> Option<ast_grep_language::SupportLang> {
  use ast_grep_language::SupportLang;

  let bytes_read = head.len().min(SHEBANG_WINDOW);
  let buffer = &head[..bytes_read];
  if bytes_read < 2 {
    return None;
  }

  // Must start with #!
  if buffer[0] != b'#' || buffer[1] != b'!' {
    return None;
  }

  // Find the first newline within the read bytes
  let newline_pos = buffer
    .iter()
    .position(|&b| b == b'\n')
    .unwrap_or(bytes_read);

  // If the shebang line runs past the scan window, it's too long to be valid.
  // When the file fit entirely inside the window (`bytes_read < SHEBANG_WINDOW`),
  // EOF terminates the line just as well as a newline.
  if newline_pos == bytes_read && bytes_read == SHEBANG_WINDOW {
    return None;
  }

  // Extract the first line as UTF-8
  let first_line = std::str::from_utf8(&buffer[..newline_pos]).ok()?;

  // Parse the shebang line
  let shebang = first_line[2..].trim();

  let mut tokens = shebang.split_whitespace();
  let command = tokens.next()?;

  // Check if the command is `env` (basename), e.g. /usr/bin/env or /usr/local/bin/env.
  // This avoids false positives on paths like /home/envuser/bin/python3.
  let command_basename = command.rsplit('/').next().unwrap_or(command);

  let program = if command_basename == "env" {
    // Skip env flags (-S, -i, …) and VAR=value assignments to find the interpreter.
    let mut program = tokens.next()?;
    while program.starts_with('-') || program.contains('=') {
      program = tokens.next()?;
    }
    program.rsplit('/').next().unwrap_or(program)
  } else {
    // Direct shebang like #!/usr/bin/python3
    command_basename
  };

  // Normalize program name (strip version suffixes like python3.11 -> python)
  let program = program
    .trim_end_matches(|c: char| c.is_ascii_digit() || c == '.')
    .to_lowercase();

  // Map program to language
  match program.as_str() {
    "python" | "pypy" => Some(SupportLang::Python),
    "ruby" | "rb" => Some(SupportLang::Ruby),
    "node" | "nodejs" | "bun" | "deno" => Some(SupportLang::TypeScript),
    "php" => Some(SupportLang::Php),
    "bash" | "sh" | "zsh" | "ksh" => Some(SupportLang::Bash),
    "lua" | "luajit" => Some(SupportLang::Lua),
    "elixir" => Some(SupportLang::Elixir),
    _ => None,
  }
}

#[cfg(test)]
mod tests {
  #[test]
  fn a_source_is_decoded_whatever_its_encoding() {
    assert_eq!(decode_source(b"plain\n".to_vec()), "plain\n");
    // A byte that is not UTF-8 costs one replacement character, and the
    // lines around it stay where they were.
    assert_eq!(decode_source(b"caf\xe9\nx\n".to_vec()), "caf\u{FFFD}\nx\n");
    let le: Vec<u8> = [0xFF, 0xFE]
      .into_iter()
      .chain("h\u{e9}\n".encode_utf16().flat_map(u16::to_le_bytes))
      .collect();
    assert_eq!(decode_source(le), "h\u{e9}\n");
    let be: Vec<u8> = [0xFE, 0xFF]
      .into_iter()
      .chain("h\u{e9}\n".encode_utf16().flat_map(u16::to_be_bytes))
      .collect();
    assert_eq!(decode_source(be), "h\u{e9}\n");
    // A dangling byte is a replacement character, not dropped.
    assert_eq!(decode_source(vec![0xFF, 0xFE, b'h', 0, b'x']), "h\u{FFFD}");
    assert_eq!(decode_source(vec![0xFE, 0xFF, 0, b'h', b'x']), "h\u{FFFD}");
    // UTF-32, whose little-endian mark starts like UTF-16's.
    let le32: Vec<u8> = [0xFF, 0xFE, 0, 0]
      .into_iter()
      .chain("h\u{e9}\n".chars().flat_map(|c| (c as u32).to_le_bytes()))
      .collect();
    assert_eq!(decode_source(le32), "h\u{e9}\n");
    let be32: Vec<u8> = [0, 0, 0xFE, 0xFF]
      .into_iter()
      .chain("h\u{e9}\n".chars().flat_map(|c| (c as u32).to_be_bytes()))
      .collect();
    assert_eq!(decode_source(be32), "h\u{e9}\n");
  }

  use super::*;
  use std::path::PathBuf;

  /// A directory whose name ends in a test suffix after a separator or a
  /// case boundary is a test path, not only one named exactly `test`.
  #[test]
  fn suffixed_test_directories_are_test_paths() {
    let root = PathBuf::from("/repo");
    for dir in [
      "ICSharpCode.Decompiler.Tests",
      "ILSpy.Tests",
      "Foo.Test",
      "FooTests",
      "FooSpec",
      "foo_test",
      "foo-tests",
      "api_specs",
    ] {
      assert!(
        is_test_file(&root.join(dir).join("a.cs"), &root),
        "{dir} should read as a test directory"
      );
    }
  }

  /// An ordinary word ending in the same letters stays a production path.
  ///
  /// Red here means the separator-or-case-boundary requirement was relaxed,
  /// which demotes a whole directory tree out of every result list.
  #[test]
  fn words_that_merely_end_in_test_are_not_test_paths() {
    let root = PathBuf::from("/repo");
    for dir in [
      "latest",
      "contest",
      "protests",
      "greatest",
      "manifests",
      "attest",
    ] {
      assert!(
        !is_test_file(&root.join(dir).join("a.rs"), &root),
        "{dir} is not a test directory"
      );
    }
  }

  #[test]
  fn skip_dirs_by_name() {
    for dir in [
      "/r/node_modules",
      "/r/foo/node_modules",
      "/r/target",
      "/r/.ast-bro",
    ] {
      assert!(is_skipped_dir(Path::new(dir)), "{dir}");
    }
    for dir in ["/r/src", "/r/docs"] {
      assert!(!is_skipped_dir(Path::new(dir)), "{dir}");
    }
  }

  /// A source package can have the name of build output (#354).
  #[test]
  fn skip_output_dirs_only_where_they_hold_no_source() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let write = |path: &str| {
      let path = root.join(path);
      fs::create_dir_all(path.parent().unwrap()).unwrap();
      fs::write(path, "").unwrap();
    };
    for file in [
      // Below a `src`, or with a build file.
      "spring/pom.xml",
      "spring/src/main/java/aop/target/Source.java",
      "spring/src/main/java/aop/proj/Point.java",
      "go/src/go.mod",
      "go/src/go/build/build.go",
      "plain/src/build/main.py",
      "angular/build/package.json",
      "shop/build/_build.csproj",
      "tools/build/go.mod",
      // Beside a build file.
      "spring/target/Source.java",
      "src/site/package.json",
      "src/site/out/index.js",
      "src/shop/Shop.csproj",
      "src/shop/build/Gen.cs",
      // No sign of source: a `Makefile` can be output too.
      "tool/build/Makefile",
      "src/www/dist/jquery.js",
      // A project that lies in a `src` is not all source.
      "src/repo/.git/HEAD",
      "src/repo/build/gen.c",
      "src/sbt/build.sbt",
      "src/sbt/project/target/Gen.scala",
      "src/cmake/src/CMakeLists.txt",
      "src/cmake/build/ALL_BUILD.vcxproj",
      "src/cmake/build/gen.cpp",
    ] {
      write(file);
    }
    for source in [
      "spring/src/main/java/aop/target",
      "go/src/go/build",
      "plain/src/build",
      "angular/build",
      "shop/build",
      "tools/build",
    ] {
      assert!(!is_skipped_dir(&root.join(source)), "{source}");
    }
    for output in [
      "spring/target",
      "src/site/out",
      "src/shop/build",
      "tool/build",
      "src/www/dist",
      "src/repo/build",
      "src/sbt/project/target",
      "src/cmake/build",
    ] {
      assert!(is_skipped_dir(&root.join(output)), "{output}");
    }
  }

  #[test]
  fn a_walk_skips_by_name_below_each_of_its_roots() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for file in ["a/x.py", "b/y.py", "b/target/z.py", "node_modules/c/w.js"] {
      let path = root.join(file);
      fs::create_dir_all(path.parent().unwrap()).unwrap();
      fs::write(path, "").unwrap();
    }
    let roots = ["a", "b", "node_modules/c"].map(|r| root.join(r));
    let found = crate::walk_paths(&roots, None);
    let want = ["a/x.py", "b/y.py", "node_modules/c/w.js"].map(|f| root.join(f));
    assert_eq!(found, want);
  }

  #[test]
  fn skip_mix_output_dirs_only_beside_mix_exs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("mix.exs"), "").unwrap();
    assert!(is_skipped_dir(&root.join("deps")));
    assert!(is_skipped_dir(&root.join("_build")));
    // No `mix.exs` beside it: `src/deps` is source code.
    assert!(!is_skipped_dir(&root.join("src/deps")));
  }

  #[test]
  fn test_detection_directory_components() {
    let root = PathBuf::from("/r");
    assert!(is_test_file(&root.join("tests/foo.rs"), &root));
    assert!(is_test_file(
      &root.join("src/features/__tests__/a.ts"),
      &root
    ));
    assert!(is_test_file(&root.join("e2e/signup.spec.ts"), &root));
    assert!(is_test_file(
      &root.join("cypress/integration/login.js"),
      &root
    ));
  }

  #[test]
  fn test_detection_file_suffixes() {
    let root = PathBuf::from("/r");
    assert!(is_test_file(&root.join("src/foo_test.go"), &root));
    // C++ conventions (#186): Chromium's `_unittest`, LLVM's `unittests/`
    // and CamelCase `Test` stems, the last for C-family files alone.
    assert!(is_test_file(&root.join("cpp/scale_unittest.cc"), &root));
    assert!(is_test_file(
      &root.join("llvm/unittests/ADT/Foo.cpp"),
      &root
    ));
    assert!(is_test_file(&root.join("lib/APIntTest.cpp"), &root));
    assert!(is_test_file(&root.join("lib/ScaleTests.cc"), &root));
    assert!(is_test_file(&root.join("lib/ScaleTest.h++"), &root));
    assert!(!is_test_file(&root.join("lib/Contest.cpp"), &root));
    assert!(!is_test_file(&root.join("lib/Test.cpp"), &root));
    assert!(!is_test_file(&root.join("src/SpeedTest.java"), &root));
    assert!(is_test_file(&root.join("src/utils.test.ts"), &root));
    assert!(is_test_file(&root.join("src/auth.spec.js"), &root));
    assert!(is_test_file(&root.join("src/bar_tests.py"), &root));
    // Python pytest/unittest `test_` prefix convention.
    assert!(is_test_file(&root.join("pkg/test_foo.py"), &root));
    // The `test_` prefix is Python-scoped: Rust's test_utils.rs (a
    // build-included helper, asserted non-test below) must not match.
    assert!(!is_test_file(&root.join("src/test_helpers.go"), &root));
  }

  #[test]
  fn test_detection_production_paths() {
    let root = PathBuf::from("/r");
    assert!(!is_test_file(&root.join("src/foo.rs"), &root));
    assert!(!is_test_file(&root.join("lib/auth.py"), &root));
    assert!(!is_test_file(&root.join("src/test_utils.rs"), &root));
    // Production integration code must not be classified as tests.
    assert!(!is_test_file(
      &root.join("src/integration/stripe.rs"),
      &root
    ));
    // ...but explicit integration-test directories still are.
    assert!(is_test_file(&root.join("integration-tests/api.rs"), &root));
    assert!(is_test_file(&root.join("integration_tests/api.rs"), &root));
  }

  #[test]
  fn shebang_python() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("myscript");
    std::fs::write(&path, "#!/usr/bin/env python3\nprint('hi')\n").unwrap();
    assert_eq!(
      detect_language(&path),
      Some(ast_grep_language::SupportLang::Python)
    );
  }

  #[test]
  fn shebang_with_env_flags() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deploy");
    std::fs::write(&path, "#!/usr/bin/env -S python3\n").unwrap();
    assert_eq!(
      detect_language(&path),
      Some(ast_grep_language::SupportLang::Python)
    );
  }

  #[test]
  fn shebang_direct_path() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tool");
    std::fs::write(&path, "#!/usr/bin/python3\n").unwrap();
    assert_eq!(
      detect_language(&path),
      Some(ast_grep_language::SupportLang::Python)
    );
  }

  #[test]
  fn shebang_ruby() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("script");
    std::fs::write(&path, "#!/usr/bin/ruby\nputs 'hi'\n").unwrap();
    assert_eq!(
      detect_language(&path),
      Some(ast_grep_language::SupportLang::Ruby)
    );
  }

  #[test]
  fn shebang_elixir() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("task");
    std::fs::write(&path, "#!/usr/bin/env elixir\nIO.puts(1)\n").unwrap();
    assert_eq!(
      detect_language(&path),
      Some(ast_grep_language::SupportLang::Elixir)
    );
  }

  #[test]
  fn shebang_node_resolves_to_typescript() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("server");
    std::fs::write(&path, "#!/usr/bin/env node\nconsole.log(1);\n").unwrap();
    assert_eq!(
      detect_language(&path),
      Some(ast_grep_language::SupportLang::TypeScript)
    );
  }

  #[test]
  fn no_shebang_returns_none() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("plain");
    std::fs::write(&path, "just a plain file\n").unwrap();
    assert_eq!(detect_language(&path), None);
  }

  #[test]
  fn empty_file_returns_none() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("empty");
    std::fs::write(&path, "").unwrap();
    assert_eq!(detect_language(&path), None);
  }

  #[test]
  fn shebang_unrecognized_interpreter() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tool");
    std::fs::write(&path, "#!/usr/bin/env foointerpreter\n").unwrap();
    assert_eq!(detect_language(&path), None);
  }

  #[test]
  fn shebang_env_substring_in_path() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("script");
    // "envuser" contains "env" but the command basename is "python3", not "env"
    std::fs::write(&path, "#!/home/envuser/bin/python3\nprint('hi')\n").unwrap();
    assert_eq!(
      detect_language(&path),
      Some(ast_grep_language::SupportLang::Python)
    );
  }

  #[test]
  fn shebang_env_with_tab_separator() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("script");
    std::fs::write(&path, "#!/usr/bin/env\tpython3\nprint('hi')\n").unwrap();
    assert_eq!(
      detect_language(&path),
      Some(ast_grep_language::SupportLang::Python)
    );
  }

  #[test]
  fn binary_file_returns_none() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bin");
    // Write some random binary bytes, no newline
    std::fs::write(&path, [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]).unwrap();
    assert_eq!(detect_language(&path), None);
  }

  #[test]
  fn long_line_without_newline_returns_none() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("long");
    // 300 bytes with no newline — longer than our 256-byte limit
    let content = "!".repeat(300);
    std::fs::write(&path, content).unwrap();
    // Should return None without reading the whole file
    assert_eq!(detect_language(&path), None);
  }

  #[test]
  fn shebang_at_boundary_256() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("edge");
    // Valid shebang with lots of spaces, newline just inside 256 bytes
    let padding = " ".repeat(230);
    let content = format!("#!/usr/bin/env python3{}\nprint('hi')\n", padding);
    assert!(content.as_bytes()[..256].contains(&b'\n'));
    std::fs::write(&path, content).unwrap();
    assert_eq!(
      detect_language(&path),
      Some(ast_grep_language::SupportLang::Python)
    );
  }

  #[test]
  fn shebang_newline_beyond_256_returns_none() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("toolong");
    // Shebang with no newline within first 256 bytes
    let padding = " ".repeat(300);
    let content = format!("#!/usr/bin/env python3{}\nprint('hi')\n", padding);
    // Confirm newline is at position > 256
    assert!(!content.as_bytes()[..256].contains(&b'\n'));
    std::fs::write(&path, content).unwrap();
    // Should return None since the line is too long to be trusted
    assert_eq!(detect_language(&path), None);
  }
}
