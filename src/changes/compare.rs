//! Match the declarations of two versions of a file and name what changed
//! about each one.
//!
//! Matching goes level by level, the way a reader scans an outline: the
//! declarations directly in a file (or in a matched type) pair up by name
//! and kind, overloads by signature first; what is left at a level pairs up
//! as a rename when its text is the same apart from the name. Across files,
//! [`super::ChangeSet`] then pairs what is still left as moves. Anything
//! unpaired is an addition or a removal, reported once at its outermost
//! declaration rather than once per member.
//!
//! What changed about a pair is read off the IR wherever the IR keeps it
//! apart — signature, visibility, doc comment, attributes, bases — and off
//! the syntax tree for the body: a token stream with comments dropped and
//! the tree's shape kept, so `format` (whitespace or comments only) is a
//! claim the tree proves rather than a whitespace heuristic that would call
//! a re-indented Python block cosmetic.

use std::collections::HashMap;
use std::path::Path;

use ast_grep_core::tree_sitter::StrDoc;
use ast_grep_core::{AstGrep, Doc, Node};
use ast_grep_language::SupportLang;

use super::range::Hunk;
use crate::core::{Declaration, DeclarationKind, ParseResult};

/// One file as it is on one side, parsed.
pub struct Version {
  /// Repository-relative, `/`-separated.
  pub path: String,
  pub result: ParseResult,
  tree: Option<AstGrep<StrDoc<SupportLang>>>,
  line_starts: Vec<usize>,
}

impl Version {
  /// Parse `bytes` as the file at `path`, decoded as a source in the working
  /// tree is (#188). `None` when no adapter reads it.
  pub fn parse(path: &str, bytes: Vec<u8>) -> Option<Version> {
    let text = crate::file_filter::decode_source(bytes);
    let p = Path::new(path);
    let tree = crate::main_helpers::tree_language(p, text.as_bytes())
      .and_then(|l| crate::parse::ast_grep(l, &text));
    let mut line_starts = vec![0];
    line_starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
    let result = crate::main_helpers::parse_source(p, text)?;
    Some(Version {
      path: path.to_string(),
      result,
      tree,
      line_starts,
    })
  }

  fn src(&self) -> &[u8] {
    &self.result.source
  }

  /// 1-based line of a byte offset.
  fn line_of(&self, byte: usize) -> usize {
    match self.line_starts.binary_search(&byte) {
      Ok(i) => i + 1,
      Err(i) => i,
    }
  }

  /// Whether line `n` (1-based) holds nothing but whitespace.
  pub fn is_blank(&self, n: usize) -> bool {
    let Some(&start) = self.line_starts.get(n.wrapping_sub(1)) else {
      return true;
    };
    let end = self.line_starts.get(n).copied().unwrap_or(self.src().len());
    self.src()[start..end.min(self.src().len())]
      .iter()
      .all(|b| b.is_ascii_whitespace())
  }

  /// Whether this side was parsed with a syntax tree (every language but
  /// Markdown and SQL), which is what lets a change be proven cosmetic.
  fn has_tree(&self) -> bool {
    self.tree.is_some()
  }

  /// Whether this side is Rust, whose `'` can be a lifetime and whose `<`
  /// opens generics that can bind a name (see [`split_init`]).
  fn is_rust(&self) -> bool {
    self
      .tree
      .as_ref()
      .is_some_and(|g| matches!(g.lang(), SupportLang::Rust))
  }
}

/// What part of a declaration changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Part {
  Sig,
  Vis,
  Docs,
  Attrs,
  Bases,
  Body,
  /// The initializer of a constant, variable or field.
  Value,
  /// Whitespace or comments only, proven on the syntax tree.
  Format,
}

impl Part {
  pub fn as_str(self) -> &'static str {
    match self {
      Self::Sig => "sig",
      Self::Vis => "vis",
      Self::Docs => "docs",
      Self::Attrs => "attrs",
      Self::Bases => "bases",
      Self::Body => "body",
      Self::Value => "value",
      Self::Format => "format",
    }
  }
}

/// A declaration located in its file: the declaration and the names it is
/// known by.
#[derive(Clone)]
pub struct Located<'a> {
  pub decl: &'a Declaration,
  /// Segments of the dotted name `show` prints and accepts (`Store.get`).
  pub trail: Vec<String>,
  /// Segments of the call graph's qualified name (`Store::get` in
  /// `src/x.rs::Store::get`).
  pub scope: Vec<String>,
  /// Inside a test module, or marked as a test.
  pub test: bool,
  /// The declaration this one is a member of.
  pub parent: Option<&'a Declaration>,
}

impl Located<'_> {
  pub fn qualified_name(&self) -> String {
    self.trail.join(".")
  }

  pub fn kind_label(&self) -> String {
    kind_label(self.decl)
  }
}

pub fn kind_label(d: &Declaration) -> String {
  d.native_kind.clone().unwrap_or_else(|| d.kind.to_string())
}

/// Two declarations, one per side, taken to be the same one.
pub struct Pair<'a> {
  pub base: Located<'a>,
  pub head: Located<'a>,
  pub parts: Vec<Part>,
  /// Paired by its text across a change of name.
  pub renamed: bool,
}

/// The result of matching one file's two versions.
#[derive(Default)]
pub struct FileMatch<'a> {
  /// Every pair, changed or not, outermost first.
  pub pairs: Vec<Pair<'a>>,
  /// Declarations only the base has, outermost only.
  pub removed: Vec<Located<'a>>,
  /// Declarations only the head has, outermost only.
  pub added: Vec<Located<'a>>,
}

/// Match the declarations of two versions of one file.
pub fn match_file<'a>(base: Option<&'a Version>, head: Option<&'a Version>) -> FileMatch<'a> {
  let mut out = FileMatch::default();
  let b = base.map(top_level).unwrap_or_default();
  let h = head.map(top_level).unwrap_or_default();
  match_level(base, head, b, h, &mut out);
  out
}

/// The declarations directly in a file, named.
pub fn top_level(v: &Version) -> Vec<Located<'_>> {
  level(
    &v.result.declarations,
    v.result.language,
    &[],
    &[],
    false,
    None,
  )
}

/// The members of `of`, named.
pub fn members<'a>(v: &Version, of: &Located<'a>) -> Vec<Located<'a>> {
  level(
    &of.decl.children,
    v.result.language,
    &of.trail,
    &of.scope,
    of.test,
    Some(of.decl),
  )
}

/// The declarations directly in `decls`, named.
fn level<'a>(
  decls: &'a [Declaration],
  language: &str,
  trail: &[String],
  scope: &[String],
  in_test: bool,
  parent: Option<&'a Declaration>,
) -> Vec<Located<'a>> {
  decls
    .iter()
    .map(|d| {
      // Each name the way its reader computes it, so a row's name can be
      // handed to either: the call graph's scope as `calls::build::walk`
      // builds it, from the enclosing scope, and `show`'s dotted trail via
      // `core::declaration_trail`. The two differ where a name holds a dot
      // or namespace separator (Elixir `defmodule A.B`, PHP `namespace A\B`).
      let next_scope = crate::core::qualified_path(language, scope, d).unwrap_or_else(|| {
        let mut p = scope.to_vec();
        if !d.name.is_empty() {
          p.push(d.name.clone());
        }
        p
      });
      Located {
        decl: d,
        trail: crate::core::declaration_trail(language, trail, d),
        scope: next_scope,
        test: in_test || marks_test(d),
        parent,
      }
    })
    .collect()
}

/// A test module (`mod tests`, `#[cfg(test)]`) or a test (`#[test]`,
/// `@Test`, `#[tokio::test]`).
pub(crate) fn marks_test(d: &Declaration) -> bool {
  d.attrs.iter().any(|a| attr_marks_test(a))
    || (d.kind == DeclarationKind::Namespace && d.name == "tests")
}

/// Whether one attribute makes a test: its path ends in `test` (`#[test]`,
/// `#[tokio::test]`, `@Test`, `[Test]`), or it compiles the item only under
/// test (`cfg(test)`, `cfg(all(test, …))`). A condition that also holds
/// outside tests — `cfg(not(test))`, `cfg(any(test, …))`, `cfg_attr(test,
/// …)` — does not, nor does the word in a string (`#[doc = "a test"]`).
pub(crate) fn attr_marks_test(attr: &str) -> bool {
  let a: String = attr.chars().filter(|c| !c.is_whitespace()).collect();
  let a = a.trim_start_matches(['#', '!', '@']);
  let a = match a.strip_prefix('[') {
    Some(inner) => inner.strip_suffix(']').unwrap_or(inner),
    None => a,
  };
  let (path, args) = a.split_at(a.find('(').unwrap_or(a.len()));
  if path
    .rsplit([':', '.'])
    .next()
    .is_some_and(|last| last.eq_ignore_ascii_case("test"))
  {
    return true;
  }
  path == "cfg"
    && (args == "(test)"
      || args
        .strip_prefix("(all(")
        .and_then(|list| list.strip_suffix("))"))
        .is_some_and(|list| top_level_operands(list).any(|p| p == "test")))
}

/// The comma-separated operands of a `cfg` predicate list, splitting only at
/// the top level: `test` inside a nested `any(unix, test)` is no operand of
/// the `all` around it.
fn top_level_operands(list: &str) -> impl Iterator<Item = &str> {
  let mut depth = 0usize;
  let mut start = 0;
  let mut parts = Vec::new();
  for (i, c) in list.char_indices() {
    match c {
      '(' => depth += 1,
      ')' => depth = depth.saturating_sub(1),
      ',' if depth == 0 => {
        parts.push(&list[start..i]);
        start = i + 1;
      }
      _ => {}
    }
  }
  parts.push(&list[start..]);
  parts.into_iter()
}

fn match_level<'a>(
  bv: Option<&'a Version>,
  hv: Option<&'a Version>,
  base: Vec<Located<'a>>,
  head: Vec<Located<'a>>,
  out: &mut FileMatch<'a>,
) {
  let mut used_base = vec![false; base.len()];
  let mut pairs: Vec<(usize, usize, bool)> = Vec::new();
  let mut unmatched_head: Vec<usize> = Vec::new();
  let key = |v: Option<&Version>, d: &Declaration| match v {
    Some(v) => sig_key(v, d),
    None => collapse(&d.signature),
  };

  // Same name and kind. Overloads share both, so every same-signature pair
  // is made first, across the whole level, and only what is left pairs up
  // in order: inserting an overload above the others must not shift every
  // pairing below it.
  let mut paired_head = vec![false; head.len()];
  for exact in [true, false] {
    for (hi, h) in head.iter().enumerate() {
      if paired_head[hi] {
        continue;
      }
      let pick = (0..base.len()).find(|&bi| {
        !used_base[bi]
          && same_identity(base[bi].decl, h.decl)
          && (!exact || key(bv, base[bi].decl) == key(hv, h.decl))
      });
      if let Some(bi) = pick {
        used_base[bi] = true;
        paired_head[hi] = true;
        pairs.push((bi, hi, false));
      }
    }
  }
  unmatched_head.extend((0..head.len()).filter(|&hi| !paired_head[hi]));

  // What is left at this level pairs up as a rename when its text is the
  // same apart from the name, and only when that pairing is unambiguous.
  if let (Some(bv), Some(hv)) = (bv, hv) {
    let left_base: Vec<usize> = (0..base.len()).filter(|&i| !used_base[i]).collect();
    let fp_base: HashMap<String, Vec<usize>> =
      fingerprints(bv, left_base.iter().map(|&i| (i, &base[i])));
    let fp_head: HashMap<String, Vec<usize>> =
      fingerprints(hv, unmatched_head.iter().map(|&i| (i, &head[i])));
    let mut renamed_heads = Vec::new();
    for (fp, hs) in &fp_head {
      if let (Some(bs), [hi]) = (fp_base.get(fp), hs.as_slice()) {
        if let [bi] = bs.as_slice() {
          if base[*bi].decl.kind == head[*hi].decl.kind {
            used_base[*bi] = true;
            pairs.push((*bi, *hi, true));
            renamed_heads.push(*hi);
          }
        }
      }
    }
    unmatched_head.retain(|h| !renamed_heads.contains(h));
  }

  pairs.sort_by_key(|(_, hi, _)| *hi);
  if let (Some(bv), Some(hv)) = (bv, hv) {
    for (bi, hi, renamed) in pairs {
      match_pair(bv, hv, base[bi].clone(), head[hi].clone(), renamed, out);
    }
  }
  for (bi, b) in base.into_iter().enumerate() {
    if !used_base[bi] {
      out.removed.push(b);
    }
  }
  for hi in unmatched_head {
    out.added.push(head[hi].clone());
  }
}

/// Record `b` and `h` as one declaration, and match their members.
pub fn match_pair<'a>(
  bv: &'a Version,
  hv: &'a Version,
  b: Located<'a>,
  h: Located<'a>,
  renamed: bool,
  out: &mut FileMatch<'a>,
) {
  let parts = compare(bv, b.decl, hv, h.decl);
  let b_members = members(bv, &b);
  let h_members = members(hv, &h);
  out.pairs.push(Pair {
    base: b,
    head: h,
    parts,
    renamed,
  });
  match_level(Some(bv), Some(hv), b_members, h_members, out);
}

fn same_identity(a: &Declaration, b: &Declaration) -> bool {
  a.name == b.name && a.kind == b.kind
}

/// Kinds a rename or a move is looked for in: a body that is the same
/// apart from its name is strong evidence for these, and weak for a field,
/// whose whole text is often just a type.
pub fn movable(d: &Declaration) -> bool {
  use DeclarationKind::*;
  matches!(
    d.kind,
    Function
      | Method
      | Constructor
      | Destructor
      | Operator
      | Class
      | Struct
      | Interface
      | Record
      | Enum
      | Heading
  )
}

/// Fingerprints of the movable declarations among `items`: their whole text,
/// comments dropped, with their own name blanked out.
pub fn fingerprints<'a, 'b>(
  v: &Version,
  items: impl Iterator<Item = (usize, &'b Located<'a>)>,
) -> HashMap<String, Vec<usize>>
where
  'a: 'b,
{
  let mut map: HashMap<String, Vec<usize>> = HashMap::new();
  for (i, it) in items {
    if !movable(it.decl) {
      continue;
    }
    if let Some(fp) = fingerprint(v, it.decl) {
      map.entry(fp).or_default().push(i);
    }
  }
  map
}

/// Tokens a fingerprint needs before it can pair two declarations: below
/// this, `fn a() {}` and `fn b() {}` read the same, and a removal and an
/// unrelated addition would pass for a rename.
const MIN_FINGERPRINT_TOKENS: usize = 10;

pub fn fingerprint(v: &Version, d: &Declaration) -> Option<String> {
  if d.name.is_empty() {
    return None;
  }
  // The declared name only: blanking every token spelled like it would also
  // erase `obj.old` in `fn old()`, and pair `function old() { return
  // obj.old }` with an unrelated `function newer() { return obj.newer }`.
  // The tree says which token it is (in `Widget Widget(int n)` the first
  // `Widget` is the return type); without one, it is the first occurrence.
  let (text, blanked) = raw_fingerprint(v, d, name_range(v, d));
  let substance = match &v.tree {
    Some(_) => text.matches('\u{2}').count(),
    None => text.split_whitespace().count(),
  };
  if substance < MIN_FINGERPRINT_TOKENS {
    return None;
  }
  let blank = match &v.tree {
    Some(_) if blanked => text,
    Some(_) => text.replacen(&format!("\u{2}{}\u{1}", d.name), "\u{2}\u{1}", 1),
    None => text.replacen(&d.name, "", 1),
  };
  Some(blank)
}

/// A declaration's text, comments dropped, followed by each member's: a
/// type is recognised by what it holds, and a Rust type's methods live in
/// an `impl` outside its own span. The token at `blank` is left empty;
/// the flag says whether there was one to blank.
fn raw_fingerprint(v: &Version, d: &Declaration, blank: Option<(usize, usize)>) -> (String, bool) {
  let span = (d.start_byte, d.end_byte.min(v.src().len()));
  let (mut text, blanked) = match &v.tree {
    Some(g) => tokens_blanking(g.root(), span, &[], blank),
    None => (
      String::from_utf8_lossy(&v.src()[span.0.min(span.1)..span.1]).into_owned(),
      false,
    ),
  };
  for c in &d.children {
    if c.start_byte >= d.start_byte && c.end_byte <= d.end_byte {
      // Inside the span already.
      continue;
    }
    text.push('\u{3}');
    text.push_str(&c.kind.to_string());
    text.push(' ');
    text.push_str(&raw_fingerprint(v, c, None).0);
  }
  (text, blanked)
}

/// What changed between two versions of one declaration.
pub fn compare(bv: &Version, b: &Declaration, hv: &Version, h: &Declaration) -> Vec<Part> {
  let mut parts = Vec::new();
  if b.visibility != h.visibility {
    parts.push(Part::Vis);
  }
  // A rename is reported as one; the name inside the signature is not a
  // second change.
  let (bk, hk) = (sig_key(bv, b), sig_key(hv, h));
  let (bs, hs) = if b.name == h.name {
    (bk, hk)
  } else {
    (blank_name(&bk, &b.name), blank_name(&hk, &h.name))
  };
  if bs != hs {
    parts.push(Part::Sig);
  }
  if b.docs != h.docs {
    parts.push(Part::Docs);
  }
  let attrs = |d: &Declaration| -> Vec<String> { d.attrs.iter().map(|a| collapse(a)).collect() };
  if attrs(b) != attrs(h) {
    parts.push(Part::Attrs);
  }
  if b.bases != h.bases {
    parts.push(Part::Bases);
  }

  let b_own = own_ranges(bv, b);
  let h_own = own_ranges(hv, h);
  // A line ending is no change either, for a file with no syntax tree to
  // compare tokens on (SQL, Markdown) as for one with (#189).
  let raw_same =
    own_text(bv, &b_own).replace("\r\n", "\n") == own_text(hv, &h_own).replace("\r\n", "\n");
  if raw_same {
    return parts;
  }
  let tree = bv.has_tree() && hv.has_tree();
  let tokens_same = tree && own_tokens(bv, &b_own) == own_tokens(hv, &h_own);
  if tokens_same {
    // A type's own text is mostly the space between its members, which
    // moves whenever a member comes or goes; the member's row says so.
    let container = !b.children.is_empty() || !h.children.is_empty();
    if parts.is_empty() && !container {
      parts.push(Part::Format);
    }
    return parts;
  }
  if field_like(b.kind) {
    // The initializer, read with whitespace outside string literals
    // squeezed: a change to visibility alone must not read as a new value.
    let init = |v: &Version, d: &Declaration| match initializer(v, d) {
      Init::Tree { value, .. } => value.map(|t| squeeze(&t, true)).unwrap_or_default(),
      Init::Text => split_init(&own_text(v, &own_ranges(v, d))).1,
    };
    if init(bv, b) != init(hv, h) {
      parts.push(Part::Value);
    }
  } else {
    let body_changed = match (body_range(bv, b), body_range(hv, h)) {
      (Some(bb), Some(hb)) if tree => {
        let bx = exclusions(bv, b);
        let hx = exclusions(hv, h);
        tokens_in(bv, bb, &bx) != tokens_in(hv, hb, &hx)
      }
      // No body to compare on its own (a type, or a side without a tree):
      // what changed in the declaration's own text is its body unless the
      // signature or visibility already accounts for it.
      _ => !parts.iter().any(|p| matches!(p, Part::Sig | Part::Vis)),
    };
    if body_changed {
      parts.push(Part::Body);
    }
  }
  let explained = parts.iter().any(|p| *p != Part::Docs);
  if !explained && b.name == h.name {
    // The text changed in a way none of the parts above names (a keyword
    // the signature does not carry, a getter's code): still a change, never
    // "nothing". Nor is it the doc comment, which is no part of it (#365).
    // A new name alone is the rename itself, which the row's status says.
    parts.push(if field_like(b.kind) {
      Part::Value
    } else {
      Part::Body
    });
  }
  parts.sort();
  parts.dedup();
  parts
}

/// Kinds whose text is a name, a type and maybe an initializer.
pub fn field_like(k: DeclarationKind) -> bool {
  matches!(
    k,
    DeclarationKind::Field
      | DeclarationKind::EnumMember
      | DeclarationKind::Property
      | DeclarationKind::Indexer
      | DeclarationKind::Event
  )
}

/// The signature as an API: whitespace collapsed, the visibility keyword
/// left to its own part, and for a field-like declaration the initializer
/// left to `value` — a version bump is not a new signature.
pub fn sig_key(v: &Version, d: &Declaration) -> String {
  let mut sig = collapse(&d.signature);
  if !d.visibility.is_empty() {
    let vis = collapse(&d.visibility);
    if let Some(rest) = sig.strip_prefix(&format!("{vis} ")) {
      sig = rest.to_string();
    } else {
      sig = sig.replacen(&format!(" {vis} "), " ", 1);
    }
  }
  if field_like(d.kind) {
    sig = match initializer(v, d) {
      Init::Tree { head, .. } => head,
      Init::Text => split_init(&sig).0,
    };
  }
  sig
}

/// A field-like declaration's signature and initializer.
enum Init {
  /// Read off the syntax tree: the declaration's tokens before its `=`,
  /// comments and visibility left out (visibility is its own part), and
  /// its initializer's text when it has one.
  Tree { head: String, value: Option<String> },
  /// To be split off the text ([`split_init`]).
  Text,
}

/// In Rust, the declaration's own node says where its signature ends and
/// its initializer (`value`, after `=`) begins: a `const`, `static` or
/// enum variant may have one, a struct field has none, and no reading of
/// the text has to tell `Iterator <Item = u32>`, `[u8; 1 << 4]` or a
/// comment after `=` from the assignment. Elsewhere the text is split,
/// since an initializer sits under too many shapes of node to name one.
fn initializer(v: &Version, d: &Declaration) -> Init {
  if !v.is_rust() {
    return Init::Text;
  }
  let Some(item) = decl_node(v, d, |n| {
    matches!(
      n.kind().as_ref(),
      "const_item" | "static_item" | "enum_variant" | "field_declaration"
    )
  }) else {
    return Init::Text;
  };
  let r = item.range();
  let eq = item.children().find(|c| c.kind() == "=");
  // The head ends at `=`, or at the closing `;` of a declaration without
  // one, so `A` and `A = 0` have the same head.
  let semi = item.children().filter(|c| c.kind() == ";").last();
  let head_end = eq
    .as_ref()
    .or(semi.as_ref())
    .map_or(r.end, |c| c.range().start);
  let visibility: Vec<(usize, usize)> = item
    .children()
    .filter(|c| c.kind() == "visibility_modifier")
    .map(|c| (c.range().start, c.range().end))
    .collect();
  let value = eq
    .and_then(|_| item.field("value"))
    .map(|value| value.text().into_owned());
  Init::Tree {
    // The item is the root of its own tokens: no marker for it on either
    // side, whether or not the head spans all of it.
    head: tokens(item, (r.start, head_end), &visibility),
    value,
  }
}

/// The signature as printed: whitespace collapsed.
pub fn signature(d: &Declaration) -> String {
  collapse(&d.signature)
}

/// A signature with its declared name blanked and every other word kept:
/// the name is the last whole-word occurrence before the parameters, the
/// generics, a type or a value begin (`Widget \0(int n)` for `Widget
/// Widget(int n)`, `def \0(f)` for `def f(f)`), or else the first one.
fn blank_name(sig: &str, name: &str) -> String {
  if name.is_empty() {
    return sig.to_string();
  }
  let ident = |c: char| c.is_alphanumeric() || c == '_';
  let words: Vec<usize> = sig
    .match_indices(name)
    .map(|(i, _)| i)
    .filter(|&i| {
      !sig[..i].chars().next_back().is_some_and(ident)
        && !sig[i + name.len()..].chars().next().is_some_and(ident)
    })
    .collect();
  let head_end = sig
    .find(['(', '<', '[', ':', '=', '{'])
    .unwrap_or(sig.len());
  let Some(&at) = words
    .iter()
    .rev()
    .find(|&&i| i + name.len() <= head_end)
    .or(words.first())
  else {
    return sig.to_string();
  };
  format!("{}\u{0}{}", &sig[..at], &sig[at + name.len()..])
}

pub fn collapse(s: &str) -> String {
  s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `const X = 3` → (`const X`, `= 3`): split at the first `=` outside
/// brackets and string literals that is an assignment rather than part of
/// `==`, `=>`, `<=`, `>=` or `!=`. Both halves come back with whitespace
/// outside string literals squeezed. Not for Rust, whose initializer the
/// tree gives ([`initializer`]): every `'` here opens a string (`'a=b'` is
/// a TypeScript type).
pub fn split_init(text: &str) -> (String, String) {
  let chars: Vec<char> = text.chars().collect();
  let mut depth = 0i32;
  let mut quote: Option<char> = None;
  let mut i = 0;
  while i < chars.len() {
    let c = chars[i];
    if let Some(q) = quote {
      if c == '\\' {
        i += 2;
        continue;
      }
      if c == q {
        quote = None;
      }
      i += 1;
      continue;
    }
    match c {
      '"' | '`' | '\'' => quote = Some(c),
      '(' | '[' | '{' => depth += 1,
      ')' | ']' | '}' => depth -= 1,
      '=' if depth == 0 => {
        let prev = if i > 0 { chars[i - 1] } else { ' ' };
        let next = chars.get(i + 1).copied().unwrap_or(' ');
        if !matches!(
          prev,
          '=' | '<' | '>' | '!' | ':' | '+' | '-' | '*' | '/' | '%' | '&' | '|' | '^'
        ) && !matches!(next, '=' | '>')
        {
          let head: String = chars[..i].iter().collect();
          let tail: String = chars[i..].iter().collect();
          return (squeeze(&head, false), squeeze(&tail, false));
        }
      }
      _ => {}
    }
    i += 1;
  }
  (squeeze(text, false), String::new())
}

/// Where the character literal opening at `chars[i]` closes, if it is one.
fn char_literal_end(chars: &[char], i: usize) -> Option<usize> {
  match chars.get(i + 1)? {
    '\\' => {
      // `'\n'`, `'\''`, `'\u{…}'`: an escape, then the closing quote.
      let close = chars[i + 2..].iter().take(12).position(|c| *c == '\'')?;
      Some(i + 2 + close)
    }
    '\'' => None,
    _ => (chars.get(i + 2) == Some(&'\'')).then_some(i + 2),
  }
}

/// Collapse whitespace outside string literals; keep it inside them, where
/// it is part of the value. In Rust (`rust`) a `'` opens a character
/// literal only when it closes as one (`'x'`, `'\n'`); otherwise it is a
/// lifetime (`&'static str`), which a quote would swallow up to the next.
fn squeeze(s: &str, rust: bool) -> String {
  let chars: Vec<char> = s.chars().collect();
  let mut out = String::new();
  let mut quote: Option<char> = None;
  let mut pending_space = false;
  let mut i = 0;
  while i < chars.len() {
    let c = chars[i];
    i += 1;
    if let Some(q) = quote {
      out.push(c);
      if c == '\\' {
        if let Some(&n) = chars.get(i) {
          out.push(n);
          i += 1;
        }
      } else if c == q {
        quote = None;
      }
      continue;
    }
    if c.is_whitespace() {
      pending_space = !out.is_empty();
      continue;
    }
    if pending_space {
      out.push(' ');
      pending_space = false;
    }
    let opens = match c {
      '"' | '`' => true,
      '\'' => !rust || char_literal_end(&chars, i - 1).is_some(),
      _ => false,
    };
    if opens {
      quote = Some(c);
    }
    out.push(c);
  }
  out
}

/// Where a declaration's children start: their doc comments and attributes
/// belong to them, not to the declaration around them.
fn region_start(parent: &Declaration, child: &Declaration) -> usize {
  if child.doc_start_byte >= parent.start_byte && child.doc_start_byte <= child.start_byte {
    child.doc_start_byte
  } else {
    child.start_byte
  }
}

/// The byte ranges a declaration's own text excludes: its children (each
/// compared on its own) and what of its doc comment is a string in its span
/// (compared as `docs`): a docstring, or Elixir's `@doc` above a function.
fn exclusions(v: &Version, d: &Declaration) -> Vec<(usize, usize)> {
  let children = d.children.iter().map(|c| (region_start(d, c), c.end_byte));
  let mut ex: Vec<(usize, usize)> = children.collect();
  if d.docs_inside || d.doc_start_byte == d.start_byte {
    let end = d.end_byte.min(v.src().len());
    let span = v.src().get(d.start_byte..end).unwrap_or_default();
    let docs = docs_range(std::str::from_utf8(span).unwrap_or_default(), &d.docs);
    ex.extend(docs.map(|(s, e)| (d.start_byte + s, d.start_byte + e)));
  }
  ex.sort();
  ex
}

/// Where the lines `docs` stand in `text`, one below the other, with the breaks
/// between them (#367).
fn docs_range(text: &str, docs: &[String]) -> Option<(usize, usize)> {
  let mut lines = docs.iter().map(|d| d.trim()).filter(|d| !d.is_empty());
  let first = lines.next()?;
  text.match_indices(first).find_map(|(start, _)| {
    let mut rest = &text[start + first.len()..];
    for line in lines.clone() {
      rest = rest.trim_start().strip_prefix(line)?;
    }
    Some((start, text.len() - rest.len()))
  })
}

struct Own {
  span: (usize, usize),
  exclude: Vec<(usize, usize)>,
}

fn own_ranges(v: &Version, d: &Declaration) -> Own {
  let end = d.end_byte.min(v.src().len());
  Own {
    span: (d.start_byte.min(end), end),
    exclude: exclusions(v, d),
  }
}

/// The declaration's own text: its span minus the excluded ranges.
fn own_text(v: &Version, own: &Own) -> String {
  let src = v.src();
  let mut out = Vec::new();
  let mut at = own.span.0;
  for &(s, e) in &own.exclude {
    let (s, e) = (
      s.clamp(own.span.0, own.span.1),
      e.clamp(own.span.0, own.span.1),
    );
    if s > at {
      out.extend_from_slice(&src[at..s]);
    }
    at = at.max(e);
  }
  if at < own.span.1 {
    out.extend_from_slice(&src[at..own.span.1]);
  }
  String::from_utf8_lossy(&out).into_owned()
}

fn own_tokens(v: &Version, own: &Own) -> String {
  tokens_in(v, own.span, &own.exclude)
}

fn tokens_in(v: &Version, span: (usize, usize), exclude: &[(usize, usize)]) -> String {
  match &v.tree {
    Some(g) => tokens(g.root(), span, exclude),
    None => String::new(),
  }
}

/// The byte range of a declaration's `body` field, when the syntax tree
/// node the declaration was read from has one.
fn body_range(v: &Version, d: &Declaration) -> Option<(usize, usize)> {
  decl_field(v, d, "body")
}

/// The byte range of the token that is a declaration's name, when the tree
/// has one that spells it.
fn name_range(v: &Version, d: &Declaration) -> Option<(usize, usize)> {
  let (s, e) = decl_field(v, d, "name")?;
  (v.src().get(s..e) == Some(d.name.as_bytes())).then_some((s, e))
}

/// The byte range of `field` on the syntax tree node a declaration was
/// read from.
fn decl_field(v: &Version, d: &Declaration, field: &str) -> Option<(usize, usize)> {
  let r = decl_node(v, d, |n| n.field(field).is_some())?
    .field(field)?
    .range();
  Some((r.start, r.end))
}

/// The syntax tree node a declaration was read from that `pick` accepts.
/// The outermost node with the declaration's span can be a wrapper — a
/// decorated definition, an export, a file holding nothing else — and the
/// definition is inside it, ending where it ends.
fn decl_node<'v>(
  v: &'v Version,
  d: &Declaration,
  pick: impl Fn(&Node<'v, StrDoc<SupportLang>>) -> bool,
) -> Option<Node<'v, StrDoc<SupportLang>>> {
  let g = v.tree.as_ref()?;
  let mut node = g.root();
  loop {
    let r = node.range();
    if r.start == d.start_byte && r.end == d.end_byte {
      break;
    }
    let next = node
      .children()
      .find(|c| c.range().start <= d.start_byte && c.range().end >= d.end_byte)?;
    node = next;
  }
  loop {
    if pick(&node) {
      return Some(node);
    }
    let next = node
      .children()
      .find(|c| c.is_named() && c.range().end == d.end_byte)?;
    node = next;
  }
}

/// A syntax tree's text under `span`, outside `exclude`: leaf tokens in
/// order (`\u{2}text\u{1}`), each named inner node as a `(kind … )` marker,
/// comments dropped. Equal streams mean the code is the same up to
/// whitespace and comments — including indentation that moves a statement
/// in or out of a block, which changes the markers.
///
/// An explicit stack, not recursion: a generated file can nest deeper than
/// the call stack goes.
fn tokens<D: Doc>(root: Node<D>, span: (usize, usize), exclude: &[(usize, usize)]) -> String {
  tokens_blanking(root, span, exclude, None).0
}

/// [`tokens`], with the leaf at `blank` left empty; the flag says whether
/// a leaf sat exactly there.
fn tokens_blanking<D: Doc>(
  root: Node<D>,
  span: (usize, usize),
  exclude: &[(usize, usize)],
  blank: Option<(usize, usize)>,
) -> (String, bool) {
  let mut blanked = false;
  enum Frame<'r, D: Doc> {
    Enter(Node<'r, D>),
    Exit,
  }
  enum Tok {
    Leaf(String),
    Open(String),
    Close,
    /// A member cut out of the declaration's own text.
    Cut,
  }
  let mut toks: Vec<Tok> = Vec::new();
  // The root starts where the first declaration of a file starts; a marker
  // for it would make the same function read differently at the top of a
  // file and further down.
  let root_range = root.range();
  let root_kind = root.kind().into_owned();
  let mut stack = vec![Frame::Enter(root)];
  while let Some(frame) = stack.pop() {
    let n = match frame {
      Frame::Exit => {
        toks.push(Tok::Close);
        continue;
      }
      Frame::Enter(n) => n,
    };
    let r = n.range();
    if r.end <= span.0 || r.start >= span.1 {
      continue;
    }
    if exclude.iter().any(|&(s, e)| r.start >= s && r.end <= e) {
      toks.push(Tok::Cut);
      continue;
    }
    let kind = n.kind();
    if kind.contains("comment") {
      continue;
    }
    if n.is_leaf() {
      if r.start >= span.0 && r.end <= span.1 {
        if blank == Some((r.start, r.end)) {
          blanked = true;
          toks.push(Tok::Leaf(String::new()));
        } else {
          // With `\r\n` read as `\n`, so a token holding a line end (a
          // docstring, a multi-line string) reads the same in a CRLF file,
          // as `git diff --ignore-cr-at-eol` reads it (#189). A lone `\r` is
          // part of the value and stays: adding one to a string is an edit.
          toks.push(Tok::Leaf(n.text().replace("\r\n", "\n")));
        }
      }
      continue;
    }
    let inside = r.start >= span.0 && r.end <= span.1;
    let is_root = r == root_range && kind == root_kind.as_str();
    if n.is_named() && inside && !is_root {
      toks.push(Tok::Open(kind.into_owned()));
      stack.push(Frame::Exit);
    }
    let children: Vec<Node<D>> = n.children().collect();
    for c in children.into_iter().rev() {
      stack.push(Frame::Enter(c));
    }
  }

  // A separator is dropped only where it says nothing the rest of the tree
  // does not: right after a member cut out of the text (the comma between
  // two fields moves whenever a field comes or goes) and before a closing
  // bracket (a trailing comma is formatting). Any other one stays — the
  // comma that is all a JavaScript array hole (`[1, , 3]`) is made of.
  let closes = |t: Option<&Tok>| matches!(t, Some(Tok::Leaf(x)) if matches!(x.as_str(), ")" | "]" | "}" | ">"));
  let mut out = String::new();
  for (i, t) in toks.iter().enumerate() {
    match t {
      Tok::Leaf(x) if x == "," || x == ";" => {
        let after_cut = toks[..i]
          .iter()
          .rev()
          .find(|t| !matches!(t, Tok::Close))
          .is_some_and(|t| matches!(t, Tok::Cut));
        let before_close = closes(
          toks[i + 1..]
            .iter()
            .find(|t| !matches!(t, Tok::Close | Tok::Cut)),
        );
        if after_cut || before_close {
          continue;
        }
        out.push('\u{2}');
        out.push_str(x);
        out.push('\u{1}');
      }
      Tok::Leaf(x) => {
        out.push('\u{2}');
        out.push_str(x);
        out.push('\u{1}');
      }
      Tok::Open(k) => {
        out.push('(');
        out.push_str(k);
        out.push(' ');
      }
      Tok::Close => out.push(')'),
      Tok::Cut => {}
    }
  }
  (out, blanked)
}

/// Lines (inclusive, 1-based) some declaration covers, its doc comment and
/// attributes included.
pub fn covered_lines(v: &Version) -> Vec<(usize, usize)> {
  let mut out = Vec::new();
  let mut stack: Vec<&Declaration> = v.result.declarations.iter().collect();
  while let Some(d) = stack.pop() {
    let start = if d.doc_start_byte <= d.start_byte && (!d.docs.is_empty() || !d.attrs.is_empty()) {
      v.line_of(d.doc_start_byte)
    } else {
      d.start_line
    };
    out.push((start.min(d.start_line), d.end_line));
    stack.extend(d.children.iter());
  }
  out.sort();
  out
}

/// `changed` minus `covered` and minus blank lines, as inclusive ranges: a
/// blank line between two new functions says nothing.
pub fn uncovered(
  changed: &[(usize, usize)],
  covered: &[(usize, usize)],
  blank: impl Fn(usize) -> bool,
) -> Vec<(usize, usize)> {
  let mut out: Vec<(usize, usize)> = Vec::new();
  for &(s, e) in changed {
    let mut line = s;
    while line <= e {
      let inside = covered.iter().any(|&(cs, ce)| cs <= line && line <= ce);
      if !inside && !blank(line) {
        match out.last_mut() {
          Some(last) if last.1 + 1 == line => last.1 = line,
          _ => out.push((line, line)),
        }
      }
      line += 1;
    }
  }
  out
}

/// The calls in `v` by the line they start at, each with what it calls and whether the
/// `hunks` changed it: in any line up to the end of its arguments, but those inside the body
/// of a function there. A change in a test is none of the `describe(…)` around it.
pub fn changed_calls(v: &Version, hunks: &[Hunk]) -> HashMap<usize, Vec<(String, bool)>> {
  let Some(tree) = &v.tree else {
    return HashMap::new();
  };
  // Each line counts twice, so that what is gone between two of them has a place too.
  let (mut changed, mut shift) = (Vec::new(), 0);
  let count = |lines: Option<(usize, usize)>| {
    lines.map_or(0, |(first, last)| last as isize + 1 - first as isize)
  };
  for h in hunks {
    let gone_at = h
      .base
      .map_or(0, |(first, _)| 2 * (first as isize + shift) - 1);
    let lines = h
      .head
      .map(|(first, last)| (2 * first as isize, 2 * last as isize));
    changed.push(lines.unwrap_or((gone_at, gone_at)));
    shift += count(h.head) - count(h.base);
  }
  type Bytes = std::ops::Range<usize>;
  let (mut calls, mut bodies) = (Vec::<(usize, Bytes, String)>::new(), Vec::<Bytes>::new());
  crate::adapters::base::walk_preorder(&tree.root(), |n| {
    bodies.extend(n.field("body").map(|b| b.range()));
    let call = |a: Node<_>| (n.range().start, a.range(), called_name(n));
    calls.extend(n.field("arguments").map(call));
    true
  });
  bodies.sort_by_key(|b| b.start);
  let line = |byte: usize| 2 * v.line_of(byte) as isize;
  let mut out: HashMap<usize, Vec<(String, bool)>> = HashMap::new();
  for (start, arguments, name) in calls {
    let (mut from, mut is_changed) = (start, false);
    while from < arguments.end && !is_changed {
      // The call can be the body of a function itself: `() => total(1)`.
      let body = bodies.get(bodies.partition_point(|b| b.start <= from));
      let body = body.filter(|b| b.start < arguments.end);
      let to = body.map_or(arguments.end, |b| b.start);
      let (first, last) = (line(from), line(to));
      is_changed = changed.iter().any(|(s, e)| *s <= last && first <= *e);
      from = body.map_or(to, |b| b.end.max(to + 1));
    }
    let at = out.entry(v.line_of(start)).or_default();
    at.push((name, is_changed));
  }
  out
}

/// The name of what the call `n` calls, `add` of `cart.add(1)`, or none.
fn called_name<D: Doc>(n: &Node<D>) -> String {
  const PARTS: [&str; 7] = [
    "function",
    "constructor",
    "method",
    "property",
    "attribute",
    "field",
    "name",
  ];
  let mut n = n.clone();
  while let Some(part) = PARTS.iter().find_map(|part| n.field(part)) {
    n = part;
  }
  match n.is_leaf() {
    true => n.text().to_string(),
    false => String::new(),
  }
}

/// The calls a declaration makes that can name another declaration of the
/// project: free calls, constructions, and calls on a type, a path or
/// `self` (`Store::new`, `self.flush`). A method on a local value
/// (`line.find`), a parameter (`cb()`) or a macro (`format!`) is left out:
/// those are the language's own and would bury the rest.
pub fn calls_of(d: &Declaration) -> Vec<String> {
  use crate::core::{CallKind, ReceiverScope};
  // `crate::` (a line) `store` is the path `crate::store`.
  let trimmed = |r: &str, mark: &str| r.split(mark).map(str::trim).collect::<Vec<_>>().join(mark);
  let on_one_line = |r: &str| trimmed(&trimmed(r, "::"), ".");
  let plain = |r: &str| {
    r.len() <= 40
      && r
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '_' | ':' | '.'))
  };
  let mut v: Vec<String> = d
    .calls
    .iter()
    .filter(|c| c.kind != CallKind::Macro && c.receiver_scope != ReceiverScope::Own)
    .filter_map(
      |c| match c.receiver.as_deref().map(on_one_line).as_deref() {
        None | Some("") => Some(c.name.clone()),
        Some(r) if matches!(r, "self" | "Self" | "this" | "super") => {
          Some(format!("{r}.{}", c.name))
        }
        Some(r)
          if plain(r) && (r.contains("::") || r.chars().next().is_some_and(char::is_uppercase)) =>
        {
          Some(format!("{r}::{}", c.name))
        }
        _ => None,
      },
    )
    .collect();
  v.sort();
  v.dedup();
  v
}

/// Every declaration under `d`, `d` excluded.
pub fn descendants(d: &Declaration) -> usize {
  d.children.iter().map(|c| 1 + descendants(c)).sum()
}

#[cfg(test)]
mod tests {
  use super::*;

  fn v(path: &str, src: &str) -> Version {
    Version::parse(path, src.as_bytes().to_vec()).unwrap()
  }

  fn parts_of(path: &str, before: &str, after: &str, name: &str) -> Vec<&'static str> {
    let (b, h) = (v(path, before), v(path, after));
    let m = match_file(Some(&b), Some(&h));
    let p = m
      .pairs
      .iter()
      .find(|p| p.head.decl.name == name)
      .unwrap_or_else(|| panic!("{name} not paired"));
    p.parts.iter().map(|p| p.as_str()).collect()
  }

  #[test]
  fn a_body_edit_is_body_and_a_reformat_is_format() {
    let before = "fn f(a: u32) -> u32 {\n  a + 1\n}\n";
    assert_eq!(
      parts_of("x.rs", before, "fn f(a: u32) -> u32 {\n  a + 2\n}\n", "f"),
      ["body"]
    );
    assert_eq!(
      parts_of(
        "x.rs",
        before,
        "fn f(a: u32) -> u32 {\n      a   +   1 // why\n}\n",
        "f"
      ),
      ["format"]
    );
    assert_eq!(
      parts_of("x.rs", before, "fn f(a: u64) -> u32 {\n  a + 1\n}\n", "f"),
      ["sig"]
    );
    assert_eq!(
      parts_of(
        "x.rs",
        before,
        "pub fn f(a: u32) -> u32 {\n  a + 1\n}\n",
        "f"
      ),
      ["vis"]
    );
    assert_eq!(
      parts_of(
        "x.rs",
        before,
        "/// Adds one.\nfn f(a: u32) -> u32 {\n  a + 1\n}\n",
        "f"
      ),
      ["docs"]
    );
  }

  #[test]
  fn the_body_is_found_inside_a_node_that_wraps_the_declaration() {
    // A file holding one declaration and no trailing newline: the root has
    // the declaration's span.
    assert_eq!(
      parts_of(
        "x.rs",
        "fn f(a: u32) -> u32 {\n  g(a)\n}",
        "fn f(a: u32, b: u32) -> u32 {\n  h(a, b)\n}",
        "f"
      ),
      ["sig", "body"]
    );
    // A decorated definition, read from the decorator on.
    assert_eq!(
      parts_of(
        "x.py",
        "@d\ndef f(a):\n    return g(a)\n",
        "@d\ndef f(a, b):\n    return h(a, b)\n",
        "f"
      ),
      ["sig", "body"]
    );
  }

  #[test]
  fn a_python_dedent_that_moves_a_statement_is_not_format() {
    let before = "def f(a):\n    if a:\n        g()\n        h()\n";
    let after = "def f(a):\n    if a:\n        g()\n    h()\n";
    assert_eq!(parts_of("x.py", before, after, "f"), ["body"]);
  }

  #[test]
  fn a_constant_bump_is_a_value_not_a_signature() {
    assert_eq!(
      parts_of(
        "x.ts",
        "export const VERSION = \"4.7.1\";\n",
        "export const VERSION = \"4.7.2\";\n",
        "VERSION"
      ),
      ["value"]
    );
    assert_eq!(
      parts_of(
        "x.rs",
        "pub const N: u32 = 1;\n",
        "pub const N: u64 = 1;\n",
        "N"
      ),
      ["sig"]
    );
    // Whitespace inside a string is part of the value.
    assert_eq!(
      parts_of(
        "x.ts",
        "export const S = \"a b\";\n",
        "export const S = \"a  b\";\n",
        "S"
      ),
      ["value"]
    );
  }

  #[test]
  fn a_member_change_is_the_members_row_not_the_types() {
    let before = "pub struct S {\n  pub a: u32,\n}\n";
    let after = "pub struct S {\n  pub a: u32,\n  pub b: u32,\n}\n";
    let (b, h) = (v("x.rs", before), v("x.rs", after));
    let m = match_file(Some(&b), Some(&h));
    let s = m.pairs.iter().find(|p| p.head.decl.name == "S").unwrap();
    assert!(s.parts.is_empty(), "{:?}", s.parts);
    assert_eq!(m.added.len(), 1);
    assert_eq!(m.added[0].qualified_name(), "S.b");
  }

  #[test]
  fn a_renamed_function_pairs_by_its_text() {
    let before = "fn old_name(a: u32) -> u32 {\n  let b = a * 2;\n  b + 1\n}\n";
    let after = "fn new_name(a: u32) -> u32 {\n  let b = a * 2;\n  b + 1\n}\n";
    let (b, h) = (v("x.rs", before), v("x.rs", after));
    let m = match_file(Some(&b), Some(&h));
    assert!(m.added.is_empty() && m.removed.is_empty());
    assert!(m.pairs[0].renamed);
    assert!(m.pairs[0].parts.is_empty(), "{:?}", m.pairs[0].parts);
  }

  #[test]
  fn a_function_at_the_top_of_a_file_reads_as_it_does_further_down() {
    let f = "fn f(a: u32) -> u32 {\n  a + 1\n}\n";
    let (b, h) = (v("x.rs", f), v("x.rs", &format!("fn g() {{}}\n\n{f}")));
    let m = match_file(Some(&b), Some(&h));
    let p = m.pairs.iter().find(|p| p.head.decl.name == "f").unwrap();
    assert!(p.parts.is_empty(), "{:?}", p.parts);
  }

  #[test]
  fn tiny_look_alikes_never_pair() {
    let (b, h) = (v("x.rs", "fn doomed() {}\n"), v("x.rs", "fn fresh() {}\n"));
    let m = match_file(Some(&b), Some(&h));
    assert_eq!((m.removed.len(), m.added.len()), (1, 1));
  }

  #[test]
  fn overloads_pair_by_signature_before_order() {
    let before = "class A {\n  void f(int a) { a(); }\n  void f(String s) { s(); }\n}\n";
    let after =
      "class A {\n  void f(long x) { }\n  void f(int a) { a(); }\n  void f(String s) { s(); }\n}\n";
    let (b, h) = (v("A.java", before), v("A.java", after));
    let m = match_file(Some(&b), Some(&h));
    let changed: Vec<String> = m
      .pairs
      .iter()
      .filter(|p| !p.parts.is_empty())
      .map(|p| {
        format!(
          "{} {:?} {:?}",
          p.head.decl.signature, p.base.decl.signature, p.parts
        )
      })
      .collect();
    assert!(
      changed.is_empty(),
      "no existing overload changed: {changed:?}"
    );
    assert_eq!(m.added.len(), 1);
    assert!(m.added[0].decl.signature.contains("long"));
  }

  #[test]
  fn a_lifetime_is_not_a_quote() {
    assert_eq!(
      parts_of(
        "x.rs",
        "const C: char = 'x';\n",
        "const C: char = 'y';\n",
        "C"
      ),
      ["value"]
    );
    assert_eq!(
      parts_of(
        "x.rs",
        "pub const N: &'static str = \"1\";\n",
        "pub const N: &'static str = \"2\";\n",
        "N"
      ),
      ["value"]
    );
  }

  #[test]
  fn a_javascript_array_hole_is_not_formatting() {
    assert_eq!(
      parts_of(
        "x.js",
        "function f() {\n  return [1, , 3];\n}\n",
        "function f() {\n  return [1, 3];\n}\n",
        "f"
      ),
      ["body"]
    );
    // A trailing comma still is.
    assert_eq!(
      parts_of(
        "x.js",
        "function f() {\n  return [1, 3];\n}\n",
        "function f() {\n  return [\n    1,\n    3,\n  ];\n}\n",
        "f"
      ),
      ["format"]
    );
  }

  #[test]
  fn a_property_spelled_like_the_name_does_not_make_a_rename() {
    let before = "function old() {\n  return obj.old + 1 + 2 + 3;\n}\n";
    let after = "function newer() {\n  return obj.newer + 1 + 2 + 3;\n}\n";
    let (b, h) = (v("x.js", before), v("x.js", after));
    let m = match_file(Some(&b), Some(&h));
    assert_eq!((m.removed.len(), m.added.len()), (1, 1));
  }

  #[test]
  fn an_associated_type_binding_is_part_of_the_type() {
    let c =
      |ty: &str, init: &str| format!("const N: Option<Box<dyn Iterator<Item = {ty}>>> = {init};\n");
    assert_eq!(
      parts_of("x.rs", &c("u32", "None"), &c("u64", "None"), "N"),
      ["sig"]
    );
    assert_eq!(
      parts_of(
        "x.rs",
        &c("u32", "None"),
        &c("u32", "Some(Box::new(None.into_iter()))"),
        "N"
      ),
      ["value"]
    );
    assert_eq!(
      parts_of(
        "x.rs",
        "const F: fn(u32) -> u32 = f;\n",
        "const F: fn(u32) -> u32 = g;\n",
        "F"
      ),
      ["value"]
    );
  }

  #[test]
  fn a_rename_blanks_the_name_and_nothing_spelled_like_it() {
    let pair = |path: &str, before: &str, after: &str, name: &str| {
      let (b, h) = (v(path, before), v(path, after));
      let m = match_file(Some(&b), Some(&h));
      let p = m
        .pairs
        .iter()
        .find(|p| p.head.decl.name == name)
        .unwrap_or_else(|| panic!("{name} not paired: {:?}", m.added.len()));
      (
        p.renamed,
        p.parts.iter().map(|p| p.as_str()).collect::<Vec<_>>(),
      )
    };
    // The first `Widget` is the return type, not the name.
    assert_eq!(
      pair(
        "A.java",
        "class A {\n  Widget Widget(int n) {\n    return new Widget(n + 1);\n  }\n}\n",
        "class A {\n  Widget build(int n) {\n    return new Widget(n + 1);\n  }\n}\n",
        "build"
      ),
      (true, vec![])
    );
    // The parameter shares the function's name; only the name is blanked.
    assert_eq!(
      pair(
        "x.py",
        "def f(f):\n    return f + f * 2 - 7\n",
        "def g(f):\n    return f + f * 2 - 7\n",
        "g"
      ),
      (true, vec![])
    );
  }

  #[test]
  fn a_test_attribute_is_one_that_makes_a_test() {
    for yes in [
      "#[test]",
      "#[tokio::test(flavor = \"multi_thread\")]",
      "#[cfg(test)]",
      "#[cfg(all(test, unix))]",
      "#[cfg(all(unix, any(windows, unix), test))]",
      "@Test",
      "@org.junit.jupiter.api.Test",
      "[Test]",
    ] {
      assert!(attr_marks_test(yes), "{yes}");
    }
    for no in [
      "#[cfg(not(test))]",
      "#[cfg(any(test, feature = \"x\"))]",
      "#[cfg(all(any(unix, test, windows)))]",
      "#[cfg(all(unix, not(test)))]",
      "#[cfg_attr(test, derive(Debug))]",
      "#[doc = \"a test helper\"]",
      "#[test_case(1)]",
      "@pytest.fixture",
    ] {
      assert!(!attr_marks_test(no), "{no}");
    }
  }

  #[test]
  fn a_comment_before_a_rust_initializer_leaves_it_a_value() {
    let c = |n: u32| format!("const N: u32 = /* units */ {n};\n");
    assert_eq!(parts_of("x.rs", &c(1), &c(2), "N"), ["value"]);
    // A comment alone is formatting, wherever it sits.
    assert_eq!(
      parts_of("x.rs", "const N: u32 = 1;\n", &c(1), "N"),
      ["format"]
    );
    assert_eq!(
      parts_of(
        "x.rs",
        "const N: u32 = 1;\n",
        "const N: /* t */ u32 = 1;\n",
        "N"
      ),
      ["format"]
    );
    // Visibility is its own part, not a new signature.
    assert_eq!(
      parts_of(
        "x.rs",
        "const N: u32 = 1;\n",
        "pub const N: u32 = 1;\n",
        "N"
      ),
      ["vis"]
    );
  }

  #[test]
  fn a_rust_value_added_or_dropped_is_a_value() {
    let without = "enum E {\n  A,\n  B,\n}\n";
    let with = "enum E {\n  A = 0,\n  B,\n}\n";
    assert_eq!(parts_of("x.rs", without, with, "A"), ["value"]);
    assert_eq!(parts_of("x.rs", with, without, "A"), ["value"]);
  }

  #[test]
  fn a_shift_in_a_rust_type_is_not_a_generic() {
    let c = |len: &str, init: &str| format!("const BUF: [u8; {len}] = {init};\n");
    assert_eq!(
      parts_of(
        "x.rs",
        &c("1 << 4", "[0; 16]"),
        &c("1 << 4", "[1; 16]"),
        "BUF"
      ),
      ["value"]
    );
    assert_eq!(
      parts_of(
        "x.rs",
        &c("1 << 4", "[0; 16]"),
        &c("1 << 5", "[0; 16]"),
        "BUF"
      ),
      ["sig"]
    );
    // Spaced generics are generics too, and a field has no initializer.
    let n =
      |item: &str| format!("pub const N: Option <Box<dyn Iterator <Item = {item}>>> = None;\n");
    assert_eq!(parts_of("x.rs", &n("u32"), &n("u64"), "N"), ["sig"]);
    let s = |item: &str| {
      format!("pub struct S<'a> {{\n  pub iter: &'a mut dyn Iterator <Item = {item}>,\n}}\n")
    };
    assert_eq!(parts_of("x.rs", &s("u32"), &s("u64"), "iter"), ["sig"]);
  }

  #[test]
  fn a_quoted_type_outside_rust_is_a_signature() {
    // A TypeScript string literal type holding `=`: a changed type, not a
    // changed value.
    assert_eq!(
      parts_of(
        "x.ts",
        "class A {\n  x: 'a=b';\n}\n",
        "class A {\n  x: 'a=c';\n}\n",
        "x"
      ),
      ["sig"]
    );
  }

  #[test]
  fn split_init_finds_the_assignment() {
    assert_eq!(split_init("pub const X: u32 = 3").0, "pub const X: u32");
    assert_eq!(
      split_init("x: Map<A, B> = make(a == b)").1,
      "= make(a == b)"
    );
    assert_eq!(split_init("const S = \"a = b\"").1, "= \"a = b\"");
    assert_eq!(split_init("pub x: u32").1, "");
    // Outside Rust a `'` always opens a string, however long.
    assert_eq!(split_init("x: 'a=b' = 'a=b'").1, "= 'a=b'");
    assert_eq!(split_init("x: 'a  b'").0, "x: 'a  b'");
  }

  #[test]
  fn uncovered_keeps_lines_outside_every_declaration() {
    assert_eq!(
      uncovered(&[(1, 5), (9, 9)], &[(2, 3)], |_| false),
      vec![(1, 1), (4, 5), (9, 9)]
    );
    assert_eq!(uncovered(&[(1, 5)], &[], |l| l == 4), vec![(1, 3), (5, 5)]);
  }
}
