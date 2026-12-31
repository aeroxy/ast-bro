//! Log/text token compressor — the pure engine behind `sb squeeze`.
//!
//! A dependency-light, I/O-free function that collapses the repetitive structure
//! of logs (timestamps, component tags, repeated token and tag runs) into short
//! tags, returning the legend as structured `(tag, value)` pairs so every value
//! in the output can be read back, from left to right, as it stands in the input.
//! A tag that the input's own text could be read as is never assigned.
//!
//! Pipeline (all stages kept — the input is logs, where most content is real):
//! ```text
//!   1. Timestamp dictionary       most-frequent ISO8601 -> #T#
//!   2. Component / key extraction frequent [Tag] / key= -> #0#
//!   3. Base62 tag names           #10# packs as #a# to keep tags narrow
//!   4a. BPE (normal)              repeated token runs       -> #n#
//!   4b. BPE (meta)                repeated runs *of tags*   -> !n!
//!   5. Macro templating           lines differing by 1 tag  -> &n + &n:val
//!   dedup                         lines alike but for their seconds -> ... xN (lossy)
//! ```
//! (An earlier design had a "tag-sequence macro" stage as well, but its matcher
//! needs a `\1` backreference the `regex` crate rejects, so it never fired and
//! was dropped rather than carried as dead code.)
//!
//! `regex` is the only external crate (already a dependency of this repo);
//! `std::sync::LazyLock` holds the one-off compiled patterns.
//!
//! ## Determinism
//! Tag assignment is fully deterministic so output is stable and testable.
//! Anywhere a tie could otherwise fall to `HashMap` iteration order
//! (frequent-pattern ordering, BPE best-phrase selection, template ordering)
//! we add an explicit, content-derived tie-breaker. Equal-savings candidates
//! are resolved by their text (lexicographic), never by hash seed or clock.

pub mod render;

use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

const BASE62: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
const RADIX: usize = 62;

// Tuning parameters for compression.
const BPE_MAX_ITERATIONS: usize = 100;
const BPE_MIN_SAVINGS: i32 = 5;
// Diminishing-returns floor: stop a BPE pass once its best remaining merge would
// save less than `input_len / BPE_MIN_SAVINGS_RATIO` bytes (i.e. less than ~0.5%
// of the pass's input). Each iteration pays a full-corpus recount to extract a
// single merge, so on a large input the long flat tail of merges that each shave
// a fraction of a percent costs far more wall-clock than it saves. Expressed
// relative to the pass's input size so the cutoff scales with the corpus; for
// inputs under ~1 KB the ratio falls below `BPE_MIN_SAVINGS`, leaving the
// absolute floor in charge so small-log output is unchanged. Measured on a 2.8 MB
// Jenkins log: 46 s / 73 % reduction at the old uncapped behaviour vs 10 s / 65 %
// here — the dropped tail merges each save < 0.5 % of the file.
const BPE_MIN_SAVINGS_RATIO: usize = 200;
const MACRO_MIN_COUNT: usize = 4;
const MACRO_MIN_TEMPLATE_LEN: usize = 5;
const MACRO_OVERHEAD_MULT: i32 = 4;
const MACRO_OVERHEAD_CONST: i32 = 5;

// Pre-compiled static regexes for one-off passes.
static RE_TAGS: LazyLock<Regex> =
  LazyLock::new(|| Regex::new(r"(#(?:T|[0-9a-zA-Z]+)#|![0-9a-zA-Z]+!)").unwrap());
static RE_TS: LazyLock<Regex> =
  LazyLock::new(|| Regex::new(r"\b\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:").unwrap());
static RE_COMP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[[A-Za-z0-9_-]+\]").unwrap());
static RE_KEYS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b[A-Za-z0-9_]+={1,2}").unwrap());
/// The seconds that follow the timestamp's tag.
static RE_SECONDS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d{2}(?:\.\d+)?").unwrap());

/// Result of compressing a chunk of log/text.
pub struct Squeezed {
  /// Compressed text (the deduplicated body — no legend prepended).
  pub body: String,
  /// `(tag, original)` pairs in display / assignment order. Tags are read from
  /// left to right, and an original holds only tags listed before it. One that
  /// starts or ends with a space, or has quotes at both ends, is in quotes. The
  /// legend is reversible; what line dedup drops, blank lines and whitespace at
  /// the end of a line leave no entry.
  pub legend: Vec<(String, String)>,
}

/// Compress `input`. Pure, no I/O. Empty / whitespace-only input round-trips
/// unchanged with an empty legend.
pub fn squeeze(input: &str) -> Squeezed {
  let mut c = Compressor::new(input);
  let body = c.compress(input.to_string());
  Squeezed {
    body,
    legend: c.legend.into_iter().map(split_legend_entry).collect(),
  }
}

/// Split a `"tag = value"` legend line into `(tag, value)` on the *first*
/// " = " — tags never contain " = ", so a value that does is preserved intact.
fn split_legend_entry(entry: String) -> (String, String) {
  match entry.find(" = ") {
    Some(idx) => (entry[..idx].to_string(), entry[idx + 3..].to_string()),
    None => (entry, String::new()),
  }
}

/// A legend value as it is shown: in quotes if it starts or ends with a space,
/// or has quotes at both ends.
fn legend_value(value: &str) -> String {
  let spaced = value.starts_with(' ') || value.ends_with(' ');
  if spaced || (value.starts_with('\'') && value.ends_with('\'')) {
    format!("'{}'", value)
  } else {
    value.to_string()
  }
}

#[inline]
fn advance_while(bytes: &[u8], mut i: usize, cond: impl Fn(u8) -> bool) -> usize {
  while i < bytes.len() && cond(bytes[i]) {
    i += 1;
  }
  i
}

#[inline]
fn calc_savings(count: usize, len: usize) -> i32 {
  (count as i32 - 1) * (len as i32) - MACRO_OVERHEAD_MULT * (count as i32) - MACRO_OVERHEAD_CONST
}

#[inline]
fn to_base62(mut n: usize) -> String {
  if n == 0 {
    return "0".to_string();
  }
  let mut res = Vec::new();
  while n > 0 {
    res.push(BASE62[n % RADIX]);
    n /= RADIX;
  }
  res.reverse();
  String::from_utf8(res).expect("BASE62 is valid ASCII")
}

#[inline]
fn base62_len(mut n: usize) -> usize {
  if n == 0 {
    return 1;
  }
  let mut len = 0;
  while n > 0 {
    len += 1;
    n /= RADIX;
  }
  len
}

struct Compressor {
  var_idx: usize,
  meta_idx: usize,
  macro_idx: usize,
  legend: Vec<String>,
  /// Tags that are never assigned: those the input's own text could be read
  /// as, and `#T#`.
  taken: HashSet<String>,
  /// The timestamp's tag, if there is one: `#T#`, unless the input holds a
  /// `#T` of its own.
  time_tag: Option<String>,
}

/// The tags `text` could be read as: `##0##` holds `#0#`, and the `#5` of
/// `worker #5` reads as `#5#` once the text after it starts with a tag. A
/// template's tag is always followed by a colon, as in `&1:`.
fn tag_lookalikes(text: &str) -> HashSet<String> {
  let bytes = text.as_bytes();
  let mut found = HashSet::new();
  for (i, &b) in bytes.iter().enumerate() {
    if !matches!(b, b'#' | b'!' | b'&') {
      continue;
    }
    let end = advance_while(bytes, i + 1, |c| c.is_ascii_alphanumeric());
    if end == i + 1 {
      continue;
    }
    if b != b'&' {
      found.insert(format!("{}{}", &text[i..end], b as char));
    } else if bytes.get(end) == Some(&b':') {
      found.insert(text[i..end].to_string());
    }
  }
  found
}

trait BpeStrategy {
  fn tokenize<'a>(&self, text: &'a str) -> Vec<&'a str>;
  fn split_text_with_separators<'a>(&self, text: &'a str) -> (Vec<&'a str>, Vec<&'a str>);
  fn max_n(&self) -> usize;
  fn min_trim_len(&self) -> usize;
  fn requires_hash(&self) -> bool;
  fn tag_len(&self, comp: &Compressor) -> usize;
  fn next_token(&self, comp: &mut Compressor) -> String;
}

/// `assigned` tells a tag from the log's own text.
struct NormalBpe<'t> {
  assigned: &'t HashSet<String>,
}
impl BpeStrategy for NormalBpe<'_> {
  fn tokenize<'a>(&self, text: &'a str) -> Vec<&'a str> {
    let (mut tokens, bytes, mut i) = (Vec::new(), text.as_bytes(), 0);
    while i < bytes.len() {
      let is_alnum = bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_';
      let j = advance_while(bytes, i + 1, |b| {
        (b.is_ascii_alphanumeric() || b == b'_') == is_alnum
      });
      tokens.push(&text[i..j]);
      i = j;
    }
    tokens
  }

  fn split_text_with_separators<'a>(&self, text: &'a str) -> (Vec<&'a str>, Vec<&'a str>) {
    let (mut parts, mut seps, bytes) = (Vec::new(), Vec::new(), text.as_bytes());
    let (mut i, mut last_end) = (0, 0);
    while i < bytes.len() {
      // Split on newlines as well as `#…#` tags. A merged phrase can never
      // span a newline anyway (the run_bpe validity check rejects slices
      // containing `\n`/`\r`), so this leaves the chosen merges — and thus
      // the output — byte-identical. Its only effect is to bound each part
      // to a single line: without it, a tag-sparse log (e.g. one whose
      // timestamps are bracketed so the component regex can't tag them)
      // collapses into one enormous part and the O(part_len × max_n²)
      // counting loop blows up.
      if bytes[i] == b'\n' {
        parts.push(&text[last_end..i]);
        seps.push(&text[i..=i]);
        last_end = i + 1;
        i += 1;
        continue;
      }
      if bytes[i] == b'#' {
        let j = advance_while(bytes, i + 1, |b| b.is_ascii_alphanumeric());
        if j < bytes.len() && bytes[j] == b'#' && self.assigned.contains(&text[i..=j]) {
          parts.push(&text[last_end..i]);
          seps.push(&text[i..=j]);
          last_end = j + 1;
          i = j + 1;
          continue;
        }
      }
      i += 1;
    }
    parts.push(&text[last_end..]);
    (parts, seps)
  }

  fn max_n(&self) -> usize {
    20
  }
  fn min_trim_len(&self) -> usize {
    4
  }
  fn requires_hash(&self) -> bool {
    false
  }
  fn tag_len(&self, comp: &Compressor) -> usize {
    base62_len(comp.var_idx) + 2
  }
  fn next_token(&self, comp: &mut Compressor) -> String {
    comp.get_var_token()
  }
}

struct MetaBpe<'t> {
  assigned: &'t HashSet<String>,
}
impl BpeStrategy for MetaBpe<'_> {
  fn tokenize<'a>(&self, text: &'a str) -> Vec<&'a str> {
    let (mut tokens, bytes, mut i) = (Vec::new(), text.as_bytes(), 0);
    while i < bytes.len() {
      let b = bytes[i];
      if b == b'#' {
        let j = advance_while(bytes, i + 1, |c| c.is_ascii_alphanumeric());
        if j < bytes.len() && bytes[j] == b'#' && self.assigned.contains(&text[i..=j]) {
          tokens.push(&text[i..=j]);
          i = j + 1;
          continue;
        }
      }

      let is_alnum = b.is_ascii_alphanumeric() || b == b'_';
      let j = advance_while(bytes, i + 1, |c| {
        if is_alnum {
          c.is_ascii_alphanumeric() || c == b'_'
        } else {
          !c.is_ascii_alphanumeric() && c != b'_' && c != b'#' && c != b'!'
        }
      });
      tokens.push(&text[i..j]);
      i = j;
    }
    tokens
  }

  fn split_text_with_separators<'a>(&self, text: &'a str) -> (Vec<&'a str>, Vec<&'a str>) {
    let (mut parts, mut seps, bytes) = (Vec::new(), Vec::new(), text.as_bytes());
    let mut last_end = 0;
    for i in 0..bytes.len() {
      if bytes[i] == b'\n' {
        parts.push(&text[last_end..i]);
        seps.push("\n");
        last_end = i + 1;
      }
    }
    parts.push(&text[last_end..]);
    (parts, seps)
  }

  fn max_n(&self) -> usize {
    15
  }
  fn min_trim_len(&self) -> usize {
    5
  }
  fn requires_hash(&self) -> bool {
    true
  }
  fn tag_len(&self, comp: &Compressor) -> usize {
    base62_len(comp.meta_idx) + 2
  }
  fn next_token(&self, comp: &mut Compressor) -> String {
    comp.get_meta_token()
  }
}

impl Compressor {
  fn new(input: &str) -> Self {
    Self {
      var_idx: 0,
      meta_idx: 1,
      macro_idx: 1,
      legend: Vec::new(),
      taken: tag_lookalikes(input),
      time_tag: None,
    }
  }

  fn get_var_token(&mut self) -> String {
    loop {
      let t = format!("#{}#", to_base62(self.var_idx));
      self.var_idx += 1;
      if !self.taken.contains(&t) {
        return t;
      }
    }
  }

  fn get_meta_token(&mut self) -> String {
    loop {
      let t = format!("!{}!", to_base62(self.meta_idx));
      self.meta_idx += 1;
      if !self.taken.contains(&t) {
        return t;
      }
    }
  }

  fn get_macro_token(&mut self) -> String {
    loop {
      let t = format!("&{}", to_base62(self.macro_idx));
      self.macro_idx += 1;
      if !self.taken.contains(&t) {
        return t;
      }
    }
  }

  /// The tags in the legend so far.
  fn assigned(&self) -> HashSet<String> {
    self
      .legend
      .iter()
      .filter_map(|entry| entry.split_once(" = "))
      .map(|(tag, _)| tag.to_string())
      .collect()
  }

  fn replace_frequent(&mut self, text: &mut String, re: &Regex) {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for mat in re.find_iter(text) {
      *counts.entry(mat.as_str().to_string()).or_insert(0) += 1;
    }

    let mut sorted: Vec<_> = counts.into_iter().filter(|&(_, c)| c > 1).collect();
    // Deterministic: most-frequent first, ties broken by the pattern text
    // (a plain HashMap-order pick would be non-deterministic).
    sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let mut replacements: HashMap<String, String> = HashMap::with_capacity(sorted.len());
    for (pat, _) in &sorted {
      let token = self.get_var_token();
      self.legend.push(format!("{} = {}", token, pat));
      replacements.insert(pat.clone(), token);
    }

    let mut rewritten = String::with_capacity(text.len());
    let mut last_end = 0;
    for mat in re.find_iter(text) {
      rewritten.push_str(&text[last_end..mat.start()]);
      let matched = mat.as_str();
      if let Some(token) = replacements.get(matched) {
        rewritten.push_str(token);
      } else {
        rewritten.push_str(matched);
      }
      last_end = mat.end();
    }
    rewritten.push_str(&text[last_end..]);
    *text = rewritten;
  }

  fn run_bpe<S: BpeStrategy>(&mut self, text: String, max_iter: usize, strategy: S) -> String {
    let mut id_to_str: Vec<String> = Vec::new();
    let mut str_to_id: HashMap<String, u32> = HashMap::new();

    let mut get_or_add = |s: &str| -> u32 {
      *str_to_id.entry(s.to_string()).or_insert_with(|| {
        id_to_str.push(s.to_string());
        (id_to_str.len() - 1) as u32
      })
    };

    // Scale the diminishing-returns cutoff to this pass's input size, but
    // never below the absolute floor (so small inputs behave exactly as before).
    let min_savings = std::cmp::max(BPE_MIN_SAVINGS, (text.len() / BPE_MIN_SAVINGS_RATIO) as i32);

    let (part_strs, seps) = strategy.split_text_with_separators(&text);
    let mut parts: Vec<Vec<u32>> = part_strs
      .into_iter()
      .map(|p| {
        if p.is_empty() {
          vec![]
        } else {
          strategy
            .tokenize(p)
            .into_iter()
            .map(&mut get_or_add)
            .collect()
        }
      })
      .collect();

    for _ in 0..max_iter {
      let mut counts: HashMap<&[u32], usize> = HashMap::new();
      let max_n = strategy.max_n();

      for part in &parts {
        let len = part.len();
        if len < 2 {
          continue;
        }

        for n in 2..=std::cmp::min(max_n, len) {
          for i in 0..=(len - n) {
            let slice = &part[i..(i + n)];
            let (mut has_hash, mut total_len, mut valid) = (false, 0, true);

            for &id in slice {
              let s = &id_to_str[id as usize];
              if s.contains('\n') || s.contains('\r') {
                valid = false;
                break;
              }
              if strategy.requires_hash() && s.contains('#') {
                has_hash = true;
              }
              total_len += s.len();
            }

            if !valid || (strategy.requires_hash() && !has_hash) {
              continue;
            }

            let first_s = &id_to_str[slice[0] as usize];
            let last_s = &id_to_str[slice[slice.len() - 1] as usize];
            let trim_len = total_len
              - (first_s.len() - first_s.trim_start().len())
              - (last_s.len() - last_s.trim_end().len());

            if trim_len >= strategy.min_trim_len() {
              *counts.entry(slice).or_insert(0) += 1;
            }
          }
        }
      }

      // Pick the highest-savings candidate. Determinism: iterating `counts`
      // (a HashMap) and keeping the first strict maximum would make
      // equal-savings ties depend on hash order, so we instead resolve
      // ties by the candidate's rendered phrase (lexicographic), which is
      // stable across runs.
      let mut best_slice: &[u32] = &[];
      let mut best_savings = 0;
      for (slice, &count) in &counts {
        if count > 1 {
          let phrase_len: usize = slice.iter().map(|&id| id_to_str[id as usize].len()).sum();
          let tag_len = strategy.tag_len(self);
          let savings = (count as i32) * (phrase_len as i32 - tag_len as i32)
            - (tag_len as i32 + 3 + phrase_len as i32);

          if savings > best_savings {
            best_savings = savings;
            best_slice = *slice;
          } else if savings == best_savings && savings >= BPE_MIN_SAVINGS {
            let to_bytes = |&id: &u32| id_to_str[id as usize].as_bytes();
            let cand_bytes = slice.iter().flat_map(to_bytes);
            let best_bytes = best_slice.iter().flat_map(to_bytes);
            if cand_bytes.cmp(best_bytes) == std::cmp::Ordering::Less {
              best_slice = *slice;
            }
          }
        }
      }

      if best_savings < min_savings {
        break;
      }

      let best_vec = best_slice.to_vec();
      let best_str: String = best_vec
        .iter()
        .map(|&id| id_to_str[id as usize].as_str())
        .collect();
      let token = strategy.next_token(self);

      let new_id = id_to_str.len() as u32;
      id_to_str.push(token.clone());
      str_to_id.insert(token.clone(), new_id);

      for part in &mut parts {
        if part.len() < best_vec.len() {
          continue;
        }
        let (mut new_part, mut i) = (Vec::with_capacity(part.len()), 0);
        while i <= part.len() - best_vec.len() {
          if &part[i..i + best_vec.len()] == best_vec.as_slice() {
            new_part.push(new_id);
            i += best_vec.len();
          } else {
            new_part.push(part[i]);
            i += 1;
          }
        }
        new_part.extend_from_slice(&part[i..]);
        *part = new_part;
      }

      self
        .legend
        .push(format!("{} = {}", token, legend_value(&best_str)));
    }

    parts
      .iter()
      .enumerate()
      .map(|(i, part)| {
        let mut s = part
          .iter()
          .map(|&id| id_to_str[id as usize].as_str())
          .collect::<String>();
        if i < seps.len() {
          s.push_str(seps[i]);
        }
        s
      })
      .collect()
  }

  fn process_templates(
    &mut self,
    templates: &HashMap<String, Vec<(usize, String)>>,
    lines: &mut [String],
  ) {
    let mut scores: Vec<_> = templates
      .iter()
      .map(|(t, m)| (t.clone(), m.len(), calc_savings(m.len(), t.len())))
      .filter(|&(_, count, sav)| sav > 0 || count >= MACRO_MIN_COUNT)
      .collect();

    // Deterministic: longest template first, then most matches, then the
    // template text (a final, fully-deterministic tie-break).
    scores.sort_by(|a, b| {
      b.0
        .len()
        .cmp(&a.0.len())
        .then(b.1.cmp(&a.1))
        .then_with(|| a.0.cmp(&b.0))
    });
    let mut templated = vec![false; lines.len()];

    for (template, _, _) in scores {
      if let Some(matches) = templates.get(&template) {
        let valid: Vec<_> = matches.iter().filter(|(i, _)| !templated[*i]).collect();
        if valid.len() > 1 {
          let macro_tag = self.get_macro_token();
          self
            .legend
            .push(format!("{} = {}", macro_tag, legend_value(&template)));

          for (i, var) in valid {
            lines[*i] = format!("{}:{}", macro_tag, var);
            templated[*i] = true;
          }
        }
      }
    }
  }

  fn run_macro_templating(&mut self, text: String) -> String {
    let mut lines: Vec<String> = text.lines().map(|l| l.trim_end().to_string()).collect();
    let mut templates: HashMap<String, Vec<(usize, String)>> = HashMap::new();
    let assigned = self.assigned();

    for (i, line) in lines.iter().enumerate() {
      // `@` marks the gap in a template, so a line with an `@` of its own
      // can't be one.
      if line.trim().is_empty() || line.contains('@') {
        continue;
      }
      let mut from = 0;
      while let Some(mat) = RE_TAGS.find_at(line, from) {
        if !assigned.contains(mat.as_str()) {
          from = mat.start() + 1;
          continue;
        }
        from = mat.end();
        let mut template = line.clone();
        template.replace_range(mat.start()..mat.end(), "@");
        if template.len() >= MACRO_MIN_TEMPLATE_LEN {
          templates
            .entry(template)
            .or_default()
            .push((i, mat.as_str().to_string()));
        }
      }
    }

    self.process_templates(&templates, &mut lines);
    lines.join("\n")
  }

  fn deduplicate_lines(&self, text: &str) -> Vec<String> {
    let (mut final_lines, mut dup_count) = (Vec::new(), 0);
    let mut last_line = (false, "");
    for line in text.lines() {
      if line.trim().is_empty() {
        continue;
      }

      let after_seconds = self
        .time_tag
        .as_deref()
        .and_then(|tag| line.strip_prefix(tag))
        .and_then(|rest| RE_SECONDS.find(rest).map(|m| &rest[m.end()..]));
      // A line with a time only repeats one that has a time as well.
      let this_line = (after_seconds.is_some(), after_seconds.unwrap_or(line));
      if this_line == last_line && !this_line.1.is_empty() {
        dup_count += 1;
        continue;
      }

      if dup_count > 0 {
        final_lines.push(format!("    ... x{}", dup_count + 1));
        dup_count = 0;
      }
      final_lines.push(line.to_string());
      last_line = this_line;
    }
    if dup_count > 0 {
      final_lines.push(format!("    ... x{}", dup_count + 1));
    }
    final_lines
  }

  /// Run the full pipeline. Returns the compressed *body* only — the legend is
  /// accumulated on `self.legend` and exposed separately by `squeeze()`.
  /// (Rather than prepending a `--- LEGEND ---` / `--- LOGS ---` text block,
  /// the caller decides how to present the legend.)
  fn compress(&mut self, mut text: String) -> String {
    if text.trim().is_empty() {
      return text;
    }

    // Most-frequent ISO8601 prefix -> #T#. Determinism: when two prefixes
    // tie on frequency, prefer the lexicographically smaller (a bare
    // `max_by_key` would keep an arbitrary one).
    let best_ts = RE_TS
      .find_iter(&text)
      .fold(HashMap::new(), |mut acc, m| {
        *acc.entry(m.as_str()).or_insert(0) += 1;
        acc
      })
      .into_iter()
      .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0)))
      .map(|(ts, _)| ts.to_string());
    let is_free = self.taken.insert("#T#".to_string());
    if let Some(best_ts) = best_ts {
      let tag = if is_free {
        "#T#".to_string()
      } else {
        self.get_var_token()
      };
      text = RE_TS
        .replace_all(&text, |caps: &regex::Captures| {
          let ts = &caps[0];
          if ts == best_ts { tag.as_str() } else { ts }.to_string()
        })
        .into_owned();
      self.legend.push(format!("{} = {}", tag, best_ts));
      self.time_tag = Some(tag);
    }

    self.replace_frequent(&mut text, &RE_COMP);
    self.replace_frequent(&mut text, &RE_KEYS);

    text = self.run_bpe(
      text,
      BPE_MAX_ITERATIONS,
      NormalBpe {
        assigned: &self.assigned(),
      },
    );
    text = self.run_bpe(
      text,
      BPE_MAX_ITERATIONS,
      MetaBpe {
        assigned: &self.assigned(),
      },
    );
    text = self.run_macro_templating(text);

    self.deduplicate_lines(&text).join("\n")
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// Re-expand squeezed text using its legend, reading tags from left to right.
  /// A tag's value holds only tags listed before it (meta `!n!` -> exposes `#n#`
  /// -> expands). Macro `&n` entries are template-based (`@` placeholder +
  /// `&n:val` reference, alone on a line); all others are plain substitutions.
  ///
  /// This reverses stages 1-5. It cannot recover what line dedup drops, so the
  /// round-trip samples below are constructed to avoid triggering it.
  fn expand(text: &str, legend: &[(String, String)]) -> String {
    let re = Regex::new(
      r"(?m)^(&[0-9a-zA-Z]+):(#[0-9a-zA-Z]+#|![0-9a-zA-Z]+!)$|#[0-9a-zA-Z]+#|![0-9a-zA-Z]+!",
    )
    .unwrap();
    let (mut out, mut pos) = (String::new(), 0);
    while let Some(caps) = re.captures_at(text, pos) {
      let found = caps.get(0).unwrap();
      let tag = caps.get(1).unwrap_or(found).as_str();
      out.push_str(&text[pos..found.start()]);
      if let Some(n) = legend.iter().position(|(t, _)| t == tag) {
        let shown = &legend[n].1;
        assert_eq!(shown, shown.trim_matches(' '), "{tag} needs quotes");
        // Quotes at both ends are not part of the value.
        let value = shown
          .strip_prefix('\'')
          .and_then(|v| v.strip_suffix('\''))
          .unwrap_or(shown);
        let value = match caps.get(2) {
          Some(capture) => {
            let capture = capture.as_str();
            assert!(legend.iter().any(|(t, _)| t == capture), "{capture}");
            value.replacen('@', capture, 1)
          }
          None => value.to_string(),
        };
        out.push_str(&expand(&value, &legend[..n]));
        pos = found.end();
      } else {
        pos = found.start() + 1;
        out.push_str(&text[found.start()..pos]);
      }
    }
    out.push_str(&text[pos..]);
    out
  }

  #[test]
  fn empty_input_is_empty() {
    let s = squeeze("");
    assert_eq!(s.body, "");
    assert!(s.legend.is_empty());

    let s2 = squeeze("   \n\t\n  ");
    assert!(s2.legend.is_empty());
    // whitespace-only short-circuits and returns the input untouched
    assert_eq!(s2.body, "   \n\t\n  ");
  }

  #[test]
  fn tiny_nonrepetitive_input() {
    // A single unique line: nothing repeats, so no legend and the body is
    // just the (trimmed/deduplicated) line. Reconstruct it exactly.
    let input = "the quick brown fox jumps";
    let s = squeeze(input);
    assert!(s.legend.is_empty(), "no repetition -> no legend");
    assert_eq!(s.body, input);
    assert_eq!(expand(&s.body, &s.legend), input);
  }

  #[test]
  fn repetitive_log_shrinks_and_round_trips() {
    // Repetitive ISO8601-timestamped component logs. No exact duplicate
    // lines (each carries a distinct hwnd), no trailing whitespace, no blank
    // lines — so only the *reversible* stages fire and the round-trip is
    // exact.
    let input = "\
2026-05-30T11:54:19.557 [WinFocusMonitor] focus changed hwnd=11 title=alpha
2026-05-30T11:54:19.602 [WinFocusMonitor] focus changed hwnd=12 title=bravo
2026-05-30T11:54:19.640 [WinFocusMonitor] focus changed hwnd=13 title=charlie
2026-05-30T11:54:19.688 [WinFocusMonitor] focus changed hwnd=14 title=delta
2026-05-30T11:54:19.701 [WinFocusMonitor] focus changed hwnd=15 title=echo
2026-05-30T11:54:19.744 [WinFocusMonitor] focus changed hwnd=16 title=foxtrot
2026-05-30T11:54:19.780 [WinFocusMonitor] focus changed hwnd=17 title=golf
2026-05-30T11:54:19.822 [WinFocusMonitor] focus changed hwnd=18 title=hotel";

    let s = squeeze(input);

    assert!(
      !s.legend.is_empty(),
      "a repetitive log must produce legend entries"
    );
    assert!(
      s.body.len() < input.len(),
      "compressed body ({}) should be smaller than input ({})",
      s.body.len(),
      input.len()
    );

    let restored = expand(&s.body, &s.legend);
    assert_eq!(
      restored, input,
      "legend round-trip must reconstruct the input exactly"
    );
  }

  #[test]
  fn zeros_in_values_are_kept() {
    let input = "\
2027-01-01T09:00:00.000412 [bench] parse took 0.000412 s id=0x00001a2f run=00012345
2027-01-01T09:00:00.000398 [bench] parse took 0.000398 s id=0x00001a2f run=00012345
2027-01-01T09:00:00.398 [bench] parse took 0.398 s id=0x1a2f run=12345
2027-01-01T09:00:01.0004 [bench] parse took 1.0004 s id=0x00000000 run=0000abcd
2027-01-01T09:00:01.4 [bench] parse took 1.4 s id=0x0 run=abcd
2027-01-01T09:01:02.0 [bench] parse took 0.0000 s id=0x0001 run=0000";

    let s = squeeze(input);

    assert!(!s.legend.is_empty(), "a repetitive log must be tagged");
    assert_eq!(expand(&s.body, &s.legend), input);
  }

  /// `lines` among others that give `squeeze` plenty to tag must read back.
  fn assert_reads_back(lines: &[String]) {
    let mut log: Vec<String> = (0..20)
      .map(|i| format!("[health] pool check n={i} succeeded on primary [db]"))
      .collect();
    log.extend_from_slice(lines);
    let input = log.join("\n");
    let s = squeeze(&input);
    assert!(!s.legend.is_empty(), "a repetitive log must be tagged");
    assert_eq!(expand(&s.body, &s.legend), input, "legend: {:?}", s.legend);
  }

  #[test]
  fn text_that_looks_like_a_tag_reads_back() {
    let lines = [
      "steps=1514018661124##0##3428##1##7",
      "#0# start",
      "[health] start",
      "see PR #1[db] now",
      "oh no !1! and !2[db]",
      "&1:#1#",
      "#T#12 done",
      "#T#34 done",
      "mail alice@a.io [health]",
      "mail alice@a.io [db]",
    ];
    assert_reads_back(&lines.map(String::from));

    // A line that looks like one made from a template.
    let mut lines: Vec<String> = (0..8).map(|i| format!("x [c{}] y", i % 4)).collect();
    lines.push("&1:[c1]".to_string());
    assert_reads_back(&lines);

    // A legend value in quotes of its own, and templates in quotes or indented.
    let lines: Vec<String> = (0..6)
      .map(|i| format!("query='SELECT 'id={i} status=ok"))
      .collect();
    assert_reads_back(&lines);
    let lines: Vec<String> = (0..8).map(|i| format!("'[c{}] ok'", i % 4)).collect();
    assert_reads_back(&lines);
    let lines: Vec<String> = (0..8).map(|i| format!("    [c{}] ok", i % 4)).collect();
    assert_reads_back(&lines);

    // The log's own `#` or `#7` ends right where a tag starts.
    let lines: Vec<String> = (0..4).map(|i| format!("x #{i}[db] y")).collect();
    assert_reads_back(&lines);
    let lines: Vec<String> = (0..8).map(|i| format!("PR #7[db] took 000{i} s")).collect();
    assert_reads_back(&lines);
    let lines: Vec<String> = (10..30)
      .map(|i| format!("{}#{i}[db]took={}", i * 3, i * 7))
      .collect();
    assert_reads_back(&lines);
    let lines: Vec<String> = (10..30)
      .map(|i| format!("{}#[{}]took= ms", i * 3, ["db", "health"][i % 2]))
      .collect();
    assert_reads_back(&lines);
  }

  #[test]
  fn no_tag_but_the_timestamp_is_named_t() {
    // The 56th tag would be `#T#` as well.
    let mut lines: Vec<String> = (0..120)
      .map(|i| format!("2027-01-01T09:00:{:02} [comp{}] go {i}", i % 60, i % 60))
      .collect();
    // Not a timestamp: as `#0#T#00` it would read as `#0#`.
    lines.push("at #02027-01-01T09:00:00".to_string());
    assert_reads_back(&lines);

    // Nor are the digits after it a time.
    let lines: Vec<String> = (0..120)
      .map(|i| format!("[comp{}]{}x", i / 2, 12 + i % 2 * 22))
      .collect();
    assert_reads_back(&lines);
  }

  #[test]
  fn a_long_tag_that_starts_with_t_is_kept_whole() {
    let lines: Vec<String> = (0..20)
      .map(|i| format!("[c{}] pool check n={i} succeeded", i % 4))
      .collect();
    let input = lines.join("\n");
    let mut c = Compressor::new(&input);
    c.var_idx = 55 * RADIX; // `#T0#`
    let body = c.compress(input.clone());
    let legend: Vec<_> = c.legend.into_iter().map(split_legend_entry).collect();
    assert_eq!(legend[0].0, "#T0#");
    assert_eq!(expand(&body, &legend), input);
  }

  #[test]
  fn only_lines_that_differ_in_their_seconds_are_merged() {
    let beat = |time: &str| format!("{time}[app] heartbeat_status_ok");
    let at = |s: usize, gap: &str| beat(&format!("2027-01-01T09:00:{s:02}{gap}"));
    assert_reads_back(&[beat(""), at(1, ""), at(2, "  "), at(3, " "), beat("")]);

    // A `#T` in the log rules out `#T#`, not the timestamp's tag.
    let mut lines: Vec<String> = (10..20).map(|s| format!("{} n={s}", at(s, " "))).collect();
    lines.push("literal #T# marker".to_string());
    assert_reads_back(&lines);
    for first in ["", "closes #T-42\n"] {
      let lines: Vec<String> = (0..12).map(|s| at(s, " ")).collect();
      let body = squeeze(&format!("{first}{}", lines.join("\n"))).body;
      assert_eq!(body.lines().last(), Some("    ... x12"), "{body}");
    }
  }

  #[test]
  fn legend_entries_split_cleanly() {
    // A value that itself contains " = " must be preserved on the value
    // side (split only on the first separator).
    let (tag, val) = split_legend_entry("#0# = a = b".to_string());
    assert_eq!(tag, "#0#");
    assert_eq!(val, "a = b");
  }

  #[test]
  fn replace_frequent_does_not_corrupt_substring_patterns() {
    let input = "\
[WinFocus] changed
[WinFocusMonitor] changed
[WinFocus] changed
[WinFocusMonitor] changed";
    let mut text = input.to_string();
    let mut c = Compressor::new(input);

    c.replace_frequent(&mut text, &RE_COMP);

    let legend: Vec<_> = c.legend.into_iter().map(split_legend_entry).collect();
    let restored = expand(&text, &legend);
    assert_eq!(restored, input);
    assert_eq!(legend.len(), 2, "both component names should be replaced");
  }
}
