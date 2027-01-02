//! Parsing with a deadline.
//!
//! Tree-sitter's error recovery can loop on some half-written code: the 16
//! bytes `<a {{b:>c:d(e f)` in a `.tsx` file, the state a file is in halfway
//! through an edit, never finished parsing, and every command that read the
//! file waited with it, the Read hook and the MCP server included (#160).
//! Every parse goes through here and gives up past a deadline scaled to the
//! size of the source; the caller then leaves the file out, and
//! [`note_gave_up`] says which file and why.

use ast_grep_core::tree_sitter::StrDoc;
use ast_grep_core::AstGrep;
use ast_grep_language::{LanguageExt, SupportLang};
use std::collections::HashSet;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// What any parse gets. Tree-sitter parses tens of megabytes a second, so a
/// parse still running past this is stuck, not slow.
const BASE: Duration = Duration::from_secs(3);
/// And this per MiB of source, for the grammars whose cost grows faster than
/// the file: a run of comment lines makes Python's scanner quadratic, about
/// a minute for 1.2 MB (#196).
const PER_MIB: Duration = Duration::from_secs(10);

/// The deadline a parse of `len` bytes gets.
pub fn deadline_for(len: usize) -> Duration {
  BASE + PER_MIB.mul_f64(len as f64 / (1 << 20) as f64)
}

/// `lang.ast_grep(src)`, or `None` when the parse ran past its deadline.
pub fn ast_grep<L: LanguageExt>(lang: L, src: &str) -> Option<AstGrep<StrDoc<L>>> {
  ast_grep_within(lang, src, deadline_for(src.len()))
}

/// The tree that the outline of `src`, a change of it and the chunks of a search go by:
/// Kotlin is parsed again where the grammar misreads it.
pub fn ast_of(lang: SupportLang, src: &str) -> Option<AstGrep<StrDoc<SupportLang>>> {
  match lang {
    SupportLang::Kotlin => crate::adapters::kotlin::tree(src),
    _ => ast_grep(lang, src),
  }
}

/// [`ast_grep`] with an explicit time limit.
pub fn ast_grep_within<L: LanguageExt>(
  lang: L,
  src: &str,
  limit: Duration,
) -> Option<AstGrep<StrDoc<L>>> {
  let mut parser = tree_sitter::Parser::new();
  parser.set_language(&lang.get_ts_language()).ok()?;
  let tree = parse_within(&mut parser, src.as_bytes(), limit)?;
  Some(AstGrep::doc(StrDoc {
    src: src.to_string(),
    lang,
    tree,
  }))
}

/// The sources, by grammar, content and time limit, whose parse already ran
/// past its deadline in this process. They give up at once the next time,
/// so a file costs one deadline however many passes parse it (`callers`
/// reads a file for its imports and again for its calls) or references
/// reach it (`surface` loads a file once per re-export naming it).
fn given_up() -> &'static Mutex<HashSet<(tree_sitter::Language, u64, Duration)>> {
  static GIVEN_UP: OnceLock<Mutex<HashSet<(tree_sitter::Language, u64, Duration)>>> =
    OnceLock::new();
  GIVEN_UP.get_or_init(|| Mutex::new(HashSet::new()))
}

/// `parser.parse(src, None)`, or `None` when it ran past `limit`, or when
/// a parse of the same source did before (see [`given_up`]).
pub fn parse_within(
  parser: &mut tree_sitter::Parser,
  src: &[u8],
  limit: Duration,
) -> Option<tree_sitter::Tree> {
  let key = parser.language().map(|lang| {
    (
      tree_sitter::Language::clone(&lang),
      xxhash_rust::xxh3::xxh3_64(src),
      limit,
    )
  });
  if key
    .as_ref()
    .is_some_and(|key| given_up().lock().unwrap().contains(key))
  {
    GAVE_UP.with(|g| g.set(true));
    return None;
  }
  let deadline = Instant::now() + limit;
  let mut past_deadline = |_: &tree_sitter::ParseState| {
    if Instant::now() > deadline {
      ControlFlow::Break(())
    } else {
      ControlFlow::Continue(())
    }
  };
  let options = tree_sitter::ParseOptions::new().progress_callback(&mut past_deadline);
  let tree = parser.parse_with_options(
    &mut |at, _| src.get(at..).unwrap_or_default(),
    None,
    Some(options),
  );
  if tree.is_none() {
    GAVE_UP.with(|g| g.set(true));
    if let Some(key) = key {
      given_up().lock().unwrap().insert(key);
    }
  }
  tree
}

thread_local! {
  /// Set by a parse on this thread that gave up; read by [`gave_up_during`].
  static GAVE_UP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run `f` and report whether a parse inside it gave up, for a caller that
/// knows which file `f` parses when the functions it calls do not.
pub fn gave_up_during<T>(f: impl FnOnce() -> T) -> (T, bool) {
  let before = GAVE_UP.with(|g| g.replace(false));
  let out = f();
  let gave_up = GAVE_UP.with(|g| g.replace(before));
  (out, gave_up)
}

/// Run `f`, which parses the file at `path`: `None`, with a note naming the
/// file, when a parse inside it gave up, so the caller leaves the file out
/// rather than read the empty result as the file's contents.
pub fn unless_gave_up<T>(path: &Path, f: impl FnOnce() -> T) -> Option<T> {
  let (out, gave_up) = gave_up_during(f);
  if gave_up {
    note_gave_up(path);
    return None;
  }
  Some(out)
}

/// Say once per process that the parse of `path` was given up and the file
/// left out, however many commands or passes parse it.
pub fn note_gave_up(path: &Path) {
  note_left_out(path, "parsing ran past its deadline and was given up");
}

/// Say once per process why `path` was not parsed and is left out.
pub fn note_left_out(path: &Path, why: &str) {
  note_once(path, &format!("{why}, so the file is left out"));
}

/// Print `# note: <path>: <text>` on stderr, once per process for each path.
pub fn note_once(path: &Path, text: &str) {
  static NOTED: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
  let noted = NOTED.get_or_init(|| Mutex::new(HashSet::new()));
  if noted.lock().unwrap().insert(path.to_path_buf()) {
    eprintln!("# note: {}: {text}", path.display());
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use ast_grep_language::SupportLang;

  #[test]
  fn a_parse_that_never_ends_is_given_up() {
    let started = Instant::now();
    let ast = ast_grep_within(
      SupportLang::Tsx,
      "<a {{b:>c:d(e f)",
      Duration::from_millis(200),
    );
    assert!(ast.is_none());
    assert!(started.elapsed() < Duration::from_secs(5));
  }

  #[test]
  fn a_parse_through_the_parser_gives_up_at_once_the_next_time_too() {
    // Markdown is parsed through `parse_within` itself, not `ast_grep`.
    let src = b"const direct = 2;\n<a {{b:>c:d(e f)";
    let limit = Duration::from_millis(300);
    let mut parser = tree_sitter::Parser::new();
    parser
      .set_language(&SupportLang::Tsx.get_ts_language())
      .unwrap();
    assert!(parse_within(&mut parser, src, limit).is_none());
    let started = Instant::now();
    assert!(parse_within(&mut parser, src, limit).is_none());
    assert!(started.elapsed() < Duration::from_millis(100));
  }

  #[test]
  fn a_source_that_gave_up_gives_up_at_once_the_next_time() {
    let src = "const memo = 1;\n<a {{b:>c:d(e f)";
    let limit = Duration::from_millis(300);
    assert!(ast_grep_within(SupportLang::Tsx, src, limit).is_none());
    let started = Instant::now();
    let (ast, gave_up) = gave_up_during(|| ast_grep_within(SupportLang::Tsx, src, limit));
    assert!(ast.is_none() && gave_up);
    assert!(started.elapsed() < Duration::from_millis(100));
  }

  #[test]
  fn an_ordinary_parse_finishes() {
    let ast = ast_grep(SupportLang::Tsx, "export const A = () => <b>{1}</b>;\n").unwrap();
    assert_eq!(ast.root().kind(), "program");
  }
}
