//! Shared `show` engine: resolve targets → parse → match symbols → render.
//!
//! `show` was single-file only for most of its life, and that made an
//! unquoted glob dangerous rather than merely unsupported. The shell expands
//! `show src/*.java greet` before the process starts, so the extra files
//! arrived in the *symbol* slot: the symbol resolved against the first file
//! alone, its definitions in every other file were dropped, a bogus
//! `symbol not found: src/Second.java` note was printed, and the exit code
//! stayed 0 — a silent false negative, which is the one failure mode an
//! agent cannot detect. Meanwhile the correct spelling didn't work either:
//! a quoted glob and a directory were both rejected as `path not found`.
//!
//! A `show` target is therefore a *list* now — explicit files, a directory,
//! or a quoted glob — and [`partition`] is what recovers the expanded-glob
//! spelling by splitting the positionals into leading targets and trailing
//! symbols. Multi-target answers carry their own coverage line (how many
//! files were searched, how many matched, whether the display was capped),
//! because a caller who didn't name the file can't otherwise tell a
//! genuinely absent symbol from one hidden behind a cap.

use std::path::{Path, PathBuf};

use crate::core::{ParseResult, SymbolMatch};

/// One searched file and the matches found in it.
pub struct FileMatches {
  pub result: ParseResult,
  pub matches: Vec<SymbolMatch>,
}

/// How many matches one requested symbol found and how many were shown.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SymbolCount {
  pub symbol: String,
  pub total: usize,
  pub shown: usize,
}

/// The result of a `show` query, rendered by [`render_text`] / [`render_json`].
pub struct Outcome {
  /// Files that produced at least one match, in path order. Trimmed by the
  /// display cap, so its length is *not* the coverage figure — use
  /// [`Outcome::files_matched`].
  pub files: Vec<FileMatches>,
  /// Parseable files actually searched — the coverage of a zero answer.
  pub files_scanned: usize,
  /// Files that matched, counted before the display cap. Reporting the
  /// post-cap length here would make a capped answer understate its own
  /// coverage ("1 of 3 files" when two matched), which is the exact
  /// miscount the header exists to prevent.
  files_matched: usize,
  /// Matches found before the display cap.
  pub total: usize,
  /// Matches actually rendered.
  pub shown: usize,
  /// Whether the cap trimmed the display.
  pub truncated: bool,
  /// Requested symbols that matched in no file at all.
  pub unmatched: Vec<String>,
  /// Each requested symbol's matches, found and shown, so a cut is visible
  /// by name and not only in sum (#193).
  pub per_symbol: Vec<SymbolCount>,
  /// The requested symbols, as typed.
  pub symbols: Vec<String>,
  /// True when the caller named something other than one explicit file
  /// (several files, a directory, a glob). Single-file output stays
  /// byte-identical to what it has always been; only the multi-target
  /// form grows a coverage header.
  pub multi: bool,
}

impl Outcome {
  /// Files that matched, out of files searched — the true count, cap or no cap.
  pub fn files_matched(&self) -> usize {
    self.files_matched
  }
}

/// True if `arg` carries shell-glob metacharacters. Used to tell a quoted
/// glob (expand it) from a plain path that simply isn't there (reject it),
/// so `show 'src/*.rs' Sym` and `show src/typo.rs Sym` get different
/// diagnoses.
pub fn looks_like_glob(p: &Path) -> bool {
  p.to_string_lossy().contains(['*', '?', '['])
}

/// True if `arg` reads as a path the caller meant to name, whether or not it
/// exists: it carries a directory separator, or its extension is one an
/// adapter handles.
///
/// Needed because a non-existent path and a symbol are both "not a target",
/// and collapsing them means `show a.rs missing.rs greet` searches for a
/// *symbol* called `missing.rs` and reports it as absent — diagnosing the
/// wrong thing about the wrong argument. A code symbol never contains a
/// separator, and `Type.method` (the suffix form) has no source extension.
/// A Markdown heading's name can hold a separator (`Config (src/main.rs)`):
/// the caller asks `declares_name` before treating such an argument as a
/// mistyped path (#55).
pub fn looks_like_path(arg: &Path) -> bool {
  let s = arg.to_string_lossy();
  if s.contains('/') || s.contains('\\') {
    return true;
  }
  // `can_parse_for_hook` on a non-existent path answers the extension
  // question without touching the filesystem for anything but a shebang,
  // which needs the file to exist anyway.
  arg.extension().is_some() && crate::main_helpers::can_parse_for_hook(arg)
}

/// True if `arg` can be a `show` target: a directory, an existing file that
/// resolves to an adapter, or a glob that matches at least one path.
///
/// The "resolves to an adapter" half is what keeps a symbol name from being
/// mistaken for a file. `show README.md install` in a directory that also
/// holds an `install` shell script must still search for the *symbol*
/// `install`; requiring the candidate to be parseable makes that the
/// default rather than a coin flip.
pub fn is_target(arg: &Path) -> bool {
  if arg.is_dir() {
    return true;
  }
  if arg.exists() {
    return crate::main_helpers::can_parse_for_hook(arg);
  }
  looks_like_glob(arg) && crate::path_glob::pattern_matches_any(arg)
}

/// Split `show`'s positionals into leading targets and trailing symbols.
///
/// The grammar is `show <target>... <symbol>...`: consume targets while the
/// argument looks like one, and everything after the first non-target is a
/// symbol. That single rule covers all four spellings — one file, several
/// files (an expanded glob), a directory, a quoted glob — without the caller
/// having to say which they meant.
///
/// With one guard. The grammar needs at least one symbol, so the *final*
/// argument is target-eligible only when every argument is an existing file —
/// the signature of a shell-expanded glob whose symbol got swallowed
/// (`show src/*.cs`), which must be reported rather than guessed at. Any
/// other final argument stays a symbol, which is what keeps a name that
/// collides with a directory readable: `tests`, `core`, `utils` and `api` are
/// as common as symbol names as they are as directory names, and without the
/// guard `show src/core.rs tests` consumed its own symbol and failed with no
/// way to spell the query differently.
pub fn partition(args: &[String]) -> (Vec<PathBuf>, Vec<String>) {
  let expanded_glob = !args.is_empty()
    && args.iter().all(|a| {
      let p = Path::new(a);
      p.is_file() && is_target(p)
    });
  let ceiling = if expanded_glob {
    args.len()
  } else {
    args.len().saturating_sub(1)
  };

  let mut targets: Vec<PathBuf> = Vec::new();
  for arg in &args[..ceiling] {
    let p = PathBuf::from(arg);
    if !is_target(&p) {
      break;
    }
    targets.push(p);
  }
  let symbols = args[targets.len()..].to_vec();
  (targets, symbols)
}

/// The first "symbol" that is really a path the caller got wrong, if any.
///
/// Partition classifies anything that isn't a usable target as a symbol, which
/// silently rewrites a mistyped path into an absent symbol: `show a.rs
/// missing.rs greet` would answer "no symbol matching 'missing.rs'". Naming
/// the argument as a path restores the right diagnosis — exit 2, path not
/// found, with a repair hint — instead of a confident claim about a symbol
/// nobody asked for.
pub fn misread_path<'a>(symbols: &'a [String], results: &[ParseResult]) -> Option<&'a str> {
  symbols
    .iter()
    .find(|s| {
      let p = Path::new(s.as_str());
      !p.exists() && looks_like_path(p) && !declares_name(results, s)
    })
    .map(|s| s.as_str())
}

/// Does any of `results` declare a name exactly equal to `name`? Used to tell
/// a symbol that holds a separator — a Markdown heading routinely does
/// (`## Config (src/main.rs)`, a date, `and/or`) — from a mistyped path
/// (#55). Exact on purpose: a path that only appears inside a heading's text
/// is still a mistyped path.
pub fn declares_name(results: &[ParseResult], name: &str) -> bool {
  // A declaration's own name, or the dotted trail `show` prints for it
  // (`Title.Config (src/main.rs)`), compared whole.
  fn walk(decls: &[crate::core::Declaration], trail: &mut Vec<String>, name: &str) -> bool {
    for d in decls {
      trail.push(d.name.clone());
      let hit = (0..trail.len()).any(|i| trail[i..].join(".") == name);
      let found = hit || walk(&d.children, trail, name);
      trail.pop();
      if found {
        return true;
      }
    }
    false
  }
  results
    .iter()
    .any(|r| walk(&r.declarations, &mut Vec::new(), name))
}

/// Parse every target into a `ParseResult`, deduped and in path order.
///
/// Explicitly named files are parsed directly rather than walked: a file the
/// caller typed out is a file they want, even when the ignore rules would
/// have skipped it (`show target/generated.rs Sym`). Directories and globs
/// go through the shared walker, so they honour `.gitignore` and the rest of
/// the filter pipeline exactly like `map` does.
///
/// Naming a file alongside a directory that contains it cannot make the
/// ignore rules hide it: the two routes are merged, not chosen between, and
/// only the walk applies the filter pipeline. When both reach the same file
/// they produce the same parse, so the survivor is picked the same way a walk
/// picks between two of its own roots — shortest spelling wins, which is also
/// what keeps an explicitly typed `src/a.rs` from being displayed as the
/// walk's `./src/a.rs`.
///
/// With `symbols` given, a file is parsed only when its text could declare
/// one of them ([`TextFilter`], #298); the files turned away are counted in
/// [`Collected::skipped`], since reading their text is what searched them.
/// With none, every file is parsed.
pub fn collect(targets: &[PathBuf], symbols: &[String]) -> Collected {
  let filter = TextFilter::new(symbols);
  let test = filter
    .as_ref()
    .map(|f| move |path: &Path, source: &str| f.keeps(path, source));
  collect_where(targets, test.as_ref().map(|t| t as crate::TextTest<'_>))
}

/// [`collect`] under any text test, or none.
fn collect_where(targets: &[PathBuf], test: Option<crate::TextTest<'_>>) -> Collected {
  let mut explicit: Vec<&PathBuf> = Vec::new();
  let mut walked: Vec<PathBuf> = Vec::new();
  for t in targets {
    if t.is_dir() || !t.exists() {
      walked.push(t.clone());
    } else {
      explicit.push(t);
    }
  }

  let mut results: Vec<ParseResult> = Vec::new();
  let mut skipped: Vec<PathBuf> = Vec::new();
  for f in explicit {
    match crate::parse_file_where(f, test) {
      crate::Read::Parsed(r) => results.push(r),
      crate::Read::Skipped => skipped.push(f.clone()),
      crate::Read::Nothing => {}
    }
  }
  if !walked.is_empty() {
    let (parsed, turned_away) = crate::walk_and_parse_where(&walked, None, test);
    results.extend(parsed);
    skipped.extend(turned_away);
  }

  // `walk_and_parse` dedups within its own walk; this call is what spans the
  // two routes, which no single walk can see — `show src/a.rs ./src Sym`
  // reaches one file twice and used to answer as if it were two. Parsed and
  // skipped files go through it together: one file can take both branches
  // when its spellings differ in kind (`a.md` linked to `a.rs`).
  let mut read: Vec<(PathBuf, Option<ParseResult>)> = results
    .into_iter()
    .map(|r| (r.path.clone(), Some(r)))
    .chain(skipped.into_iter().map(|p| (p, None)))
    .collect();
  read.sort_by(|a, b| a.0.cmp(&b.0));
  // The parsed spelling wins: dropping it would drop its matches.
  crate::dedup_walk_results_ranked(
    &mut read,
    |(p, _)| p.as_path(),
    |(_, r)| u8::from(r.is_none()),
  );
  let mut results: Vec<ParseResult> = Vec::new();
  let mut skipped = 0usize;
  for (_, parsed) in read {
    match parsed {
      Some(r) => results.push(r),
      None => skipped += 1,
    }
  }
  Collected { results, skipped }
}

/// What each of `unmatched` could have been (#297): the near misses among
/// every code declaration under `targets`. Reads the targets again, and
/// parses only the files holding a word near one of the names
/// ([`crate::near_miss::Probe`]), the way [`collect`] parses only the files
/// that hold the name itself; all of them when a name has no part a text
/// test can vouch for. Markdown is never a candidate, so it is never parsed.
/// Runs only when a name matched nowhere.
pub fn suggestions(
  targets: &[PathBuf],
  unmatched: &[String],
) -> Vec<(String, crate::near_miss::Suggestions)> {
  if unmatched.is_empty() {
    return Vec::new();
  }
  let words: Option<Vec<String>> = unmatched.iter().map(|s| probe_word(s)).collect();
  let probe = words.map(|w| {
    let w: Vec<&str> = w.iter().map(String::as_str).collect();
    crate::near_miss::Probe::new(&w)
  });
  let test = |path: &Path, source: &str| {
    !crate::main_helpers::is_markdown_path(path) && probe.as_ref().is_none_or(|p| p.in_text(source))
  };
  let trails: Vec<Vec<String>> = collect_where(targets, Some(&test))
    .results
    .iter()
    .flat_map(crate::core::symbol_trails)
    .collect();
  unmatched
    .iter()
    .map(|name| (name.clone(), crate::near_miss::suggest(name, &trails)))
    .collect()
}

/// What [`collect`] read: the files it parsed, and how many it searched by
/// their text alone.
pub struct Collected {
  pub results: Vec<ParseResult>,
  pub skipped: usize,
}

/// The text test that lets [`collect`] skip parsing a file (#298).
///
/// Code symbols match exactly (`core::_trail_matches`): a declaration that
/// `a.b.c` names has `c` as the last segment of its trail, and an adapter
/// that takes a name from the source puts that name, and so each run of word
/// characters in it, in the text. So a file whose text lacks the [`needle`]
/// of every requested symbol cannot declare any of them, and parsing it can
/// only confirm as much.
///
/// The exceptions are the names an adapter builds rather than reads: a Rust
/// impl block (`impl_Option<T>`), a C# operator (`operator+`,
/// `operator_int`), Kotlin's unnamed `companion object` (`Companion`, the
/// name Kotlin itself gives it), a tuple field's position (`Pair.0`) and the
/// `?` placeholder for a missing name; and in Markdown, `frontmatter`, code
/// blocks and headings, which match by case-insensitive substring on
/// purpose. Markdown files are always parsed, and a query part shaped like
/// one of the others turns the test off.
/// `a_skipped_file_declares_nothing_its_names_match` holds every adapter to
/// this over the fixtures.
struct TextFilter {
  needles: Vec<String>,
}

impl TextFilter {
  /// `None` when no test is sound: no symbols, or one whose last part may
  /// name a declaration whose name is not in its file's text.
  fn new(symbols: &[String]) -> Option<Self> {
    if symbols.is_empty() {
      return None;
    }
    let needles = symbols
      .iter()
      .map(|s| needle(s).map(str::to_string))
      .collect::<Option<Vec<_>>>()?;
    Some(Self { needles })
  }

  fn keeps(&self, path: &Path, source: &str) -> bool {
    crate::main_helpers::is_markdown_path(path)
      || self.needles.iter().any(|n| source.contains(n.as_str()))
  }
}

/// Text a file must hold to declare what `symbol` names: the longest run of
/// word characters in its last dotted part (`empty` for `empty?`, `impact`
/// for a quoted SQL `run-impact`), unless an adapter builds names of that
/// shape rather than reading them.
fn needle(symbol: &str) -> Option<&str> {
  read_part(symbol)?
    .split(|c: char| !is_word_char(c))
    .max_by_key(|run| run.len())
    .filter(|run| !run.is_empty())
}

/// [`crate::near_miss::Probe`]'s word for `symbol`: its last dotted part,
/// `-` read as `_`, when that is all word characters. A near name is
/// compared whole, so no shorter run will do.
fn probe_word(symbol: &str) -> Option<String> {
  let word = read_part(symbol)?.replace('-', "_");
  // A built name is not in the text, so the probe cannot vouch for one a
  // query is near: `implWidget` for `impl_Widget`, `Companio` for Kotlin's
  // `Companion`.
  let loose = crate::near_miss::loose_key(&word);
  let near_built = loose.starts_with("impl")
    || loose.starts_with("operator")
    || crate::near_miss::is_near(&word, "Companion");
  (!word.is_empty() && !near_built && word.chars().all(is_word_char)).then_some(word)
}

/// The last dotted part of `symbol`, unless it has the shape of a name an
/// adapter builds instead of reading from the source: an impl block, an
/// operator, Kotlin's `Companion`, or a tuple field's position (`Pair.0`).
fn read_part(symbol: &str) -> Option<&str> {
  let last = symbol.rsplit('.').next()?;
  let built = last.starts_with("impl_")
    || last.starts_with("operator")
    || last == "Companion"
    || last.starts_with(|c: char| c.is_ascii_digit());
  (!built).then_some(last)
}

fn is_word_char(c: char) -> bool {
  c == '_' || c == '$' || c.is_alphanumeric()
}

/// Match `symbols` against every parsed file and assemble the [`Outcome`].
///
/// `limit` caps rendered bodies in multi-target mode only; `total` still
/// counts every match, so a capped answer reports what it left out.
///
/// `skipped` counts the files [`collect`] searched by their text alone, which
/// are part of the ground covered.
pub fn resolve(
  results: Vec<ParseResult>,
  skipped: usize,
  symbols: &[String],
  limit: usize,
  multi: bool,
) -> Outcome {
  let files_scanned = results.len() + skipped;
  let mut matched_symbols: Vec<bool> = vec![false; symbols.len()];
  let mut files: Vec<FileMatches> = Vec::new();
  let mut total = 0usize;

  // Which requested symbols name each match, parallel to `files`: every one
  // of them, since overlapping suffixes (`new` and `C.new`) can name the same
  // declaration, and each was asked for.
  let mut owners: Vec<Vec<Vec<usize>>> = Vec::new();
  for res in results {
    // Dedupe per file: overlapping suffixes (`greet` and `A.greet`) can
    // name the same declaration twice.
    let mut seen: std::collections::HashMap<_, usize> = std::collections::HashMap::new();
    let mut matches: Vec<SymbolMatch> = Vec::new();
    let mut owner: Vec<Vec<usize>> = Vec::new();
    for (i, sym) in symbols.iter().enumerate() {
      let found = crate::core::find_symbols(&res, sym);
      if !found.is_empty() {
        matched_symbols[i] = true;
      }
      for m in found {
        let key = (m.start_line, m.end_line, m.qualified_name.clone());
        match seen.get(&key) {
          // Once per name: one query can find the same match twice (C++
          // overloads on one line share its range and name).
          Some(&at) if !owner[at].contains(&i) => owner[at].push(i),
          Some(_) => {}
          None => {
            seen.insert(key, matches.len());
            matches.push(m);
            owner.push(vec![i]);
          }
        }
      }
    }
    if !matches.is_empty() {
      total += matches.len();
      files.push(FileMatches {
        result: res,
        matches,
      });
      owners.push(owner);
    }
  }

  let unmatched: Vec<String> = symbols
    .iter()
    .zip(matched_symbols.iter())
    .filter(|(_, ok)| !**ok)
    .map(|(s, _)| s.clone())
    .collect();

  // The cap governs display, not the search: every file was searched, so
  // `total` and `files_matched` are exact even when the render stops early.
  let files_matched = files.len();
  let cap = if multi { limit } else { usize::MAX };
  let mut keep: Vec<Vec<bool>> = owners.iter().map(|o| vec![false; o.len()]).collect();
  let mut budget = cap;
  // `--limit 0` asks for the coverage header alone, and gets it.
  if multi && cap > 0 {
    // Each symbol that matched keeps its first match in path order, so a
    // name the caller asked for is never cut out by another name's many
    // matches (#193); with more names than slots, each still shows once,
    // since each was asked for by name. A match named by several symbols
    // stands for all of them.
    let mut shown_for = vec![false; symbols.len()];
    for (file, owner) in owners.iter().enumerate() {
      for (at, names) in owner.iter().enumerate() {
        if names.iter().any(|&symbol| !shown_for[symbol]) {
          for &symbol in names {
            shown_for[symbol] = true;
          }
          keep[file][at] = true;
          budget = budget.saturating_sub(1);
        }
      }
    }
  }
  // What the budget has left goes in path order, as it always did.
  for kept in &mut keep {
    for slot in kept.iter_mut().filter(|k| !**k) {
      if budget == 0 {
        break;
      }
      *slot = true;
      budget -= 1;
    }
  }
  let mut per_symbol: Vec<SymbolCount> = symbols
    .iter()
    .map(|s| SymbolCount {
      symbol: s.clone(),
      total: 0,
      shown: 0,
    })
    .collect();
  for (owner, kept) in owners.iter().zip(&keep) {
    for (names, &k) in owner.iter().zip(kept) {
      for &symbol in names {
        per_symbol[symbol].total += 1;
        per_symbol[symbol].shown += usize::from(k);
      }
    }
  }
  let mut shown = 0usize;
  for (f, kept) in files.iter_mut().zip(&keep) {
    let mut flags = kept.iter();
    f.matches.retain(|_| *flags.next().unwrap_or(&false));
    shown += f.matches.len();
  }
  files.retain(|f| !f.matches.is_empty());

  Outcome {
    files,
    files_scanned,
    files_matched,
    total,
    shown,
    truncated: shown < total,
    unmatched,
    per_symbol,
    symbols: symbols.to_vec(),
    multi,
  }
}

/// The coverage header for a multi-target answer: how many matches, across
/// how much ground, and whether the display was capped.
pub fn coverage_header(o: &Outcome) -> String {
  let mut s = format!(
    "# {} match(es) for '{}' in {} of {} file(s) searched",
    o.total,
    o.symbols.join(", "),
    o.files_matched(),
    o.files_scanned,
  );
  if o.truncated {
    // Name the symbols the cap cut, so a cut is visible by name.
    let cut: Vec<String> = o
      .per_symbol
      .iter()
      .filter(|c| c.shown < c.total)
      .map(|c| format!("{}: {} of {}", c.symbol, c.shown, c.total))
      .collect();
    s.push_str(&format!(
      " (showing {}; {}; raise --limit to see the rest)",
      o.shown,
      cut.join(", ")
    ));
  }
  s
}

/// Text rendering. Every body carries its own `path:start-end` header, so a
/// multi-file answer is self-describing line by line.
pub fn render_text(o: &Outcome) -> String {
  let mut out = String::new();
  if o.multi {
    out.push_str(&coverage_header(o));
    out.push('\n');
  }
  for f in &o.files {
    for m in &f.matches {
      out.push_str(&format!(
        "# {}:{}-{} {} ({})\n",
        f.result.path.display(),
        m.start_line,
        m.end_line,
        m.qualified_name,
        m.kind
      ));
      if !m.ancestor_signatures.is_empty() {
        out.push_str(&format!("# in: {}\n", m.ancestor_signatures.join(" → ")));
      }
      out.push_str(&m.source);
      out.push('\n');
    }
  }
  out
}

/// JSON rendering (`ast-bro.show.v2`).
///
/// The shape is a `files` array even for a single file, matching
/// `ast-bro.map.v1` — one shape for one schema, rather than a payload whose
/// keys depend on how many files the caller happened to name. The version
/// bump from v1 (top-level `path` / `language` / `matches`) is what tells a
/// consumer which of the two it is looking at. The coverage counters that
/// the text header carries are fields here for the same reason.
pub fn render_json(o: &Outcome, pretty: bool) -> String {
  let files: Vec<serde_json::Value> = o
    .files
    .iter()
    .map(|f| {
      serde_json::json!({
          "path": f.result.path.to_string_lossy(),
          "language": f.result.language,
          "matches": &f.matches,
      })
    })
    .collect();
  let doc = serde_json::json!({
      "schema": crate::core::JSON_SCHEMA_SHOW,
      "symbols": o.symbols,
      "files_scanned": o.files_scanned,
      "files_matched": o.files_matched(),
      "total": o.total,
      "shown": o.shown,
      "truncated": o.truncated,
      "unmatched": o.unmatched,
      "per_symbol": o.per_symbol,
      "files": files,
  });
  if pretty {
    serde_json::to_string_pretty(&doc).unwrap_or_else(|_| doc.to_string())
  } else {
    doc.to_string()
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn args(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
  }

  #[test]
  fn partition_splits_one_file_and_one_symbol() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("a.rs");
    std::fs::write(&f, "fn greet() {}\n").unwrap();
    let (t, s) = partition(&args(&[f.to_str().unwrap(), "greet"]));
    assert_eq!(t.len(), 1);
    assert_eq!(s, vec!["greet".to_string()]);
  }

  #[test]
  fn partition_recovers_a_shell_expanded_glob() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.rs");
    let b = dir.path().join("b.rs");
    std::fs::write(&a, "fn greet() {}\n").unwrap();
    std::fs::write(&b, "fn greet() {}\n").unwrap();
    let (t, s) = partition(&args(&[a.to_str().unwrap(), b.to_str().unwrap(), "greet"]));
    assert_eq!(t.len(), 2, "both files belong in the target slot");
    assert_eq!(s, vec!["greet".to_string()]);
  }

  #[test]
  fn partition_treats_a_directory_as_a_target() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.rs"), "fn greet() {}\n").unwrap();
    let (t, s) = partition(&args(&[dir.path().to_str().unwrap(), "greet"]));
    assert_eq!(t.len(), 1);
    assert_eq!(s, vec!["greet".to_string()]);
  }

  #[test]
  fn partition_keeps_a_symbol_that_shares_a_directorys_name() {
    // `tests`, `core`, `utils`, `api` are as common as symbol names as
    // they are as directory names. The final argument must stay a symbol
    // unless *every* argument is a file (the expanded-glob signature).
    let dir = tempfile::tempdir().unwrap();
    let code = dir.path().join("a.rs");
    std::fs::write(&code, "mod tests {}\n").unwrap();
    std::fs::create_dir(dir.path().join("tests")).unwrap();
    let collide = dir.path().join("tests");
    let (t, s) = partition(&args(&[code.to_str().unwrap(), collide.to_str().unwrap()]));
    assert_eq!(t.len(), 1, "the directory must not eat the symbol slot");
    assert_eq!(s.len(), 1);
    assert!(s[0].ends_with("tests"));
  }

  #[test]
  fn partition_still_takes_a_leading_directory_when_a_symbol_follows() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.rs"), "fn greet() {}\n").unwrap();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    let (t, s) = partition(&args(&[
      dir.path().to_str().unwrap(),
      dir.path().join("sub").to_str().unwrap(),
      "greet",
    ]));
    assert_eq!(t.len(), 2, "two directories, then the symbol");
    assert_eq!(s, vec!["greet".to_string()]);
  }

  #[test]
  fn partition_keeps_an_unparseable_existing_file_out_of_the_target_slot() {
    // A symbol name that happens to collide with a file in the cwd must
    // stay a symbol: only parseable files are targets.
    let dir = tempfile::tempdir().unwrap();
    let code = dir.path().join("a.rs");
    std::fs::write(&code, "fn install() {}\n").unwrap();
    let collide = dir.path().join("install");
    std::fs::write(&collide, "not source, no shebang\n").unwrap();
    let (t, s) = partition(&args(&[code.to_str().unwrap(), collide.to_str().unwrap()]));
    assert_eq!(t.len(), 1);
    assert_eq!(s.len(), 1, "the colliding path stays a symbol");
  }

  #[test]
  fn partition_yields_no_symbol_when_the_expansion_ate_it() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.rs");
    std::fs::write(&a, "fn greet() {}\n").unwrap();
    let (t, s) = partition(&args(&[a.to_str().unwrap()]));
    assert_eq!(t.len(), 1);
    assert!(s.is_empty(), "caller must reject this, not guess a symbol");
  }

  #[test]
  fn resolve_finds_the_symbol_in_every_file_not_just_the_first() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.rs");
    let b = dir.path().join("b.rs");
    std::fs::write(&a, "fn greet() { }\n").unwrap();
    std::fs::write(&b, "fn greet() { }\n").unwrap();
    let results = collect(&[a, b], &[]).results;
    let o = resolve(
      results,
      0,
      &["greet".to_string()],
      crate::defaults::SHOW_LIMIT,
      true,
    );
    assert_eq!(o.files_scanned, 2);
    assert_eq!(o.total, 2, "the second definition must not be dropped");
    assert_eq!(o.files_matched(), 2);
    assert!(o.unmatched.is_empty());
    assert!(!o.truncated);
  }

  #[test]
  fn resolve_caps_the_display_and_reports_the_true_total() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..5 {
      std::fs::write(dir.path().join(format!("f{}.rs", i)), "fn greet() { }\n").unwrap();
    }
    let results = collect(&[dir.path().to_path_buf()], &[]).results;
    let o = resolve(results, 0, &["greet".to_string()], 2, true);
    assert_eq!(o.total, 5, "total counts the full search, not the display");
    assert_eq!(o.shown, 2);
    assert!(o.truncated);
    assert_eq!(
      o.files_matched(),
      5,
      "coverage must not shrink to the capped display"
    );
    assert!(coverage_header(&o).contains("raise --limit"));
  }

  #[test]
  fn resolve_never_caps_single_file_mode() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.rs");
    std::fs::write(&a, "fn one() {}\nfn two() {}\nfn three() {}\n").unwrap();
    let results = collect(&[a], &[]).results;
    let o = resolve(
      results,
      0,
      &["one".to_string(), "two".to_string(), "three".to_string()],
      1,
      false,
    );
    assert_eq!(o.shown, 3);
    assert!(!o.truncated);
  }

  #[test]
  fn resolve_reports_a_symbol_that_matched_nowhere() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.rs");
    std::fs::write(&a, "fn greet() {}\n").unwrap();
    let results = collect(&[a], &[]).results;
    let o = resolve(
      results,
      0,
      &["greet".to_string(), "absent".to_string()],
      crate::defaults::SHOW_LIMIT,
      false,
    );
    assert_eq!(o.unmatched, vec!["absent".to_string()]);
    assert_eq!(o.total, 1);
  }

  #[test]
  fn collect_expands_a_quoted_glob() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.rs"), "fn greet() {}\n").unwrap();
    std::fs::write(dir.path().join("b.rs"), "fn greet() {}\n").unwrap();
    std::fs::write(dir.path().join("c.py"), "def greet(): pass\n").unwrap();
    let pattern = dir.path().join("*.rs");
    assert!(is_target(&pattern), "a matching glob is a valid target");
    let results = collect(&[pattern], &[]).results;
    assert_eq!(results.len(), 2, "only the .rs files");
  }

  #[test]
  fn collect_dedups_the_same_file_spelled_two_ways() {
    // `<dir>/a.rs` and `<dir>/sub/../a.rs` are one file. `PathBuf` equality
    // compares components, so it folds away an *interior* `.` on its own
    // but keeps `..` (and a leading `./`) — those spellings compared
    // unequal, and the file was parsed, counted and rendered twice.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.rs"), "fn greet() {}\n").unwrap();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    let bare = dir.path().join("a.rs");
    let traversed = dir.path().join("sub").join("..").join("a.rs");
    assert_ne!(bare, traversed, "the two spellings must compare unequal");

    let results = collect(&[bare, traversed], &[]).results;
    assert_eq!(results.len(), 1, "one file, one parse");
    let o = resolve(
      results,
      0,
      &["greet".to_string()],
      crate::defaults::SHOW_LIMIT,
      true,
    );
    assert_eq!(o.files_scanned, 1);
    assert_eq!(o.total, 1);
    assert_eq!(o.files_matched(), 1);
    assert_eq!(o.shown, 1);
    assert_eq!(render_text(&o).matches("fn greet").count(), 1);
  }

  #[test]
  fn collect_dedups_an_explicit_file_against_a_differently_spelled_directory() {
    // The overlap that motivated the fix: an explicit file plus a
    // directory that contains it, reached by two spellings. Both the
    // duplicate body and the inflated `files_scanned` have to go.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.rs"), "fn greet() {}\n").unwrap();
    std::fs::write(dir.path().join("b.rs"), "fn other() {}\n").unwrap();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    let explicit = dir.path().join("a.rs");
    let walked = dir.path().join("sub").join("..");

    let results = collect(&[explicit.clone(), walked], &[]).results;
    assert_eq!(results.len(), 2, "two files on disk, two results");
    assert_eq!(
      results.iter().filter(|r| r.path == explicit).count(),
      1,
      "the explicit spelling is the one kept"
    );
    let o = resolve(
      results,
      0,
      &["greet".to_string()],
      crate::defaults::SHOW_LIMIT,
      true,
    );
    assert_eq!(o.files_scanned, 2, "coverage must not count a.rs twice");
    assert_eq!(o.total, 1);
    assert!(!o.truncated);
  }

  #[cfg(unix)]
  #[test]
  fn collect_dedups_the_same_file_reached_through_a_symlink() {
    // The case that decides the implementation: no amount of string
    // surgery on `link/a.rs` reveals that it is `real/a.rs`. Only asking
    // the filesystem does.
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    std::fs::create_dir(&real).unwrap();
    std::fs::write(real.join("a.rs"), "fn greet() {}\n").unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();

    let direct = real.join("a.rs");
    let via_link = link.join("a.rs");
    let results = collect(&[direct.clone(), via_link.clone()], &[]).results;
    assert_eq!(results.len(), 1, "one file, two routes to it");
    // `real` and `link` are the same length, so which spelling survives is
    // the documented tie-break (sort order), not the point of this test.
    assert!(
      results[0].path == direct || results[0].path == via_link,
      "the survivor must be one of the two spellings given: {:?}",
      results[0].path
    );
  }

  #[test]
  fn collect_shows_the_shortest_spelling_of_a_shared_file() {
    // Two walk roots are equally "the" root, so which spelling to display
    // has no principled answer — shortest is the one that reads best, and
    // it picks the direct route over a `..` detour.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.rs"), "fn greet() {}\n").unwrap();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    let short = dir.path().join("a.rs");
    let long = dir.path().join("sub").join("..").join("a.rs");

    // Given long-first, so passing order cannot be what decides it.
    let results = collect(&[long, short.clone()], &[]).results;
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].path, short, "shortest spelling wins");
  }

  #[test]
  fn the_needle_is_the_longest_word_of_the_last_part() {
    assert_eq!(needle("greet"), Some("greet"));
    assert_eq!(needle("Player.take_damage"), Some("take_damage"));
    assert_eq!(needle("$el"), Some("$el"));
    assert_eq!(needle("größe"), Some("größe"));
    assert_eq!(needle("empty?"), Some("empty"));
    assert_eq!(needle("run-impact"), Some("impact"));
    assert_eq!(needle("test reads map"), Some("reads"));
    // Names an adapter builds, and names with no word to look for.
    assert_eq!(needle("impl_Widget"), None);
    assert_eq!(needle("operator+"), None);
    assert_eq!(needle("operator_int"), None);
    assert_eq!(needle("Box.Companion"), None);
    assert_eq!(needle("Pair.0"), None);
    assert_eq!(needle("?"), None);
    assert_eq!(needle("Foo."), None);
  }

  #[test]
  fn the_probe_word_is_the_whole_last_part() {
    assert_eq!(
      probe_word("Player.take_damage").as_deref(),
      Some("take_damage")
    );
    assert_eq!(probe_word("run-impact").as_deref(), Some("run_impact"));
    assert_eq!(probe_word("empty?"), None);
    assert_eq!(probe_word("impl_Widget"), None);
    assert_eq!(probe_word("implWidget"), None);
    assert_eq!(probe_word("Operator_Int"), None);
    assert_eq!(probe_word("Companio"), None);
  }

  /// `a.rs` declares `greet`; `b.rs` and `c.py` never mention it; `notes.md`
  /// does not either, but Markdown is always parsed; `x.txt` is no language.
  fn mixed_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.rs"), "fn greet() {}\n").unwrap();
    std::fs::write(dir.path().join("b.rs"), "fn other() {}\n").unwrap();
    std::fs::write(dir.path().join("c.py"), "def other():\n    pass\n").unwrap();
    std::fs::write(dir.path().join("notes.md"), "# Notes\n\ntext\n").unwrap();
    std::fs::write(dir.path().join("x.txt"), "greet\n").unwrap();
    dir
  }

  #[test]
  fn collect_skips_a_file_whose_text_lacks_the_name_and_counts_it_as_searched() {
    let dir = mixed_dir();
    let all = collect(&[dir.path().to_path_buf()], &[]);
    assert_eq!((all.results.len(), all.skipped), (4, 0));

    let symbols = vec!["greet".to_string()];
    let c = collect(&[dir.path().to_path_buf()], &symbols);
    assert_eq!(c.skipped, 2, "b.rs and c.py");
    let parsed: Vec<String> = c
      .results
      .iter()
      .map(|r| r.path.file_name().unwrap().to_string_lossy().into_owned())
      .collect();
    assert_eq!(parsed, vec!["a.rs", "notes.md"]);
    let o = resolve(
      c.results,
      c.skipped,
      &symbols,
      crate::defaults::SHOW_LIMIT,
      true,
    );
    assert_eq!(
      o.files_scanned, 4,
      "the same ground an unfiltered run covers"
    );
    assert_eq!(o.total, 1);
  }

  #[test]
  fn an_explicit_file_is_skipped_the_same_way() {
    let dir = mixed_dir();
    let c = collect(&[dir.path().join("b.rs")], &["greet".to_string()]);
    assert_eq!((c.results.len(), c.skipped), (0, 1));
    let c = collect(&[dir.path().join("x.txt")], &["greet".to_string()]);
    assert_eq!(
      (c.results.len(), c.skipped),
      (0, 0),
      "no language, nothing searched"
    );
  }

  #[test]
  fn a_symbol_with_no_sound_needle_parses_everything() {
    let dir = mixed_dir();
    let symbols = vec!["greet".to_string(), "impl_Widget".to_string()];
    let c = collect(&[dir.path().to_path_buf()], &symbols);
    assert_eq!((c.results.len(), c.skipped), (4, 0));
  }

  #[cfg(unix)]
  #[test]
  fn one_file_parsed_by_one_spelling_and_skipped_by_another_counts_once() {
    // `a.md` is Markdown, so it is parsed; `a.rs` lacks the name, so it is
    // skipped. They are one file.
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("a.rs");
    std::fs::write(&real, "fn other() {}\n").unwrap();
    let link = dir.path().join("a.md");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let c = collect(&[real, link], &["nonexistent".to_string()]);
    assert_eq!(c.results.len() + c.skipped, 1);
  }

  fn suggested(dir: &Path, typed: &str) -> Vec<String> {
    suggestions(&[dir.to_path_buf()], &[typed.to_string()])
      .into_iter()
      .flat_map(|(_, s)| s.names)
      .collect()
  }

  #[test]
  fn a_built_name_is_still_suggested() {
    // An impl of a type the file does not declare is `impl_Gadget`, a name
    // not in the text, so the probe must not decide.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
      dir.path().join("w.rs"),
      "impl Clone for Gadget {\n  fn clone(&self) -> Self { todo!() }\n}\n",
    )
    .unwrap();
    assert_eq!(suggested(dir.path(), "implGadget"), vec!["impl_Gadget"]);
  }

  #[test]
  fn a_quoted_name_joined_by_hyphens_is_still_suggested() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
      dir.path().join("w.ts"),
      "export class W {\n  'run-impact'() {}\n}\n",
    )
    .unwrap();
    assert!(!suggested(dir.path(), "run_impact").is_empty());
  }

  #[cfg(unix)]
  #[test]
  fn the_parsed_spelling_of_a_file_wins_over_the_skipped_one() {
    // `a.py` lacks `Title` exactly, so it is skipped; `docs/n.md` is the same
    // file read as Markdown, where the heading matches. The shorter `a.py`
    // must not take its place.
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("a.py");
    std::fs::write(&real, "# Title\n").unwrap();
    std::fs::create_dir(dir.path().join("docs")).unwrap();
    let link = dir.path().join("docs/n.md");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let symbols = vec!["title".to_string()];
    let c = collect(&[real, link.clone()], &symbols);
    assert_eq!((c.results.len(), c.skipped), (1, 0));
    assert_eq!(c.results[0].path, link);
    let o = resolve(
      c.results,
      c.skipped,
      &symbols,
      crate::defaults::SHOW_LIMIT,
      true,
    );
    assert_eq!(o.total, 1);
  }

  #[test]
  fn an_extensionless_utf16_script_is_read_by_its_decoded_shebang() {
    let dir = tempfile::tempdir().unwrap();
    let mut bytes = vec![0xFF, 0xFE];
    for unit in "#!/usr/bin/env python3\ndef greet():\n    pass\n".encode_utf16() {
      bytes.extend_from_slice(&unit.to_le_bytes());
    }
    let script = dir.path().join("tool");
    std::fs::write(&script, bytes).unwrap();
    let c = collect(std::slice::from_ref(&script), &["greet".to_string()]);
    assert_eq!((c.results.len(), c.skipped), (1, 0));
    let c = collect(&[script], &["absent".to_string()]);
    assert_eq!((c.results.len(), c.skipped), (0, 1));
  }

  #[test]
  fn a_utf16_file_is_checked_as_text_not_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let mut bytes = vec![0xFF, 0xFE];
    for unit in "fn greet() {}\n".encode_utf16() {
      bytes.extend_from_slice(&unit.to_le_bytes());
    }
    std::fs::write(dir.path().join("wide.rs"), bytes).unwrap();
    let symbols = vec!["greet".to_string()];
    let c = collect(&[dir.path().to_path_buf()], &symbols);
    assert_eq!((c.results.len(), c.skipped), (1, 0));
    let o = resolve(
      c.results,
      c.skipped,
      &symbols,
      crate::defaults::SHOW_LIMIT,
      true,
    );
    assert_eq!(o.total, 1);
  }

  /// Every adapter's names against the text test: a file the test would
  /// skip for one of its own declared names must have no match for it. A new
  /// adapter that builds a name instead of reading it fails here rather than
  /// hiding a declaration from `show` (#298).
  #[test]
  fn a_skipped_file_declares_nothing_its_names_match() {
    let snippets = tempfile::tempdir().unwrap();
    let files: &[(&str, &str)] = &[
      (
        "lib.rs",
        "pub struct Widget<T>(T);\nimpl<T> Widget<T> { pub fn new(t: T) -> Self { Widget(t) } }\n\
         impl std::fmt::Display for Widget<u8> { fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { Ok(()) } }\n\
         impl<'a> From<&'a str> for &'a dyn Base {}\nimpl (u32, u32) {}\npub trait Base { fn r#type(&self); }\n\
         mod inner { pub enum Kind { A, B(u8) } macro_rules! m { () => {} } }\n",
      ),
      (
        "Ops.cs",
        "namespace App.Core {\n  public class Money {\n    public static Money operator +(Money a, Money b) => a;\n    \
         public static implicit operator int(Money m) => 0;\n    public int @class { get; set; }\n    \
         public event System.EventHandler Changed;\n    public int this[int i] => i;\n    public Money() {}\n  }\n  \
         public delegate void Handler();\n  public record Point(int X, int Y);\n}\n",
      ),
      (
        "Shapes.kt",
        "class Box(val w: Int) {\n  constructor() : this(0)\n  init { }\n  fun `odd name`() {}\n  companion object { fun make() = Box() }\n}\n\
         object Registry { val items = listOf<Int>() }\nenum class Color { RED, GREEN }\ntypealias Boxes = List<Box>\n",
      ),
      (
        "shop.rb",
        "module Shop\n  class Cart\n    attr_accessor :total\n    def empty?; true; end\n    def save!; end\n    \
         def +(o); self; end\n    def [](k); end\n    class << self\n      def build; new; end\n    end\n    \
         def self.plain; end\n  end\nend\n",
      ),
      (
        "shop_test.exs",
        "defmodule ShopTest do\n  use ExUnit.Case\n  describe \"totals\" do\n    test \"adds up\" do\n    end\n  end\n\
         defmodule Sub do\n    def run, do: :ok\n  end\nend\ndefimpl String.Chars, for: ShopTest do\n  def to_string(_), do: \"\"\nend\n",
      ),
      (
        "shapes.py",
        "class Shape:\n    def __init__(self):\n        self.x = 1\n    @property\n    def area(self):\n        return 0\n\
         def helper(*args):\n    lambda: 0\n",
      ),
      (
        "widget.ts",
        "export default function () {}\nexport class Widget {\n  constructor() {}\n  'quoted-key'() {}\n  \
         [Symbol.iterator]() {}\n  get size() { return 0 }\n}\nexport const make = () => new Widget();\n\
         export interface Shape { area(): number }\nexport enum Dir { Up }\nnamespace NS { export function f() {} }\n",
      ),
      (
        "Main.java",
        "package app;\npublic class Main {\n  public Main() {}\n  record Pair(int a, int b) {}\n  enum E { A }\n  \
         @interface Ann {}\n  static <T> T id(T t) { return t; }\n}\n",
      ),
      (
        "srv.go",
        "package srv\n\ntype Server struct{ addr string }\n\nfunc (s *Server) Listen() error { return nil }\n\n\
         type Handler interface{ Serve() }\n\nconst (\n\tA = iota\n\tB\n)\n\nfunc New() *Server { return &Server{} }\n",
      ),
      (
        "ops.cpp",
        "namespace {\nint hidden() { return 0; }\n}\nnamespace geo {\nstruct Vec {\n  Vec();\n  ~Vec();\n  \
         bool operator==(const Vec&) const;\n  int x;\n};\nVec::Vec() {}\nVec::~Vec() {}\n}\nclass { int y; } anon;\n",
      ),
      (
        "app.php",
        "<?php\nnamespace App;\nclass Cart {\n  public $total;\n  const MAX = 3;\n  public function add($x) {}\n}\n\
         function helper() {}\ninterface Shape {}\ntrait Logs {}\n",
      ),
      (
        "App.scala",
        "package app\nobject App {\n  def main(args: Array[String]): Unit = ()\n  val x = 1\n}\n\
         case class Point(x: Int)\ntrait Shape { def area: Double }\n",
      ),
      (
        "schema.sql",
        "CREATE TABLE users (id INT);\nCREATE TABLE [dbo].[orders] (id INT);\nCREATE VIEW \"My View\" AS SELECT 1;\n\
         CREATE FUNCTION total() RETURNS INT AS $$ SELECT 1 $$ LANGUAGE sql;\nCREATE INDEX idx_users ON users(id);\n",
      ),
    ];
    for (name, text) in files {
      std::fs::write(snippets.path().join(name), text).unwrap();
    }
    let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let results = collect(&[snippets.path().to_path_buf(), fixtures], &[]).results;

    let mut checked = 0usize;
    let mut languages = std::collections::BTreeSet::new();
    for r in &results {
      let source = crate::file_filter::read_source(&r.path).unwrap();
      for trail in crate::core::symbol_trails(r) {
        let name = trail.last().unwrap();
        let Some(filter) = TextFilter::new(std::slice::from_ref(name)) else {
          continue;
        };
        checked += 1;
        languages.insert(r.language);
        assert!(
          filter.keeps(&r.path, &source) || crate::core::find_symbols(r, name).is_empty(),
          "{}: the text test would skip the file declaring `{}` ({})",
          r.path.display(),
          name,
          trail.join(".")
        );
      }
    }
    // Every language with names the test can vouch for took part.
    for lang in [
      "rust",
      "csharp",
      "kotlin",
      "ruby",
      "elixir",
      "python",
      "typescript",
      "java",
      "go",
      "cpp",
      "php",
      "scala",
      "sql",
    ] {
      assert!(
        languages.contains(lang),
        "no `{lang}` declaration was checked"
      );
    }
    assert!(checked > 200, "only {checked} names checked");
  }

  #[test]
  fn json_carries_coverage_and_the_v2_schema() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.rs");
    std::fs::write(&a, "fn greet() {}\n").unwrap();
    let o = resolve(
      collect(&[a], &[]).results,
      0,
      &["greet".to_string()],
      crate::defaults::SHOW_LIMIT,
      true,
    );
    let v: serde_json::Value = serde_json::from_str(&render_json(&o, false)).unwrap();
    assert_eq!(v["schema"], "ast-bro.show.v2");
    assert_eq!(v["files_scanned"], 1);
    assert_eq!(v["total"], 1);
    assert_eq!(v["files"][0]["language"], "rust");
  }
}
