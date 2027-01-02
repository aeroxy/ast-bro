//! Text + JSON renderers for `callers` and `callees`.
//!
//! Colour palette mirrors `src/core.rs` and `src/surface/render.rs`:
//!   - file paths   → cyan + bold
//!   - line numbers → dimmed grey (truecolor 150,150,150 — same as `lines_suffix`)
//!   - symbol qns   → yellow (terminal name) on a dimmed scope prefix
//!   - confidence   → green=Exact, yellow=Inferred, red=Ambiguous
//!   - external/unresolved tags → cyan/red
//!   - `colored` honours `NO_COLOR=1` automatically so the e2e tests stay
//!   - whitespace-stable.

use crate::calls::graph::{CallEdge, CallGraph, CallTarget, Confidence, Qn};
use crate::calls::traverse::CallHit;
use crate::core::{JSON_SCHEMA_CALLEES, JSON_SCHEMA_CALLERS};
use crate::deps::DepGraph;
use colored::Colorize;
use serde::Serialize;
use serde_json::json;

/// Truncation facts for a rendered list (issue #32): `total` is the true
/// pre-`--limit` count, `frontier_truncated` says the depth cap stopped
/// the walk while edges remained.
pub struct Truncation {
  pub total: usize,
  pub frontier_truncated: bool,
}

impl Truncation {
  /// `" (showing N; raise --limit to see the rest)"` when the display
  /// was cut, empty otherwise.
  fn header_suffix(&self, shown: usize) -> String {
    section_suffix(self.total, shown)
  }
}

/// The one wording for "`--depth` cut this walk short" across every
/// call-graph command — `callers`, `callees`, and `impact`'s transitive
/// section, on both the CLI (stderr) and MCP (response text).
///
/// `None` at depth 1: "the callers have callers" is the norm there rather
/// than a qualification, and a note that fires on most queries trains the
/// reader to skip it. JSON carries `frontier_truncated` at every depth, so
/// nothing is lost — only the line that would have been noise.
pub fn frontier_note(depth: usize, frontier_truncated: bool) -> Option<String> {
  (frontier_truncated && depth > 1).then(|| {
    format!(
      "# note: --depth {} reached with unexplored edges beyond it; raise --depth to walk further",
      depth
    )
  })
}

/// Shared "(showing N; …)" suffix for any section whose display count fell
/// short of its true total.
fn section_suffix(total: usize, shown: usize) -> String {
  if total > shown {
    format!(" (showing {}; raise --limit to see the rest)", shown)
  } else {
    String::new()
  }
}

/// One matched definition's share of a `callers` / `callees` answer: the
/// definition, its rows after `--limit`, and how many it had before. A name
/// several functions share is answered one section per definition, so no
/// row is filed under a function it does not belong to (#192).
pub struct DefinitionRows<T> {
  pub qn: Qn,
  /// The match stands for a type (`cli_helpers::stands_for_type`): it and
  /// that type's own section are one definition, so a plain class is not
  /// counted twice.
  pub of_type: bool,
  pub total: usize,
  pub rows: Vec<T>,
}

/// The distinct definitions an answer covers, in section order, each with
/// its kind and its rows across sections: a callable group that stands for a
/// type joins that type's entry, a real function sharing a type's qn (PHP)
/// gets its own.
fn distinct_definitions<'a>(
  callables: impl Iterator<Item = (&'a Qn, bool, usize)>,
  types: impl Iterator<Item = (&'a Qn, usize)>,
) -> Vec<(&'a Qn, &'static str, usize)> {
  let mut out: Vec<(&'a Qn, &'static str, usize)> = Vec::new();
  let all = callables
    .map(|(qn, of_type, total)| (qn, if of_type { "type" } else { "callable" }, total))
    .chain(types.map(|(qn, total)| (qn, "type", total)));
  for (qn, kind, total) in all {
    match out.iter_mut().find(|(q, k, _)| *q == qn && *k == kind) {
      Some(entry) => entry.2 += total,
      None => out.push((qn, kind, total)),
    }
  }
  out
}

fn callers_definitions<'a>(
  groups: &'a [DefinitionRows<CallHit>],
  type_groups: &'a [crate::calls::cli::TypeCallersGroup],
) -> Vec<(&'a Qn, &'static str, usize)> {
  distinct_definitions(
    groups.iter().map(|g| (&g.qn, g.of_type, g.total)),
    type_groups.iter().map(|g| {
      (
        &g.target_qn,
        g.implementations_total + g.constructions_total,
      )
    }),
  )
}

fn callees_definitions<'a>(
  groups: &'a [DefinitionRows<CallEdge>],
  type_groups: &'a [crate::calls::cli::TypeCalleesGroup],
) -> Vec<(&'a Qn, &'static str, usize)> {
  distinct_definitions(
    groups.iter().map(|g| (&g.qn, g.of_type, g.total)),
    type_groups
      .iter()
      .map(|g| (&g.target_qn, g.ancestors_total)),
  )
}

/// `" across N definitions"` on the header of an answer that covers more
/// than one matched symbol, so it says up front that the name is shared.
fn definitions_suffix(definitions: usize) -> String {
  if definitions > 1 {
    format!(" across {} definitions", definitions)
  } else {
    String::new()
  }
}

/// `## 2 caller(s) of src/json.rs::parse:`, opening one definition's
/// section, with its own true total and truncation suffix.
fn definition_header(label: &str, qn: &Qn, total: usize, shown: usize) -> String {
  format!(
    "{} {} {}(s) of {}{}:\n",
    "##".dimmed(),
    total.to_string().bold(),
    label,
    colorize_qn(qn),
    section_suffix(total, shown).dimmed(),
  )
}

/// How a type section names its type: by its bare name in an answer about
/// one symbol, as it always has, and by its qn in one about several, where
/// two types can share a name.
fn type_name(qn: &Qn, several: bool) -> &str {
  if several {
    qn.as_str()
  } else {
    qn.name()
  }
}

/// The `definitions` array of an answer that covers more than one matched
/// symbol: each with its kind and true row count, in the order the text
/// prints their sections. A function and a type can share a qn (PHP
/// `function Foo` beside `class Foo`), so `kind` tells them apart.
fn definitions_json(defs: &[(&Qn, &'static str, usize)]) -> serde_json::Value {
  defs
    .iter()
    .map(|(qn, kind, total)| json!({"qn": qn.as_str(), "kind": kind, "total": total}))
    .collect::<Vec<_>>()
    .into()
}

/// Everything the "unresolved call sites" section needs to describe itself
/// honestly (issue #31, PR #38 review): the rows to show, the true total
/// behind them, how many were dropped by `--hide-ambiguous`, and how many
/// project symbols declare the target's terminal name — the last being what
/// decides whether a list of these sites is evidence about *this* symbol or
/// about every symbol sharing its name.
pub struct Unattributed<'a> {
  pub edges: &'a [CallEdge],
  /// True total behind `edges` *after* the `--hide-ambiguous` filter, so
  /// `total == 0` means "no section to render" and the sample suffix
  /// counts what the cap trimmed rather than what the filter removed.
  /// Under `--hide-ambiguous` every site is hidden, so this is 0 and
  /// `hidden` carries the count.
  pub total: usize,
  /// Sites dropped by `--hide-ambiguous` — reported separately (stderr
  /// note, `unattributed_hidden` in JSON) so hiding them never reads as
  /// their not existing.
  pub hidden: usize,
  pub declarers: usize,
}

impl Unattributed<'_> {
  /// Does the target's terminal name still say something about *this*
  /// symbol? A name a handful of symbols declare does: the sites are worth
  /// triaging, and the ones that aren't callers are cheap to dismiss.
  /// A name many symbols declare does not — the list is then evidence
  /// about all of them and, worse, reads as this symbol's rename cost.
  /// Measured against the review's numbers: `registry` (2 declarers, 5
  /// sites, all real) and `getOid` (3, 112) stay listed, `new` in this repo
  /// (9, 1020 — every `Vec::new()` in the tree) and `close` in pgjdbc
  /// (39, 1124) collapse to a one-line count.
  fn discriminating(&self) -> bool {
    self.declarers <= MAX_DECLARERS_TO_LIST
  }
}

/// See `Unattributed::discriminating`.
pub const MAX_DECLARERS_TO_LIST: usize = 3;

/// Owned result of the unattributed-callers policy: collect → optional
/// caller-supplied filter → `--hide-ambiguous` clearing → declarer count →
/// sample cap. One implementation shared by the CLI and MCP surfaces so the
/// policy cannot drift between them; each surface only decides how to
/// *deliver* the hidden count (stderr note vs. response prefix) and what
/// per-surface filter to apply (the CLI's `--tests`/`--exclude-tests`).
pub struct UnattributedFacts {
  pub edges: Vec<CallEdge>,
  pub total: usize,
  pub hidden: usize,
  pub declarers: usize,
}

impl UnattributedFacts {
  pub fn collect(
    calls: &CallGraph,
    deps: &DepGraph,
    qns: &[Qn],
    include_ambiguous: bool,
    limit: usize,
    keep: &dyn Fn(&CallEdge) -> bool,
  ) -> Self {
    use crate::calls::traverse;
    let mut edges = traverse::unattributed_callers(calls, deps, qns);
    edges.retain(|e| keep(e));
    let mut hidden = 0usize;
    if !include_ambiguous && !edges.is_empty() {
      hidden = edges.len();
      edges.clear();
    }
    let total = edges.len();
    let declarers = traverse::name_declarers(calls, qns);
    // The section carries its own cap rather than inheriting the
    // resolved list's leftover budget: the worse the resolver did, the
    // *larger* the leftover, so `--limit` would hand the least
    // trustworthy rows the most screen. `--limit` can still shrink the
    // sample, never grow it — and a bare name many symbols declare buys
    // a one-line count, not rows of another symbol's call sites.
    let sample = if declarers > MAX_DECLARERS_TO_LIST {
      0
    } else {
      crate::calls::cli::UNATTRIBUTED_SAMPLE.min(limit)
    };
    if edges.len() > sample {
      edges.truncate(sample);
    }
    Self {
      edges,
      total,
      hidden,
      declarers,
    }
  }

  /// The renderer-facing borrow of these facts.
  pub fn view(&self) -> Unattributed<'_> {
    Unattributed {
      edges: &self.edges,
      total: self.total,
      hidden: self.hidden,
      declarers: self.declarers,
    }
  }

  /// The hidden-count wording both surfaces must deliver when non-zero —
  /// only the flag spelling differs per surface.
  pub fn hidden_note(&self, target: &str, flag: &str) -> Option<String> {
    (self.hidden > 0).then(|| {
            format!(
                "# note: {} unresolved call site(s) naming '{}' hidden ({}); they may be additional callers",
                self.hidden, target, flag
            )
        })
  }
}

/// Call sites the resolver could not attribute (bare/ambiguous edges naming
/// the target). Rendered below the resolved hits so a caller count is never
/// silently low (issue #31), with its own display cap independent of
/// `--limit` so a badly-resolved target does not earn more screen than a
/// well-resolved one.
fn unattributed_section(target: &str, u: &Unattributed<'_>) -> String {
  let mut out = String::new();
  if u.total == 0 {
    return out;
  }
  if !u.discriminating() {
    // No list: with N declarers these sites are evidence about all N.
    // The reason travels with the count so the number can't be quoted
    // as this symbol's rename cost.
    out.push_str(&format!(
            "\n{} {} unresolved call site(s) name '{}' — receiver type unknown, and '{}' is declared by {} symbols in this project, so these sites are evidence about all of them, not this one (not listed)\n",
            "##".dimmed(),
            u.total.to_string().bold(),
            target.yellow(),
            terminal_name(target),
            u.declarers,
        ));
    return out;
  }
  let suffix = sample_suffix(u.total, u.edges.len());
  out.push_str(&format!(
        "\n{} {} unresolved call site(s) naming '{}' (receiver not resolvable; possible additional callers){}:\n",
        "##".dimmed(),
        u.total.to_string().bold(),
        target.yellow(),
        suffix.dimmed(),
    ));
  for e in u.edges {
    // The receiver as written is the one triage signal available with no
    // type inference: `os.close()` and `connection.close()` are the same
    // edge to the resolver and obviously different to a reader.
    let recv = e
      .receiver
      .as_deref()
      .map(|r| format!(" {}", format!("recv={}", r).dimmed()))
      .unwrap_or_default();
    out.push_str(&format!(
      "{}{} {} {}{}  {}\n",
      colorize_file(&file_str(&e.file)),
      colorize_line(e.line),
      "in".dimmed(),
      colorize_qn(&e.source),
      recv,
      colorize_confidence(e.confidence),
    ));
  }
  out
}

/// Suffix for the unattributed sample, whose cap is deliberately *not*
/// `--limit`: raising `--limit` widens the resolved list, not this sample,
/// so the text must not promise otherwise.
fn sample_suffix(total: usize, shown: usize) -> String {
  if total > shown {
    format!(" (showing the {} narrowest)", shown)
  } else {
    String::new()
  }
}

/// Last segment of a user-supplied target (`Type.method` → `method`), for
/// messages that talk about the name rather than the symbol.
fn terminal_name(target: &str) -> &str {
  target.rsplit(['.', ':']).next().unwrap_or(target)
}

/// `callers` text: the call-edge hits, then type groups (implementations
/// and constructions) for a type target, then the unresolved call sites.
/// When the target matched more than one symbol the hits come one section
/// per callable definition (#192); a target that matched one prints no
/// section header for its hits.
pub fn render_callers_text(
  target: &str,
  groups: &[DefinitionRows<CallHit>],
  type_groups: &[crate::calls::cli::TypeCallersGroup],
  unattributed: &Unattributed<'_>,
  trunc: &Truncation,
) -> String {
  let mut out = String::new();
  // `trunc.total` is the combined true total (callable hits + type
  // groups, pre-truncation) computed by the caller; compare it against
  // the combined shown count so a capped section can never read as
  // complete just because another section inflated `shown`.
  let shown = groups.iter().map(|g| g.rows.len()).sum::<usize>()
    + type_groups
      .iter()
      .map(|g| g.implementations.len() + g.constructions.len())
      .sum::<usize>();
  let definitions = callers_definitions(groups, type_groups).len();
  out.push_str(&header_line_suffixed(
    "caller",
    trunc.total,
    target,
    &format!(
      "{}{}",
      definitions_suffix(definitions),
      trunc.header_suffix(shown)
    ),
  ));

  let mut sections = 0;
  for g in groups {
    if definitions > 1 {
      // A match standing for a type with nothing of its own to list is
      // shown by that type's section; without one it keeps its own, so the
      // header never counts a definition the answer does not name.
      if g.of_type && g.total == 0 && type_groups.iter().any(|t| t.target_qn == g.qn) {
        continue;
      }
      if sections > 0 {
        out.push('\n');
      }
      sections += 1;
      out.push_str(&definition_header("caller", &g.qn, g.total, g.rows.len()));
    }
    for h in &g.rows {
      out.push_str(&format_caller_line(h));
      out.push('\n');
    }
  }

  for g in type_groups {
    // A type the header counts among several definitions shows up even
    // with nothing to list, as a function with no callers does.
    if definitions > 1 && g.implementations_total == 0 && g.constructions_total == 0 {
      out.push_str(&format!(
        "\n{} {} {} has no implementations or constructions.\n",
        "##".dimmed(),
        g.kind.dimmed(),
        g.target_qn.as_str().yellow(),
      ));
      continue;
    }
    // Headers carry the section's true total; a `--limit`-trimmed
    // section says so instead of passing its shortened list off as
    // complete (the header renders even when trimmed to zero rows).
    if g.implementations_total > 0 {
      let suffix = section_suffix(g.implementations_total, g.implementations.len());
      out.push_str(&format!(
        "\n{} {} {} of {}{}:\n",
        "##".dimmed(),
        g.implementations_total.to_string().bold(),
        "implementation(s)",
        format!("{} {}", g.kind, type_name(&g.target_qn, definitions > 1)).yellow(),
        suffix.dimmed(),
      ));
      for i in &g.implementations {
        out.push_str(&format!(
          "{}{} {} {}\n",
          colorize_file(&file_str(&i.file)),
          colorize_line(i.line),
          i.kind.dimmed(),
          i.qn.name().yellow(),
        ));
      }
    }
    if g.constructions_total > 0 {
      let suffix = section_suffix(g.constructions_total, g.constructions.len());
      out.push_str(&format!(
        "\n{} {} {} of {}{}:\n",
        "##".dimmed(),
        g.constructions_total.to_string().bold(),
        "construction(s)",
        format!("{} {}", g.kind, type_name(&g.target_qn, definitions > 1)).yellow(),
        suffix.dimmed(),
      ));
      for e in &g.constructions {
        out.push_str(&format!(
          "{}{} {} {}  {}\n",
          colorize_file(&file_str(&e.file)),
          colorize_line(e.line),
          "in".dimmed(),
          colorize_qn(&e.source),
          colorize_confidence(e.confidence),
        ));
      }
    }
  }
  out.push_str(&unattributed_section(target, unattributed));
  out
}

/// `callees` text. A target that matched one symbol keeps the one header
/// naming that symbol; one that matched several is answered under the name
/// as typed, one section per callable definition, so a callee is never filed
/// under a function that does not call it (#192). A type target lists its
/// ancestors below.
pub fn render_callees_text(
  target: &str,
  groups: &[DefinitionRows<CallEdge>],
  type_groups: &[crate::calls::cli::TypeCalleesGroup],
  total: usize,
  include_external: bool,
) -> String {
  let mut out = String::new();
  // The `include_external` filter is a safeguard for a caller that hands
  // over an unfiltered list; both surfaces apply it before counting so
  // `total`, the header and the stderr note all describe one population.
  let kept: Vec<Vec<&CallEdge>> = groups
    .iter()
    .map(|g| {
      g.rows
        .iter()
        .filter(|e| include_external || matches!(e.target, CallTarget::Resolved(_)))
        .collect()
    })
    .collect();
  // True total (edges + ancestor groups, pre-`--limit`) with the truncation
  // suffix, so stdout alone says whether anything was cut — a reader who
  // never sees stderr must not read a capped list as complete (issue #32).
  let shown = kept.iter().map(Vec::len).sum::<usize>()
    + type_groups.iter().map(|g| g.ancestors.len()).sum::<usize>();
  let definitions = callees_definitions(groups, type_groups).len();
  let header_target = if definitions > 1 {
    target
  } else {
    groups
      .first()
      .map(|g| g.qn.as_str())
      .or_else(|| type_groups.first().map(|g| g.target_qn.as_str()))
      .unwrap_or(target)
  };
  // A type's callees are its ancestors, so an answer of types alone counts
  // ancestors; one with a function in it, or with what a class calls itself,
  // counts callees, its type sections saying "ancestor" in their own headers.
  let no_calls = groups.iter().all(|g| g.of_type && g.total == 0);
  let label = if !type_groups.is_empty() && no_calls {
    "ancestor"
  } else {
    "callee"
  };
  out.push_str(&header_line_suffixed(
    label,
    total,
    header_target,
    &format!(
      "{}{}",
      definitions_suffix(definitions),
      section_suffix(total, shown)
    ),
  ));

  let mut sections = 0;
  for (g, rows) in groups.iter().zip(&kept) {
    if definitions > 1 {
      // A match standing for a type with nothing of its own to list is
      // shown by that type's section; without one it keeps its own, so the
      // header never counts a definition the answer does not name.
      if g.of_type && g.total == 0 && type_groups.iter().any(|t| t.target_qn == g.qn) {
        continue;
      }
      if sections > 0 {
        out.push('\n');
      }
      sections += 1;
      out.push_str(&definition_header("callee", &g.qn, g.total, rows.len()));
    }
    for e in rows {
      out.push_str(&format!(
        "{}{} {}  {}\n",
        colorize_file(&file_str(&e.file)),
        colorize_line(e.line),
        colorize_target(&e.target),
        colorize_confidence(e.confidence),
      ));
    }
  }

  for g in type_groups {
    if g.ancestors_total == 0 && (!include_external || g.unresolved_bases.is_empty()) {
      out.push_str(&format!(
        "\n{} {} {} has no ancestors in this project.\n",
        "##".dimmed(),
        g.kind.dimmed(),
        type_name(&g.target_qn, definitions > 1).yellow(),
      ));
      continue;
    }

    out.push_str(&format!(
      "\n{} {} ancestor(s) of {}{}:\n",
      "##".dimmed(),
      g.ancestors_total.to_string().bold(),
      format!("{} {}", g.kind, type_name(&g.target_qn, definitions > 1)).yellow(),
      section_suffix(g.ancestors_total, g.ancestors.len()).dimmed(),
    ));

    for a in &g.ancestors {
      let depth_tag = if a.depth > 1 {
        format!(" depth={}", a.depth).dimmed().to_string()
      } else {
        String::new()
      };
      out.push_str(&format!(
        "\n{} {} {} ({}{}{}):\n",
        "###".dimmed(),
        a.kind.dimmed(),
        a.qn.name().yellow(),
        colorize_file(&file_str(&a.file)),
        colorize_line(a.line),
        depth_tag,
      ));
      if a.methods.is_empty() {
        out.push_str(&format!("  {}\n", "(no methods)".dimmed()));
      }
      for m in &a.methods {
        out.push_str(&format!(
          "{}{} {} {}\n",
          colorize_file(&file_str(&m.file)),
          colorize_line(m.line),
          "fn".dimmed(),
          m.qn.name().yellow(),
        ));
      }
    }

    if include_external && !g.unresolved_bases.is_empty() {
      out.push_str(&format!(
        "\n{} {} external/unresolved base(s) of {}:\n",
        "##".dimmed(),
        g.unresolved_bases.len().to_string().bold(),
        type_name(&g.target_qn, definitions > 1).yellow(),
      ));
      for b in &g.unresolved_bases {
        out.push_str(&format!("{} {}\n", "[external]".cyan(), b.dimmed()));
      }
    }
  }
  out
}

/// One row of `callers`, with every line that calls the target (#190).
fn format_caller_line(h: &CallHit) -> String {
  let e = &h.edge;
  let depth = format!("depth={}", h.depth).dimmed().to_string();
  format!(
    "{}{} {} {}  {}",
    colorize_file(&file_str(&e.file)),
    colorize_lines(&h.lines),
    depth,
    colorize_qn(&e.source),
    colorize_confidence(e.confidence),
  )
}

/// `# 113 caller(s) for 'x' (showing 3; raise --limit to see the rest):`
/// — the suffix carries truncation facts so a capped list is never
/// mistaken for a complete one (issue #32).
fn header_line_suffixed(label: &str, count: usize, target: &str, suffix: &str) -> String {
  format!(
    "{} {} {}(s) for {}{}:\n",
    "#".dimmed(),
    count.to_string().bold(),
    label,
    format!("'{}'", target).yellow(),
    suffix.dimmed(),
  )
}

fn colorize_file(p: &str) -> String {
  p.cyan().bold().to_string()
}

fn colorize_line(line: u32) -> String {
  colorize_lines(&[line])
}

fn colorize_lines(lines: &[u32]) -> String {
  format!(":{:<5}", lines_text(lines))
    .truecolor(150, 150, 150)
    .to_string()
}

/// `10, 11` of the lines 10 and 11.
pub(crate) fn lines_text(lines: &[u32]) -> String {
  let lines: Vec<String> = lines.iter().map(u32::to_string).collect();
  lines.join(", ")
}

/// The `lines` of a JSON row: none where its `line` says it all.
pub(crate) fn json_lines(h: &CallHit) -> Vec<u32> {
  match h.lines.len() {
    1 => Vec::new(),
    _ => h.lines.clone(),
  }
}

/// `path/to/file::Mod::method` → file dimmed, terminal name yellow,
/// scope segments between in default colour.
fn colorize_qn(qn: &Qn) -> String {
  let s = qn.as_str();
  if let Some(idx) = s.rfind("::") {
    let head = &s[..idx];
    let tail = &s[idx + 2..];
    format!("{}{}{}", head.dimmed(), "::".dimmed(), tail.yellow())
  } else {
    s.yellow().to_string()
  }
}

fn colorize_target(t: &CallTarget) -> String {
  match t {
    CallTarget::Resolved(qn) => colorize_qn(qn),
    CallTarget::External(s) => format!("{} {}", "[external]".cyan(), s.dimmed()),
    CallTarget::Bare(s) => format!("{} {}", "[unresolved]".red(), s.yellow()),
  }
}

fn colorize_confidence(c: Confidence) -> String {
  let label = format!("({})", c.as_str());
  match c {
    Confidence::Exact => label.green().to_string(),
    Confidence::Inferred => label.yellow().to_string(),
    Confidence::Ambiguous => label.red().dimmed().to_string(),
  }
}

fn file_str(p: &std::path::Path) -> String {
  p.to_string_lossy().into_owned()
}

#[derive(Serialize)]
struct JsonCaller<'a> {
  source: String,
  target: String,
  kind: &'static str,
  file: String,
  line: u32,
  /// Every line that calls the target, when there are several (#190).
  #[serde(skip_serializing_if = "Vec::is_empty")]
  lines: Vec<u32>,
  depth: usize,
  /// The matched definition this row belongs to, set when the target
  /// matched more than one symbol (#192).
  #[serde(skip_serializing_if = "Option::is_none")]
  definition: Option<&'a str>,
  confidence: &'static str,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  candidates: Vec<&'a Qn>,
}

/// A bare call site naming the target that the resolver could not attribute
/// to a node. `callee` is the raw name as written; `candidates` are the qns
/// pass C could not choose between (empty when none were found at all).
#[derive(Serialize)]
struct JsonUnattributed<'a> {
  source: String,
  callee: String,
  kind: &'static str,
  file: String,
  line: u32,
  confidence: &'static str,
  /// Receiver as written at the call site — the same triage signal the
  /// text rows carry, so a JSON consumer can tell `os.close()` from
  /// `connection.close()` without re-reading the source.
  #[serde(skip_serializing_if = "Option::is_none")]
  receiver: Option<&'a str>,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  candidates: Vec<&'a Qn>,
}

/// What the open call `e` can reach.
fn meant(e: &CallEdge) -> Vec<&Qn> {
  let is_meant = |qn: &&Qn| !crate::calls::resolve::is_below_super(e, qn);
  e.candidates.iter().filter(is_meant).collect()
}

fn json_unattributed(edges: &[CallEdge]) -> Vec<JsonUnattributed<'_>> {
  edges
    .iter()
    .map(|e| JsonUnattributed {
      source: e.source.to_string(),
      callee: e.target.name_or_raw(),
      kind: e.kind.as_str(),
      file: file_str(&e.file),
      line: e.line,
      confidence: e.confidence.as_str(),
      receiver: e.receiver.as_deref(),
      candidates: meant(e),
    })
    .collect()
}

/// The unattributed facts as JSON fields, shared by both `callers` payload
/// shapes. `unattributed_declarers` plus `unattributed_suppressed` are what
/// a machine consumer needs to avoid reading a big `unattributed_total` as a
/// caller count: with N declarers the total is spread across all N, and the
/// rows were withheld for that reason.
fn json_unattributed_fields(u: &Unattributed<'_>) -> Vec<(String, serde_json::Value)> {
  vec![
    (
      "unattributed".to_string(),
      serde_json::to_value(json_unattributed(u.edges)).unwrap_or_default(),
    ),
    ("unattributed_total".to_string(), json!(u.total)),
    (
      "unattributed_truncated".to_string(),
      json!(u.total > u.edges.len()),
    ),
    // Sites dropped by hide_ambiguous — kept in the body because JSON
    // consumers (MCP especially) have no stderr to read the note from.
    ("unattributed_hidden".to_string(), json!(u.hidden)),
    ("unattributed_declarers".to_string(), json!(u.declarers)),
    (
      "unattributed_suppressed".to_string(),
      json!(u.total > 0 && !u.discriminating()),
    ),
  ]
}

#[derive(Serialize)]
struct JsonCallee<'a> {
  source: String,
  target: String,
  kind: &'static str,
  file: String,
  line: u32,
  depth: Option<usize>,
  /// The matched definition this row belongs to, set when the target
  /// matched more than one symbol (#192).
  #[serde(skip_serializing_if = "Option::is_none")]
  definition: Option<&'a str>,
  confidence: &'static str,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  candidates: Vec<&'a Qn>,
}

#[allow(clippy::too_many_arguments)] // one arg per orthogonal output facet
pub fn render_callers_json(
  target: &str,
  depth: usize,
  groups: &[DefinitionRows<CallHit>],
  type_groups: &[crate::calls::cli::TypeCallersGroup],
  unattributed: &Unattributed<'_>,
  trunc: &Truncation,
  pretty: bool,
) -> String {
  // Additive to `ast-bro.callers.v1` (#192): a target that matched one
  // symbol renders as before, and one that matched several also names each
  // row's `definition` and lists the `definitions` with their totals.
  let definitions = callers_definitions(groups, type_groups);
  let several = definitions.len() > 1;
  let matches: Vec<JsonCaller> = groups
    .iter()
    .flat_map(|g| {
      g.rows.iter().map(move |h| JsonCaller {
        source: h.edge.source.to_string(),
        target: h.edge.target.display(),
        kind: h.edge.kind.as_str(),
        file: file_str(&h.edge.file),
        line: h.edge.line,
        lines: json_lines(h),
        depth: h.depth,
        definition: several.then(|| g.qn.as_str()),
        confidence: h.edge.confidence.as_str(),
        candidates: meant(&h.edge),
      })
    })
    .collect();

  let type_views: Vec<serde_json::Value> = type_groups
    .iter()
    .map(|g| {
      let impls: Vec<serde_json::Value> = g
        .implementations
        .iter()
        .map(|i| {
          json!({
              "qn": i.qn.as_str(),
              "kind": i.kind,
              "file": file_str(&i.file),
              "line": i.line,
          })
        })
        .collect();
      let ctors: Vec<serde_json::Value> = g
        .constructions
        .iter()
        .map(|e| {
          json!({
              "source": e.source.to_string(),
              "target": e.target.display(),
              "file": file_str(&e.file),
              "line": e.line,
              "kind": e.kind.as_str(),
              "confidence": e.confidence.as_str(),
          })
        })
        .collect();
      json!({
          "qn": g.target_qn.as_str(),
          "kind": g.kind,
          "implementations": impls,
          "constructions": ctors,
          "implementations_total": g.implementations_total,
          "constructions_total": g.constructions_total,
          "truncated": g.implementations_total > g.implementations.len()
              || g.constructions_total > g.constructions.len(),
      })
    })
    .collect();

  // Combined-shown vs combined-total, matching the text header: type
  // groups count toward both sides, so a truncated callable list is
  // reported even when groups pad the shown count (PR #38 review).
  let shown = matches.len()
    + type_groups
      .iter()
      .map(|g| g.implementations.len() + g.constructions.len())
      .sum::<usize>();
  let mut doc = json!({
      "schema": JSON_SCHEMA_CALLERS,
      "target": target,
      "depth": depth,
      "total": trunc.total,
      "truncated": trunc.total > shown,
      "frontier_truncated": trunc.frontier_truncated,
      "matches": matches,
      "types": type_views,
  });
  if several {
    doc["definitions"] = definitions_json(&definitions);
  }
  for (k, v) in json_unattributed_fields(unattributed) {
    doc[k] = v;
  }
  if pretty {
    serde_json::to_string_pretty(&doc).unwrap_or_default()
  } else {
    serde_json::to_string(&doc).unwrap_or_default()
  }
}

/// `target` stays the first matched qn, as `ast-bro.callees.v1` always had
/// it; a target that matched several symbols names them all in
/// `definitions`, and each row its own `definition` (#192).
pub fn render_callees_json(
  target: &Qn,
  depth: usize,
  groups: &[DefinitionRows<CallEdge>],
  type_groups: &[crate::calls::cli::TypeCalleesGroup],
  total: usize,
  frontier_truncated: bool,
  pretty: bool,
) -> String {
  let definitions = callees_definitions(groups, type_groups);
  let several = definitions.len() > 1;
  let matches: Vec<JsonCallee> = groups
    .iter()
    .flat_map(|g| {
      g.rows.iter().map(move |e| JsonCallee {
        source: e.source.to_string(),
        target: e.target.display(),
        kind: e.kind.as_str(),
        file: file_str(&e.file),
        line: e.line,
        depth: None,
        definition: several.then(|| g.qn.as_str()),
        confidence: e.confidence.as_str(),
        candidates: meant(e),
      })
    })
    .collect();

  let type_views: Vec<serde_json::Value> = type_groups
    .iter()
    .map(|g| {
      let ancestors: Vec<serde_json::Value> = g
        .ancestors
        .iter()
        .map(|a| {
          let methods: Vec<serde_json::Value> = a
            .methods
            .iter()
            .map(|m| {
              json!({
                  "qn": m.qn.as_str(),
                  "file": file_str(&m.file),
                  "line": m.line,
              })
            })
            .collect();
          json!({
              "qn": a.qn.as_str(),
              "kind": a.kind,
              "depth": a.depth,
              "file": file_str(&a.file),
              "line": a.line,
              "methods": methods,
          })
        })
        .collect();
      json!({
          "qn": g.target_qn.as_str(),
          "kind": g.kind,
          "ancestors": ancestors,
          "ancestors_total": g.ancestors_total,
          "truncated": g.ancestors_total > g.ancestors.len(),
          "unresolved_bases": g.unresolved_bases,
      })
    })
    .collect();

  // Combined-shown vs combined-total: ancestor groups count toward
  // both sides, so a capped group is reported even when the flat edge
  // list fit (PR #38 review).
  let shown = matches.len() + type_groups.iter().map(|g| g.ancestors.len()).sum::<usize>();
  let mut doc = json!({
      "schema": JSON_SCHEMA_CALLEES,
      "target": target.as_str(),
      "depth": depth,
      "total": total,
      "truncated": total > shown,
      "frontier_truncated": frontier_truncated,
      "matches": matches,
      "types": type_views,
  });
  if several {
    doc["definitions"] = definitions_json(&definitions);
  }
  if pretty {
    serde_json::to_string_pretty(&doc).unwrap_or_default()
  } else {
    serde_json::to_string(&doc).unwrap_or_default()
  }
}
