//! `context` — token-budgeted context pack for a symbol.
//!
//! Greedy knapsack: target body (full) → direct callees (bodies) → direct
//! callers (signatures) → transitive callees/callers (signatures only) →
//! file reverse-deps (signatures). Fits the most relevant context for the
//! target into a caller-supplied token budget (~4 bytes per token).
//!
//! An LLM agent asking `context handleRequest --budget 2000` gets a single
//! payload of everything relevant to the symbol it's working on, instead of
//! chaining 4-5 separate `show`/`callers`/`callees` calls.

use std::path::{Path, PathBuf};

use colored::Colorize;
use serde::Serialize;
use serde_json::json;

use crate::calls::cli_helpers::{
  is_function, is_member, resolve_target_full, stands_for_type, without_function_sides,
  ResolvedTarget, SymbolKind,
};
use crate::calls::graph::{CallGraph, CallTarget, Confidence, Qn};
use crate::calls::traverse;
use crate::graph_cache;

const BYTES_PER_TOKEN: usize = 4;

type ParsedFileCache = std::collections::HashMap<PathBuf, Option<crate::core::ParseResult>>;

fn parse_file_cached<'a>(
  path: &Path,
  cache: &'a mut ParsedFileCache,
) -> &'a Option<crate::core::ParseResult> {
  // `entry` needs an owned key, so it allocates a PathBuf on every call even
  // on hits. Probe first and only pay the allocation when actually inserting.
  if cache.contains_key(path) {
    return &cache[path];
  }
  cache
    .entry(path.to_path_buf())
    .or_insert_with(|| crate::parse_file(path))
}

pub struct ContextOptions {
  pub budget: usize,
  pub json: bool,
  pub pretty: bool,
  /// `--kind`: report only matches of this kind.
  pub kind: Option<TargetKind>,
}

/// Which kind of match `--kind` keeps. A function and a type can share one
/// qualified name — Kotlin's `fun Job()` beside `interface Job`, a TS
/// interface merged with a function, C++'s `struct stat` beside `stat()` —
/// and no suffix tells those apart (#192). The words are the ones the JSON
/// `candidates` use, so a caller can pass back what it was shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TargetKind {
  Callable,
  Type,
}

impl TargetKind {
  fn as_str(self) -> &'static str {
    match self {
      TargetKind::Callable => "callable",
      TargetKind::Type => "type",
    }
  }

  fn other(self) -> TargetKind {
    match self {
      TargetKind::Callable => TargetKind::Type,
      TargetKind::Type => TargetKind::Callable,
    }
  }
}

/// A match's kind as `--kind` and the JSON name it. A callable match that
/// stands for a type — a constructed class reached through its `new Foo()`
/// edges — is that type, not a second definition. A variable of its name is one.
fn kind_of(calls: &CallGraph, c: &ResolvedTarget) -> TargetKind {
  let is_type = || stands_for_type(calls, &c.qn) && !is_member(calls, &c.qn);
  if c.kind == SymbolKind::Type || is_type() {
    TargetKind::Type
  } else {
    TargetKind::Callable
  }
}

/// The definitions `--kind` keeps, in resolution order. A class that is
/// constructed is one, whose report walks the type (implementors, methods,
/// dependents). It comes before a variable of its name, `const Box = make()`
/// beside `interface Box`, which takes `--kind callable`.
fn select(
  calls: &CallGraph,
  candidates: Vec<ResolvedTarget>,
  kind: Option<TargetKind>,
) -> Vec<ResolvedTarget> {
  let mut kept = match kind {
    Some(TargetKind::Callable) => candidates,
    _ => without_function_sides(calls, candidates),
  };
  kept.retain(|c| kind.is_none_or(|k| kind_of(calls, c) == k));
  kept
}

/// What the note and the JSON say of the matches, the reported one first.
fn definitions<'a>(
  calls: &CallGraph,
  candidates: &'a [ResolvedTarget],
) -> Vec<(&'a Qn, TargetKind)> {
  candidates
    .iter()
    .map(|c| (&c.qn, kind_of(calls, c)))
    .collect()
}

/// `--kind` left nothing: say what the name does match.
fn kind_not_found(target: &str, kind: TargetKind) -> String {
  format!(
    "no {} matches '{}'; it names a {} here",
    kind.as_str(),
    target,
    kind.other().as_str()
  )
}

#[derive(Debug, Clone, Serialize)]
pub struct ContextEntry {
  pub label: String,
  pub qn: String,
  pub file: String,
  pub line: u32,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub kind: Option<String>,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub body: Option<String>,
  pub signature: Option<String>,
  pub tokens: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct ContextReport {
  pub symbol: String,
  pub budget: usize,
  pub used: usize,
  pub entries: Vec<ContextEntry>,
  pub truncated: bool,
  pub target_omitted: bool,
  pub body_unavailable: bool,
}

fn estimate_tokens(bytes: usize) -> usize {
  bytes.div_ceil(BYTES_PER_TOKEN)
}

/// Push the target's entry, degrading to fit the remaining budget:
/// full body → signature only → metadata only. Shared by the callable
/// and type branches of `build_context`.
///
/// Returns `(target_omitted, body_unavailable)`.
#[allow(clippy::too_many_arguments)]
fn push_target_entry(
  qn: &str,
  file: String,
  line: u32,
  kind: String,
  body: Option<String>,
  sig: Option<String>,
  budget: usize,
  used: &mut usize,
  entries: &mut Vec<ContextEntry>,
) -> (bool, bool) {
  let entry = |label: &str, body: Option<String>, sig: Option<String>, tok: usize| ContextEntry {
    label: label.into(),
    qn: qn.to_string(),
    file: file.clone(),
    line,
    kind: Some(kind.clone()),
    body,
    signature: sig,
    tokens: tok,
  };
  match (body, sig) {
    (Some(b), sig) => {
      let tok = estimate_tokens(b.len());
      if tok <= budget.saturating_sub(*used) {
        *used += tok;
        entries.push(entry("target", Some(b), sig, tok));
        (false, false)
      } else {
        let sig_tok = sig.as_ref().map(|s| estimate_tokens(s.len())).unwrap_or(0);
        if sig.is_some() && sig_tok <= budget.saturating_sub(*used) {
          *used += sig_tok;
          entries.push(entry(
            "target (signature only — budget)",
            None,
            sig,
            sig_tok,
          ));
        } else {
          entries.push(entry("target (metadata only — budget)", None, None, 0));
        }
        (true, false)
      }
    }
    (None, Some(s)) => {
      let sig_tok = estimate_tokens(s.len());
      if sig_tok <= budget.saturating_sub(*used) {
        *used += sig_tok;
        entries.push(entry(
          "target (signature only — unresolved)",
          None,
          Some(s),
          sig_tok,
        ));
      } else {
        // Signature won't fit either — still record a metadata-only
        // entry so the target isn't silently absent from the pack.
        entries.push(entry("target (metadata only — unresolved)", None, None, 0));
      }
      (false, true)
    }
    (None, None) => {
      entries.push(entry("target (metadata only — unresolved)", None, None, 0));
      (false, true)
    }
  }
}

pub fn run_context(target: &str, path: &Path, opts: &ContextOptions, rebuild: bool) -> i32 {
  let (root, graph) = match graph_cache::load_for_symbol_query("context", path, rebuild, opts.json)
  {
    Ok(pair) => pair,
    Err(code) => return code,
  };
  let calls = graph.calls();
  let candidates = resolve_target_full(calls, target);
  if candidates.is_empty() {
    // Only what `--kind` would keep, so the suggestion survives the retry.
    let near = crate::calls::cli_helpers::near_misses(calls, target, true, |t| {
      opts.kind.is_none_or(|k| kind_of(calls, t) == k)
    });
    return crate::cli_error::symbol_not_found("context", target, path, &near, opts.json);
  }
  let candidates = select(calls, candidates, opts.kind);
  if let (true, Some(kind)) = (candidates.is_empty(), opts.kind) {
    return crate::cli_error::CliError::new(
      "context",
      crate::cli_error::ErrorKind::SymbolNotFound,
      kind_not_found(target, kind),
    )
    .hint(format!(
      "Drop --kind, or pass --kind {}.",
      kind.other().as_str()
    ))
    .emit(opts.json);
  }

  let defs = definitions(calls, &candidates);
  if let Some(note) = ambiguity_note(target, &defs, &|k| format!("--kind {}", k.as_str())) {
    eprintln!("{note}");
  }
  let report = build_context(&candidates[0], calls, &root, opts);

  if opts.json {
    let doc = context_doc(&report, &defs);
    let json_str = if opts.pretty {
      serde_json::to_string_pretty(&doc)
    } else {
      serde_json::to_string(&doc)
    };
    println!("{}", json_str.unwrap_or_default());
  } else {
    print!("{}", render_text(&report));
  }
  0
}

/// The note for a target that matched more than one definition, naming the
/// one the report is about and how to reach the others: a suffix picks a
/// different qn, `--kind` the other half of a qn a function and a type share.
/// `kind_flag` spells `--kind` for the surface (`kind: "type"` on MCP).
fn ambiguity_note(
  target: &str,
  defs: &[(&Qn, TargetKind)],
  kind_flag: &dyn Fn(TargetKind) -> String,
) -> Option<String> {
  let (&(qn, kind), others) = defs.split_first()?;
  if others.is_empty() {
    return None;
  }
  let mut note = format!(
    "# note: '{}' matched {} symbols; showing '{}'",
    target,
    defs.len(),
    qn.as_str()
  );
  match others.iter().find(|(q, k)| *q == qn && *k != kind) {
    Some(&(_, twin)) => note.push_str(&format!(
      " ({}). A {} shares that qualified name, so no suffix picks it: pass {} to see it.",
      kind.as_str(),
      twin.as_str(),
      kind_flag(twin)
    )),
    None => note.push('.'),
  }
  if others.iter().any(|(q, _)| *q != qn) {
    note.push_str(" Use a more specific suffix (e.g. 'Type.method') to pick another.");
  }
  Some(note)
}

/// How many of an ambiguous target's matches the JSON names. A bare `new`
/// matches hundreds of symbols in a large repository, and the list must not
/// outweigh the report it qualifies.
const CANDIDATE_CAP: usize = 25;

/// The `ast-bro.context.v1` document. When the target matched more than one
/// definition, `candidates` names up to `CANDIDATE_CAP` of them by qualified
/// name and kind, the reported one first, with the true count in
/// `candidates_total` and `candidates_truncated` set when the list was cut.
fn context_doc(report: &ContextReport, defs: &[(&Qn, TargetKind)]) -> serde_json::Value {
  let mut doc = json!({
      "schema": "ast-bro.context.v1",
      "report": report,
  });
  if defs.len() > 1 {
    // A function and a type may share a qn, so the kind is what tells those
    // two apart — and what `--kind` takes to pick one.
    doc["candidates"] = defs
      .iter()
      .take(CANDIDATE_CAP)
      .map(|(qn, kind)| json!({"qualified_name": qn.as_str(), "kind": kind.as_str()}))
      .collect::<Vec<_>>()
      .into();
    doc["candidates_total"] = defs.len().into();
    doc["candidates_truncated"] = (defs.len() > CANDIDATE_CAP).into();
  }
  doc
}

fn build_context(
  c: &ResolvedTarget,
  calls: &CallGraph,
  root: &Path,
  opts: &ContextOptions,
) -> ContextReport {
  let budget_tokens = opts.budget;
  let mut used: usize = 0;
  let mut entries: Vec<ContextEntry> = Vec::new();
  let mut truncated = false;
  let mut target_omitted = false;
  let mut body_unavailable = false;

  let mut seen_qns: std::collections::HashSet<String> = std::collections::HashSet::new();
  seen_qns.insert(c.qn.as_str().to_string());

  let mut parse_cache: ParsedFileCache = std::collections::HashMap::new();

  if c.kind == SymbolKind::Callable {
    let (body, sig, file_abs, line, kind) =
      resolve_qn_source(&c.qn, SymbolKind::Callable, calls, root, &mut parse_cache);

    let (omitted, unavailable) = push_target_entry(
      c.qn.as_str(),
      file_abs,
      line,
      kind,
      body,
      sig,
      budget_tokens,
      &mut used,
      &mut entries,
    );
    target_omitted |= omitted;
    body_unavailable |= unavailable;

    let direct_callees = traverse::callees_one_hop(calls, &c.qn);
    for e in &direct_callees {
      if used >= budget_tokens {
        truncated = true;
        break;
      }
      if matches!(e.confidence, Confidence::Ambiguous) {
        continue;
      }
      let CallTarget::Resolved(callee_qn) = &e.target else {
        continue;
      };
      if !seen_qns.insert(callee_qn.as_str().to_string()) {
        continue;
      }
      let (body, sig, file_str, line, kind) = resolve_qn_source(
        callee_qn,
        SymbolKind::Callable,
        calls,
        root,
        &mut parse_cache,
      );
      let had_body = body.is_some();
      if let Some(b) = body {
        let tok = estimate_tokens(b.len());
        if tok <= budget_tokens.saturating_sub(used) {
          used += tok;
          entries.push(ContextEntry {
            label: "direct dependency (body)".into(),
            qn: callee_qn.as_str().to_string(),
            file: file_str,
            line,
            kind: Some(kind),
            body: Some(b),
            signature: sig,
            tokens: tok,
          });
          continue;
        }
      }
      let Some(ref sig_text) = sig else {
        // A body existed but exceeded the budget and there is no
        // signature to degrade to — that's truncation, not a
        // resolution failure.
        truncated |= had_body;
        continue;
      };
      let sig_tok = estimate_tokens(sig_text.len());
      if sig_tok <= budget_tokens.saturating_sub(used) {
        used += sig_tok;
        entries.push(ContextEntry {
          label: "direct dependency (signature only)".into(),
          qn: callee_qn.as_str().to_string(),
          file: file_str,
          line,
          kind: Some(kind),
          body: None,
          signature: sig,
          tokens: sig_tok,
        });
      } else {
        truncated = true;
        continue;
      }
    }

    let (callers, is_cut) = callers_within(calls, &c.qn, 1, 50, &seen_qns);
    truncated |= is_cut;
    for h in &callers {
      if used >= budget_tokens {
        truncated = true;
        break;
      }
      if !seen_qns.insert(h.edge.source.as_str().to_string()) {
        continue;
      }
      let Some((sig, decl_file, decl_line, kind)) =
        caller_of(calls, &h.edge, root, &mut parse_cache)
      else {
        continue;
      };
      let sig_tok = estimate_tokens(sig.len());
      if sig_tok <= budget_tokens.saturating_sub(used) {
        used += sig_tok;
        entries.push(ContextEntry {
          label: "direct dependent (signature)".into(),
          qn: h.edge.source.as_str().to_string(),
          file: decl_file,
          line: decl_line,
          kind,
          body: None,
          signature: Some(sig),
          tokens: sig_tok,
        });
      } else {
        truncated = true;
        continue;
      }
    }

    let trans_callees = traverse::callees(calls, &c.qn, 2);
    for h in &trans_callees {
      if used >= budget_tokens {
        truncated = true;
        break;
      }
      if matches!(h.edge.confidence, Confidence::Ambiguous) || h.depth < 2 {
        continue;
      }
      let CallTarget::Resolved(qn) = &h.edge.target else {
        continue;
      };
      if !seen_qns.insert(qn.as_str().to_string()) {
        continue;
      }
      let Some(sig) = signature_from_meta(calls, qn, root, &mut parse_cache) else {
        continue;
      };
      let sig_tok = estimate_tokens(sig.len());
      if sig_tok <= budget_tokens.saturating_sub(used) {
        used += sig_tok;
        // A callee can be a type, which the call builds.
        let callable = calls.callable_meta.get(qn);
        let meta = callable.map(|m| (&m.file, m.line, &m.kind));
        let meta = meta.or_else(|| calls.types.get(qn).map(|m| (&m.file, m.line, &m.kind)));
        let (decl_file, decl_line) = meta
          .map(|(file, line, _)| (file.display().to_string(), line))
          .unwrap_or_else(|| (h.edge.file.display().to_string(), h.edge.line));
        entries.push(ContextEntry {
          label: "transitive dependency (signature)".into(),
          qn: qn.as_str().to_string(),
          file: decl_file,
          line: decl_line,
          kind: meta.map(|(_, _, kind)| kind.clone()),
          body: None,
          signature: Some(sig),
          tokens: sig_tok,
        });
      } else {
        truncated = true;
        continue;
      }
    }

    let (callers, is_cut) = callers_within(calls, &c.qn, 2, 50, &seen_qns);
    truncated |= is_cut;
    for h in &callers {
      if used >= budget_tokens {
        truncated = true;
        break;
      }
      if h.depth < 2 {
        continue;
      }
      if !seen_qns.insert(h.edge.source.as_str().to_string()) {
        continue;
      }
      let Some((sig, decl_file, decl_line, kind)) =
        caller_of(calls, &h.edge, root, &mut parse_cache)
      else {
        continue;
      };
      let sig_tok = estimate_tokens(sig.len());
      if sig_tok <= budget_tokens.saturating_sub(used) {
        used += sig_tok;
        entries.push(ContextEntry {
          label: "transitive dependent (signature)".into(),
          qn: h.edge.source.as_str().to_string(),
          file: decl_file,
          line: decl_line,
          kind,
          body: None,
          signature: Some(sig),
          tokens: sig_tok,
        });
      } else {
        truncated = true;
        continue;
      }
    }
  } else {
    // Type target: show the type definition, its implementors, the functions
    // that build it, and callers of its methods / constructors.
    let (body_text, sig_text, file_rel, line, _) =
      resolve_qn_source(&c.qn, SymbolKind::Type, calls, root, &mut parse_cache);
    // resolve_qn_source falls back to "function" when metadata is absent;
    // a type target wants "type" (mirrors the implementor handling below).
    let kind = calls
      .types
      .get(&c.qn)
      .map(|m| m.kind.clone())
      .unwrap_or_else(|| "type".into());

    let (omitted, unavailable) = push_target_entry(
      c.qn.as_str(),
      file_rel,
      line,
      kind,
      body_text,
      sig_text,
      budget_tokens,
      &mut used,
      &mut entries,
    );
    target_omitted |= omitted;
    body_unavailable |= unavailable;

    // Implementors of this type (the "who implements it" dimension).
    if let Some(impls) = calls.implementors_of(&c.qn) {
      for impl_qn in impls {
        if used >= budget_tokens {
          truncated = true;
          break;
        }
        if !seen_qns.insert(impl_qn.as_str().to_string()) {
          continue;
        }
        let (impl_body, impl_sig, impl_file, impl_line, _) =
          resolve_qn_source(impl_qn, SymbolKind::Type, calls, root, &mut parse_cache);
        let impl_kind = calls
          .types
          .get(impl_qn)
          .map(|m| m.kind.clone())
          .unwrap_or_else(|| "type".into());
        // resolve_qn_source already returns a repo-relative path.
        let rel_file = impl_file;
        let had_body = impl_body.is_some();
        if let Some(b) = impl_body {
          let tok = estimate_tokens(b.len());
          if tok <= budget_tokens.saturating_sub(used) {
            used += tok;
            entries.push(ContextEntry {
              label: "implementor (body)".into(),
              qn: impl_qn.as_str().to_string(),
              file: rel_file,
              line: impl_line,
              kind: Some(impl_kind),
              body: Some(b),
              signature: impl_sig,
              tokens: tok,
            });
            continue;
          }
        }
        let Some(ref sig) = impl_sig else {
          truncated |= had_body;
          continue;
        };
        let sig_tok = estimate_tokens(sig.len());
        if sig_tok <= budget_tokens.saturating_sub(used) {
          used += sig_tok;
          entries.push(ContextEntry {
            label: "implementor (signature)".into(),
            qn: impl_qn.as_str().to_string(),
            file: rel_file,
            line: impl_line,
            kind: Some(impl_kind),
            body: None,
            signature: Some(sig.clone()),
            tokens: sig_tok,
          });
        } else {
          truncated = true;
          continue;
        }
      }
    }

    // Methods of this type: any callable whose QN is prefixed with
    // `<type_qn>::`. Shown as dependencies (the type is composed of
    // its methods).
    let method_qns: Vec<_> = crate::calls::cli_helpers::methods_of(calls, &c.qn, true)
      .into_iter()
      .filter(|q| calls.callable_meta.contains_key(q))
      .collect();
    for method_qn in &method_qns {
      if used >= budget_tokens {
        truncated = true;
        break;
      }
      if !seen_qns.insert(method_qn.as_str().to_string()) {
        continue;
      }
      let (body, sig, meth_file, meth_line, meth_kind) = resolve_qn_source(
        method_qn,
        SymbolKind::Callable,
        calls,
        root,
        &mut parse_cache,
      );
      let had_body = body.is_some();
      let rel_file = meth_file;
      if let Some(b) = body {
        let tok = estimate_tokens(b.len());
        if tok <= budget_tokens.saturating_sub(used) {
          used += tok;
          entries.push(ContextEntry {
            label: "method (body)".into(),
            qn: method_qn.as_str().to_string(),
            file: rel_file,
            line: meth_line,
            kind: Some(meth_kind),
            body: Some(b),
            signature: sig,
            tokens: tok,
          });
          continue;
        }
      }
      let Some(ref sig) = sig else {
        truncated |= had_body;
        continue;
      };
      let sig_tok = estimate_tokens(sig.len());
      if sig_tok <= budget_tokens.saturating_sub(used) {
        used += sig_tok;
        entries.push(ContextEntry {
          label: "method (signature)".into(),
          qn: method_qn.as_str().to_string(),
          file: rel_file,
          line: meth_line,
          kind: Some(meth_kind),
          body: None,
          signature: Some(sig.clone()),
          tokens: sig_tok,
        });
      } else {
        truncated = true;
        continue;
      }
    }

    // The functions that build the type and the callers of each method:
    // its direct dependents. A construction targets the type's own qn, unless
    // that is a function's too.
    let built = (!is_function(calls, &c.qn)).then_some((&c.qn, 50));
    let methods = method_qns.iter().map(|qn| (qn, 20));
    for (called, most) in built.into_iter().chain(methods) {
      if used >= budget_tokens {
        truncated = true;
        break;
      }
      let (callers, is_cut) = callers_within(calls, called, 1, most, &seen_qns);
      truncated |= is_cut;
      for h in &callers {
        if !seen_qns.insert(h.edge.source.as_str().to_string()) {
          continue;
        }
        let Some((sig, decl_file, decl_line, kind)) =
          caller_of(calls, &h.edge, root, &mut parse_cache)
        else {
          continue;
        };
        let sig_tok = estimate_tokens(sig.len());
        if sig_tok <= budget_tokens.saturating_sub(used) {
          used += sig_tok;
          entries.push(ContextEntry {
            label: "dependent (signature)".into(),
            qn: h.edge.source.as_str().to_string(),
            file: decl_file,
            line: decl_line,
            kind,
            body: None,
            signature: Some(sig),
            tokens: sig_tok,
          });
        } else {
          truncated = true;
          continue;
        }
      }
    }
  }

  ContextReport {
    symbol: c.qn.as_str().to_string(),
    budget: budget_tokens,
    used,
    entries,
    truncated,
    target_omitted,
    body_unavailable,
  }
}

/// File/line/kind for a qn — callable table first, then the type table
/// (the implementor loop in `build_context` passes type qns straight from
/// `calls.implementors`), then the qn's own path component. The declaration
/// line feeds the ±1-line disambiguation in both source lookups below.
///
/// Joins against the freshly-resolved `root`, not `calls.root`: the latter
/// is an absolute path deserialised from graph.bin and goes stale when the
/// repository directory is moved or renamed.
/// Where `qn` is declared, as the kind of declaration `want` names. A
/// function and a type can share a qn (Kotlin's `fun Job()` beside
/// `interface Job`), and then each side must read its own declaration, not
/// whichever the lookup tries first (#192).
fn meta_location(
  calls: &CallGraph,
  qn: &crate::calls::graph::Qn,
  root: &Path,
  want: SymbolKind,
) -> (PathBuf, u32, String) {
  let callable = || {
    calls
      .callable_meta
      .get(qn)
      .map(|m| (root.join(&m.file), m.line, m.kind.clone()))
  };
  let typed = || {
    calls
      .types
      .get(qn)
      .map(|t| (root.join(&t.file), t.line, t.kind.clone()))
  };
  let found = match want {
    SymbolKind::Callable => callable().or_else(typed),
    SymbolKind::Type => typed().or_else(callable),
  };
  found.unwrap_or_else(|| (root.join(qn.file()), 0, "function".to_string()))
}

fn resolve_qn_source(
  qn: &crate::calls::graph::Qn,
  want: SymbolKind,
  calls: &CallGraph,
  root: &Path,
  cache: &mut ParsedFileCache,
) -> (Option<String>, Option<String>, String, u32, String) {
  let (file_abs, line, kind) = meta_location(calls, qn, root, want);
  let rel = crate::project_root::relative_posix(&file_abs, root)
    .unwrap_or_else(|| file_abs.display().to_string());
  let name = qn.name();

  if let Some(pr) = parse_file_cached(&file_abs, cache) {
    if let Some(m) = nearest(crate::core::find_symbols(pr, name), line) {
      return (
        Some(m.source.trim_end().to_string()),
        Some(first_line(&m.source).to_string()),
        rel,
        m.start_line as u32,
        kind,
      );
    }
  }
  (None, None, rel, line, kind)
}

/// The calls that reach `qn` in up to `depth` steps, `most` at the most, and whether
/// there are more. Ambiguous ones do not count, nor those of what is `shown` already.
fn callers_within(
  calls: &CallGraph,
  qn: &Qn,
  depth: usize,
  most: usize,
  shown: &std::collections::HashSet<String>,
) -> (Vec<traverse::CallHit>, bool) {
  // One that calls it on a line that is less sure too has two rows.
  let rows = 2 * (most + 1);
  let mut callers = traverse::callers(calls, qn, depth, rows, |e| {
    !matches!(e.confidence, Confidence::Ambiguous) && !shown.contains(e.source.as_str())
  });
  let mut listed = std::collections::HashSet::new();
  callers.retain(|h| listed.insert(h.edge.source.clone()));
  let is_cut = callers.len() > most;
  callers.truncate(most);
  (callers, is_cut)
}

/// What shows the caller of `edge`: its signature, and the file, the line and the kind of
/// its declaration. A file that calls at its top has the line of the call (#345).
fn caller_of(
  calls: &CallGraph,
  edge: &crate::calls::graph::CallEdge,
  root: &Path,
  cache: &mut ParsedFileCache,
) -> Option<(String, String, u32, Option<String>)> {
  let meta = calls.callable_meta.get(&edge.source);
  let at_call = || (edge.file.display().to_string(), edge.line);
  let kind = meta.map(|m| m.kind.clone());
  if edge.source.name() == crate::calls::build::TOP_LEVEL {
    let parsed = parse_file_cached(&root.join(&edge.file), cache).as_ref()?;
    let text = String::from_utf8_lossy(&parsed.source);
    let line = text.lines().nth(edge.line.checked_sub(1)? as usize)?;
    let (file, at) = at_call();
    return Some((line.trim().to_string(), file, at, kind));
  }
  let signature = signature_from_meta(calls, &edge.source, root, cache)?;
  let (file, line) = meta.map_or_else(at_call, |m| (m.file.display().to_string(), m.line));
  Some((signature, file, line, kind))
}

fn signature_from_meta(
  calls: &CallGraph,
  qn: &crate::calls::graph::Qn,
  root: &Path,
  cache: &mut ParsedFileCache,
) -> Option<String> {
  let (file_abs, line, _) = meta_location(calls, qn, root, SymbolKind::Callable);
  let name = qn.name();
  let pr = match parse_file_cached(&file_abs, cache) {
    Some(p) => p,
    None => return None,
  };
  nearest(crate::core::find_symbols(pr, name), line).map(|m| first_line(&m.source).to_string())
}

/// Of the declarations that share a name, the one at the graph's `line`, or the
/// nearest to it. No prototype is in the graph.
fn nearest(matches: Vec<crate::core::SymbolMatch>, line: u32) -> Option<crate::core::SymbolMatch> {
  matches
    .into_iter()
    .filter(|m| !m.is_prototype)
    .min_by_key(|m| m.start_line.abs_diff(line as usize))
}

fn first_line(s: &str) -> &str {
  s.lines().next().unwrap_or(s)
}

fn render_text(report: &ContextReport) -> String {
  let mut out = String::new();
  out.push_str(&format!(
    "{} {} (budget: {}, used: {})\n",
    "context for".bold(),
    report.symbol.yellow(),
    format!("{} tokens", report.budget).truecolor(150, 150, 150),
    format!("{} tokens", report.used).green().bold(),
  ));
  if report.target_omitted {
    out.push_str(&format!(
      "{}\n",
      "# note: target body omitted to fit budget (show only signature)".dimmed()
    ));
  }
  if report.body_unavailable {
    let target = report.entries.first();
    let note = match target.is_some_and(|t| t.kind.as_deref() == Some("module")) {
      true => "# note: the code at the top of a file has no body of its own; read the file",
      false => "# note: target body could not be resolved (parse failure or unsupported language)",
    };
    out.push_str(&format!("{}\n", note.dimmed()));
  }
  if report.truncated {
    out.push_str(&format!(
      "{}\n",
      "# warning: some context was left out: the budget or a limit on callers was reached".dimmed()
    ));
  }
  let mut last_label = String::new();
  for e in &report.entries {
    if e.label != last_label {
      out.push_str(&format!("\n  {}:\n", e.label.bold().underline()));
      last_label = e.label.clone();
    }
    out.push_str(&format!(
      "    {} {} ({}:{}, ~{} tokens)\n",
      e.kind.as_deref().unwrap_or("symbol").dimmed(),
      e.qn.split("::").last().unwrap_or(&e.qn).yellow(),
      e.file.cyan(),
      e.line.to_string().truecolor(150, 150, 150),
      e.tokens,
    ));
    if let Some(body) = &e.body {
      for line in body.lines() {
        out.push_str(&format!("      {}\n", line));
      }
    } else if let Some(sig) = &e.signature {
      out.push_str(&format!("      {}\n", sig.truecolor(180, 180, 180)));
    }
  }
  out
}

pub mod mcp {
  use super::*;
  use serde_json::Value;

  pub fn run_context(args: Value) -> crate::mcp::tools::CallResult {
    #[derive(serde::Deserialize)]
    struct Args {
      target: String,
      #[serde(default = "crate::defaults::root")]
      path: PathBuf,
      #[serde(default = "crate::defaults::budget")]
      budget: usize,
      /// Text by default (MCP convention); `true` returns
      /// `ast-bro.context.v1` JSON.
      #[serde(default)]
      json: bool,
      /// `--kind`: report only matches of this kind.
      #[serde(default)]
      kind: Option<TargetKind>,
    }

    let a: Args = match serde_json::from_value(args) {
      Ok(v) => v,
      Err(e) => return crate::mcp::tools::CallResult::Error(format!("bad args: {e}")),
    };
    let root = match crate::mcp::tools::root_for(&a.path) {
      Ok(r) => r,
      Err(e) => return crate::mcp::tools::CallResult::Error(e),
    };
    let graph = match graph_cache::ensure_with_calls(&root, false) {
      Ok(g) => g,
      Err(e) => return crate::mcp::tools::CallResult::Error(format!("# error: {}", e)),
    };
    let calls = match &graph.calls {
      Some(c) => c,
      None => return crate::mcp::tools::CallResult::Error("# error: call graph is empty".into()),
    };
    let candidates = resolve_target_full(calls, &a.target);
    if candidates.is_empty() {
      let near = crate::calls::cli_helpers::near_misses(calls, &a.target, true, |t| {
        a.kind.is_none_or(|k| kind_of(calls, t) == k)
      });
      return crate::mcp::tools::CallResult::Error(crate::calls::mcp::no_symbol(&a.target, &near));
    }
    let candidates = select(calls, candidates, a.kind);
    if let (true, Some(kind)) = (candidates.is_empty(), a.kind) {
      return crate::mcp::tools::CallResult::Error(format!(
        "# note: {}; drop kind, or pass kind: \"{}\".",
        kind_not_found(&a.target, kind),
        kind.other().as_str()
      ));
    }
    let opts = ContextOptions {
      budget: a.budget,
      json: true,
      pretty: true,
      kind: a.kind,
    };
    let defs = definitions(calls, &candidates);
    let report = build_context(&candidates[0], calls, &root, &opts);
    // MCP has one channel, so the note the CLI puts on stderr rides the
    // response: prepended to text, as `candidates` in JSON.
    let body = if a.json {
      serde_json::to_string_pretty(&context_doc(&report, &defs)).unwrap_or_default()
    } else {
      match ambiguity_note(&a.target, &defs, &|k| format!("kind: \"{}\"", k.as_str())) {
        Some(note) => format!("{note}\n{}", render_text(&report)),
        None => render_text(&report),
      }
    };
    crate::mcp::tools::CallResult::Text(body)
  }
}
