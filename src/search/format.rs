//! Text + JSON renderers for the search subcommands.
//!
//! Mirrors the convention in `src/core.rs:render_*` — every subcommand has a
//! human-friendly text form (the default) and a JSON form gated by `--json`.
//! The CLI and MCP tool handlers both call into here so output is consistent
//! between the two surfaces.

use crate::search::chunker::ChunkKind;
use crate::search::index::{Meta, SearchHit};
use colored::Colorize;
use serde_json::{json, Value};
use std::path::Path;

pub const JSON_SCHEMA_SEARCH: &str = "ast-bro.search.v1";
pub const JSON_SCHEMA_RELATED: &str = "ast-bro.related.v1";
pub const JSON_SCHEMA_INDEX: &str = "ast-bro.index-stats.v1";

/// Text rendering of search hits. One block per hit, separated by blank lines.
pub fn render_search_text(query: &str, hits: &[SearchHit]) -> String {
  if hits.is_empty() {
    return format!("No results for '{}'.\n", query.yellow());
  }
  let mut out = String::new();
  out.push_str(&format!(
    "# {} result(s) for '{}'\n",
    hits.len().to_string().bold(),
    query.yellow(),
  ));
  for hit in hits {
    out.push('\n');
    out.push_str(&render_hit_header(hit));
    out.push_str(&render_hit_body(hit, Some(query)));
  }
  out
}

/// `oversized` names the files the index left out for their size (#112), so
/// a JSON consumer, which reads no note, can tell an answer missing them.
pub fn render_search_json(
  query: &str,
  alpha: f32,
  hits: &[SearchHit],
  oversized: &[String],
  pretty: bool,
) -> String {
  let v = json!({
      "schema": JSON_SCHEMA_SEARCH,
      "query": query,
      "alpha": alpha,
      "results": hits.iter().map(hit_to_json).collect::<Vec<_>>(),
      "oversized": oversized,
  });
  to_json(&v, pretty)
}

pub fn render_related_text(file_path: &str, line: u32, hits: &[SearchHit]) -> String {
  let source_label = format!("{}:{}", file_path, line);
  if hits.is_empty() {
    return format!("No related chunks for {}.\n", source_label.cyan().bold());
  }
  let mut out = format!(
    "# {} related chunk(s) for {}\n",
    hits.len().to_string().bold(),
    source_label.cyan().bold(),
  );
  for hit in hits {
    out.push('\n');
    out.push_str(&render_hit_header(hit));
    out.push_str(&render_hit_body(hit, None));
  }
  out
}

/// Shared header for one hit: `<cyan-bold path>:<lines>  [score X.XXX]` (score
/// dimmed), followed by the breadcrumb and chunk level when they add anything.
fn render_hit_header(hit: &SearchHit) -> String {
  let location = format!(
    "{}:{}-{}",
    hit.chunk.file_path, hit.chunk.start_line, hit.chunk.end_line
  );
  let score = format!("[score {:.3}]", hit.score);
  let mut out = format!("{}  {}\n", location.cyan().bold(), score.dimmed());

  let mut note = String::new();
  if !hit.chunk.breadcrumb.is_empty() {
    note.push_str(&hit.chunk.breadcrumb);
  }
  // `Source` is the ordinary case and says nothing worth a line; the other
  // levels change how the result should be read.
  let level = match hit.chunk.kind {
    ChunkKind::Source => "",
    ChunkKind::Enclosing => "whole member",
    ChunkKind::Part => "part of member",
    ChunkKind::Outline => "file outline",
  };
  if !level.is_empty() {
    if !note.is_empty() {
      note.push_str("  ");
    }
    note.push('(');
    note.push_str(level);
    note.push(')');
  }
  if !note.is_empty() {
    out.push_str(&format!("  {}\n", note.dimmed()));
  }
  out
}

/// The most of a hit's chunk that text output prints, counted as printed
/// (indent and newline included), and of any one line of it. A chunk is a
/// whole callable, and a minified bundle is one callable a megabyte long on a
/// single line, which a hit printed whole, into an agent's context through
/// MCP as well (#195).
const HIT_BODY_MAX_BYTES: usize = 4_000;
const HIT_LINE_MAX_CHARS: usize = 300;
/// The query terms an excerpt is placed by, most specific first; the rest of
/// a long query adds work and no better place.
const EXCERPT_TERMS: usize = 16;
const INDENT: &str = "    ";

/// Shared body: chunk content indented by 4 spaces, no syntax colouring. A
/// small chunk prints whole and verbatim; a larger one prints an excerpt,
/// from the first line holding a term of `query` (or the first line), for as
/// many lines as fit, each long line cut to a window around the term, then a
/// line saying what was left out and where it is.
fn render_hit_body(hit: &SearchHit, query: Option<&str>) -> String {
  let content = &hit.chunk.content;
  let printed = |line: &str| INDENT.len() + line.len() + 1;
  let fits = content.lines().map(printed).sum::<usize>() <= HIT_BODY_MAX_BYTES
    && content
      .lines()
      .all(|l| l.chars().count() <= HIT_LINE_MAX_CHARS);
  let mut out = String::with_capacity(content.len().min(HIT_BODY_MAX_BYTES) + 160);
  if fits {
    for line in content.lines() {
      out.push_str(INDENT);
      out.push_str(line);
      out.push('\n');
    }
    return out;
  }
  let terms = excerpt_terms(query);
  let lines: Vec<&str> = content.lines().collect();
  // The most specific term that occurs, at its first line.
  let first = terms
    .iter()
    .find_map(|t| {
      lines
        .iter()
        .position(|l| l.to_ascii_lowercase().contains(t.as_str()))
    })
    .unwrap_or(0);
  let mut budget = HIT_BODY_MAX_BYTES;
  let mut last = first;
  for (i, line) in lines.iter().enumerate().skip(first) {
    let clipped = clip_line(line, &terms);
    let cost = printed(&clipped);
    if cost > budget && i > first {
      break;
    }
    budget = budget.saturating_sub(cost);
    out.push_str(INDENT);
    out.push_str(&clipped);
    out.push('\n');
    last = i;
  }
  if hit.chunk.kind == ChunkKind::Outline {
    // An outline's lines are entries under the file's path, which opens it,
    // not source lines, so it says which entries it showed.
    let entry = |i: usize| i.max(1);
    out.push_str(&format!(
      "{INDENT}… an excerpt, entries {}-{} of the outline's {} ({} bytes)\n",
      entry(first),
      entry(last),
      lines.len().saturating_sub(1),
      content.len(),
    ));
  } else {
    out.push_str(&format!(
      "{INDENT}… an excerpt, lines {}-{} of the chunk's {} ({} bytes); read the range above for the rest\n",
      hit.chunk.start_line as usize + first,
      hit.chunk.start_line as usize + last,
      lines.len(),
      content.len(),
    ));
  }
  out
}

/// The terms an excerpt is placed by: the query tokenized as retrieval
/// tokenizes it (identifiers, lowercased, compounds split), longest first,
/// so the most specific one that occurs decides.
fn excerpt_terms(query: Option<&str>) -> Vec<String> {
  let mut terms = query
    .map(crate::search::tokens::tokenize)
    .unwrap_or_default();
  terms.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
  terms.dedup();
  terms.truncate(EXCERPT_TERMS);
  terms
}

/// `line`, cut to [`HIT_LINE_MAX_CHARS`] around the most specific of `terms`
/// it holds (or from its start), with `…` where it was cut.
fn clip_line(line: &str, terms: &[String]) -> String {
  if line.chars().count() <= HIT_LINE_MAX_CHARS {
    return line.to_string();
  }
  // ASCII lowercasing keeps every byte where it was, so an offset found in
  // the copy is an offset in the line.
  let low = line.to_ascii_lowercase();
  let hit = terms.iter().find_map(|t| low.find(t.as_str())).unwrap_or(0);
  let start = line[..hit]
    .char_indices()
    .rev()
    .nth(HIT_LINE_MAX_CHARS / 3)
    .map_or(0, |(i, _)| i);
  let end = line[start..]
    .char_indices()
    .nth(HIT_LINE_MAX_CHARS)
    .map_or(line.len(), |(i, _)| start + i);
  format!(
    "{}{}{}",
    if start > 0 { "…" } else { "" },
    &line[start..end],
    if end < line.len() { "…" } else { "" }
  )
}

pub fn render_related_json(
  file_path: &str,
  line: u32,
  hits: &[SearchHit],
  oversized: &[String],
  pretty: bool,
) -> String {
  let v = json!({
      "schema": JSON_SCHEMA_RELATED,
      "source": { "path": file_path, "line": line },
      "results": hits.iter().map(hit_to_json).collect::<Vec<_>>(),
      "oversized": oversized,
  });
  to_json(&v, pretty)
}

pub fn render_index_stats_text(meta: &Meta, file_count: usize, home: &Path) -> String {
  let label = |s: &str| format!("{:<8}", s).bold().to_string();
  let dim = |s: String| s.dimmed().to_string();
  let corpus_display = if meta.indexed_corpus.is_empty() {
    "(whole repo)".to_string()
  } else {
    meta.indexed_corpus.clone()
  };
  let total = meta.chunk_count as usize;
  let tombs = meta.tombstones.len();
  let live = total.saturating_sub(tombs);
  let chunks_line = if tombs == 0 {
    meta.chunk_count.to_string().green().bold().to_string()
  } else {
    format!(
      "{} {}",
      live.to_string().green().bold(),
      dim(format!("({} live · {} tombstoned)", live, tombs)),
    )
  };
  let left_out = if meta.oversized.is_empty() {
    String::new()
  } else {
    format!(
      "{} {} {}\n",
      label("Skipped:"),
      meta.oversized.len().to_string().yellow().bold(),
      dim(format!(
        "file(s) over {} MB",
        crate::search::cache::MAX_INDEX_FILE_BYTES / 1_000_000
      )),
    )
  };
  format!(
    "# Index stats\n\
         {schema_l} {schema}\n\
         {home_l} {home}\n\
         {corpus_l} {corpus}\n\
         {model_l} {model_id} {dim_suffix}\n\
         {chunks_l} {chunks}\n\
         {files_l} {files}\n\
         {left_out}\
         {built_l} {created} {unix_tag}\n",
    schema_l = label("Schema:"),
    home_l = label("Home:"),
    corpus_l = label("Corpus:"),
    model_l = label("Model:"),
    chunks_l = label("Chunks:"),
    files_l = label("Files:"),
    built_l = label("Built:"),
    schema = meta.schema,
    home = home.display().to_string().cyan(),
    corpus = corpus_display.cyan(),
    model_id = meta.model.id.cyan(),
    dim_suffix = dim(format!("(dim {})", meta.model.dim)),
    chunks = chunks_line,
    files = file_count.to_string().green().bold(),
    created = meta.created_unix,
    unix_tag = dim("(UNIX)".to_string()),
  )
}

pub fn render_index_stats_json(
  meta: &Meta,
  file_count: usize,
  home: &Path,
  pretty: bool,
) -> String {
  let total = meta.chunk_count as usize;
  let tombs = meta.tombstones.len();
  let live = total.saturating_sub(tombs);
  let v = json!({
      "schema": JSON_SCHEMA_INDEX,
      "ast_bro_version": meta.ast_bro_version,
      "home": home.display().to_string(),
      "indexed_corpus": meta.indexed_corpus,
      "model_id": meta.model.id,
      "dim": meta.model.dim,
      "chunk_count": meta.chunk_count,
      "live_chunk_count": live,
      "tombstone_count": tombs,
      "file_count": file_count,
      "oversized": meta.oversized,
      "created_unix": meta.created_unix,
  });
  to_json(&v, pretty)
}

fn hit_to_json(hit: &SearchHit) -> Value {
  json!({
      "path": hit.chunk.file_path,
      "start_line": hit.chunk.start_line,
      "end_line": hit.chunk.end_line,
      // Line numbers cannot place an answer that starts or ends mid-line,
      // which the eval harness needs for a span written as `line:column`.
      "start_byte": hit.chunk.start_byte,
      "end_byte": hit.chunk.end_byte,
      "language": hit.chunk.language,
      "score": hit.score,
      "breadcrumb": hit.chunk.breadcrumb,
      "kind": match hit.chunk.kind {
          ChunkKind::Source => "source",
          ChunkKind::Enclosing => "enclosing",
          ChunkKind::Part => "part",
          ChunkKind::Outline => "outline",
      },
      "content": hit.chunk.content,
  })
}

fn to_json(v: &Value, pretty: bool) -> String {
  if pretty {
    serde_json::to_string_pretty(v).unwrap_or_else(|e| format!("<json error: {e}>"))
  } else {
    serde_json::to_string(v).unwrap_or_else(|e| format!("<json error: {e}>"))
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::search::chunker::{Chunk, ChunkKind};
  use crate::search::index::ModelMeta;

  fn hit(path: &str, score: f32, content: &str) -> SearchHit {
    SearchHit {
      chunk: Chunk {
        content: content.to_string(),
        file_path: path.to_string(),
        start_line: 1,
        end_line: 5,
        start_byte: 0,
        end_byte: content.len() as u32,
        language: "rust".to_string(),
        breadcrumb: String::new(),
        kind: ChunkKind::Source,
      },
      score,
    }
  }

  /// A minified bundle is one chunk on one line, and a hit prints a window of
  /// it around the query's term, not the megabyte (#195).
  #[test]
  fn a_minified_chunk_prints_a_window_around_the_term() {
    let bundle: String = (0..20_000)
      .map(|i| format!("function f{i}(e){{return e}}"))
      .collect::<String>()
      + "function needle_here(){return 1}";
    let out = render_search_text("needle_here", &[hit("public/main.js", 0.5, &bundle)]);
    assert!(out.len() < 2 * HIT_BODY_MAX_BYTES, "{} bytes", out.len());
    // In the body, not only in the heading that echoes the query.
    let body: String = out.lines().filter(|l| l.starts_with(INDENT)).collect();
    assert!(body.contains("needle_here"), "{out}");
    assert!(out.contains("… an excerpt"), "{out}");
    assert!(out.contains(&format!("({} bytes)", bundle.len())), "{out}");
  }

  /// A long chunk prints from the first line holding a term, as many lines
  /// as the budget allows, and says which lines it showed.
  #[test]
  fn a_long_chunk_prints_an_excerpt_from_the_first_matching_line() {
    let body: String = (0..2_000)
      .map(|i| {
        if i == 700 {
          "let needle = compute();\n".to_string()
        } else {
          format!("let x{i} = {i};\n")
        }
      })
      .collect();
    let out = render_search_text("needle", &[hit("src/big.rs", 0.5, &body)]);
    assert!(out.len() < 2 * HIT_BODY_MAX_BYTES, "{} bytes", out.len());
    let first_body_line = out.lines().find(|l| l.starts_with(INDENT)).unwrap();
    assert_eq!(first_body_line, "    let needle = compute();");
    // Lines after the match follow it, and the range says so.
    assert!(out.contains("    let x701 = 701;"), "{out}");
    assert!(!out.contains("lines 701-701 "), "{out}");
  }

  /// Blank lines cost their indent and newline, so a chunk of them cannot
  /// print past the cap.
  #[test]
  fn blank_lines_count_against_the_cap() {
    let body = format!("fn needle() {{{}}}", "\n".repeat(100_000));
    let out = render_search_text("needle", &[hit("src/a.rs", 0.5, &body)]);
    assert!(out.len() < 2 * HIT_BODY_MAX_BYTES, "{} bytes", out.len());
  }

  /// The query is tokenized as retrieval does: `needle()` finds `needle`, and
  /// a compound finds its parts.
  #[test]
  fn excerpt_terms_are_the_query_as_retrieval_reads_it() {
    let terms = excerpt_terms(Some("needle() HandlerStack"));
    for t in ["needle", "handlerstack", "handler", "stack"] {
      assert!(terms.contains(&t.to_string()), "{t}: {terms:?}");
    }
    assert_eq!(terms[0], "handlerstack", "longest first: {terms:?}");
  }

  /// An outline's lines are entries under the path that opens it, so its
  /// excerpt names entries, counted without that path, and no source lines.
  #[test]
  fn an_outline_excerpt_names_entries_not_lines() {
    let content = format!("src/a.rs\n{}", "sig :: fn x()\n".repeat(2_000));
    let mut h = hit("src/a.rs", 0.5, &content);
    h.chunk.kind = ChunkKind::Outline;
    let out = render_search_text("x", &[h]);
    assert!(out.contains("entries 1-"), "{out}");
    assert!(out.contains("of the outline's 2000 "), "{out}");
    assert!(!out.contains("read the range above"), "{out}");
    // One long entry that holds the term is entry 1, not 2.
    let one = format!("src/a.rs\nneedle {}", "x".repeat(400));
    let mut h = hit("src/a.rs", 0.5, &one);
    h.chunk.kind = ChunkKind::Outline;
    let out = render_search_text("needle", &[h]);
    assert!(out.contains("entries 1-1 of the outline's 1 "), "{out}");
  }

  /// With no query (`find-related`), the excerpt starts at the chunk's start.
  #[test]
  fn an_excerpt_without_a_query_starts_at_the_top() {
    let body = "x".repeat(10_000);
    let out = render_related_text("src/a.rs", 1, &[hit("src/b.rs", 0.5, &body)]);
    assert!(
      out.contains(&format!("    {}…", "x".repeat(HIT_LINE_MAX_CHARS))),
      "{out}"
    );
  }

  #[test]
  fn search_text_empty() {
    let out = render_search_text("foo", &[]);
    assert!(out.contains("No results for"));
    assert!(out.contains("foo"));
  }

  #[test]
  fn search_text_includes_path_score_and_content() {
    let h = hit("src/foo.rs", 0.842, "fn x() {}\nfn y() {}");
    let out = render_search_text("foo", &[h]);
    assert!(out.contains("src/foo.rs:1-5"));
    assert!(out.contains("[score 0.842]"));
    assert!(out.contains("fn x()"));
    // Content lines are indented.
    assert!(out.contains("    fn x() {}"));
  }

  #[test]
  fn search_json_has_schema_and_results() {
    let h = hit("a.rs", 0.5, "x");
    let out = render_search_json("q", 0.3, &[h], &["big.rs".to_string()], true);
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["schema"], JSON_SCHEMA_SEARCH);
    assert_eq!(v["query"], "q");
    assert!((v["alpha"].as_f64().unwrap() - 0.3).abs() < 1e-6);
    assert_eq!(v["results"].as_array().unwrap().len(), 1);
    assert_eq!(v["results"][0]["path"], "a.rs");
    assert_eq!(v["oversized"], serde_json::json!(["big.rs"]));
  }

  #[test]
  fn related_text_and_json() {
    let h = hit("b.rs", 0.7, "y");
    let txt = render_related_text("a.rs", 12, std::slice::from_ref(&h));
    assert!(txt.contains("a.rs:12"));
    let v: Value = serde_json::from_str(&render_related_json("a.rs", 12, &[h], &[], true)).unwrap();
    assert_eq!(v["schema"], JSON_SCHEMA_RELATED);
    assert_eq!(v["source"]["path"], "a.rs");
    assert_eq!(v["source"]["line"], 12);
  }

  #[test]
  fn related_json_not_found_is_empty_results_envelope() {
    // The not-found path renders this exact document in JSON mode.
    let v: Value =
      serde_json::from_str(&render_related_json("missing.rs", 7, &[], &[], false)).unwrap();
    assert_eq!(v["schema"], JSON_SCHEMA_RELATED);
    assert_eq!(v["source"]["path"], "missing.rs");
    assert_eq!(v["source"]["line"], 7);
    assert_eq!(v["results"].as_array().unwrap().len(), 0);
  }

  #[test]
  fn index_stats_json() {
    let meta = Meta {
      schema: "ast-bro.search-index.v1".to_string(),
      ast_bro_version: "0.0.0".to_string(),
      model: ModelMeta {
        id: "m".into(),
        ..ModelMeta::current()
      },
      created_unix: 42,
      chunk_count: 7,
      embedding_dtype: "f32_le".to_string(),
      tombstones: vec![],
      indexed_corpus: "packages".to_string(),
      oversized: Vec::new(),
      sums: None,
    };
    let home = Path::new("/r");
    let v: Value = serde_json::from_str(&render_index_stats_json(&meta, 3, home, true)).unwrap();
    assert_eq!(v["schema"], JSON_SCHEMA_INDEX);
    assert_eq!(v["chunk_count"], 7);
    assert_eq!(v["file_count"], 3);
    assert_eq!(v["created_unix"], 42);
    assert_eq!(v["home"], "/r");
    assert_eq!(v["indexed_corpus"], "packages");
    assert_eq!(v["oversized"], serde_json::json!([]));
  }

  /// `text` without its ANSI colour sequences.
  fn strip_ansi(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
      if c == '\u{1b}' {
        for c in chars.by_ref() {
          if c.is_ascii_alphabetic() {
            break;
          }
        }
      } else {
        out.push(c);
      }
    }
    out
  }

  #[test]
  fn index_stats_name_the_files_left_out_for_size() {
    let meta = Meta {
      schema: "ast-bro.search-index.v1".to_string(),
      ast_bro_version: "0.0.0".to_string(),
      model: ModelMeta::current(),
      created_unix: 0,
      chunk_count: 1,
      embedding_dtype: "f32_le".to_string(),
      tombstones: vec![],
      indexed_corpus: String::new(),
      oversized: vec!["big.rs".to_string(), "dist/app.js".to_string()],
      sums: None,
    };
    let home = Path::new("/r");
    let text = render_index_stats_text(&meta, 1, home);
    let plain = strip_ansi(&text);
    assert!(plain.contains("Skipped: 2 file(s) over 2 MB"), "{plain}");
    let v: Value = serde_json::from_str(&render_index_stats_json(&meta, 1, home, false)).unwrap();
    assert_eq!(v["oversized"], serde_json::json!(["big.rs", "dist/app.js"]));
  }

  #[test]
  fn index_stats_text_includes_home_and_corpus() {
    let meta = Meta {
      schema: "ast-bro.search-index.v1".to_string(),
      ast_bro_version: "0.0.0".to_string(),
      model: ModelMeta {
        id: "m".into(),
        ..ModelMeta::current()
      },
      created_unix: 0,
      chunk_count: 0,
      embedding_dtype: "f32_le".to_string(),
      tombstones: vec![],
      indexed_corpus: String::new(),
      oversized: Vec::new(),
      sums: None,
    };
    let out = render_index_stats_text(&meta, 0, Path::new("/r"));
    assert!(out.contains("Home:"));
    assert!(out.contains("/r"));
    assert!(out.contains("Corpus:"));
    assert!(out.contains("(whole repo)"));
  }
}
