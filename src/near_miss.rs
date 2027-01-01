//! Near misses: the declared names that are almost what was typed (#297).
//!
//! A rejected symbol already says that nothing matched. What it could not
//! say is which name the caller most likely meant, so the next move was a
//! `map` or `search` call to find a name one keystroke or one naming
//! convention away. The candidates here are names the command has just
//! read, so a suggestion is evidence, not a guess. That is the same rule
//! [`crate::path_repair`] follows for a path.
//!
//! A suggestion never replaces the answer: the command still refuses (exit
//! 2), and the names ride on its hint. A fuzzy match taken in silence would
//! answer a question nobody asked.
//!
//! Near means one of:
//!
//! - the same name once case, `_` and `-` are ignored (`Run_Impact`,
//!   `runImpact` and `run-impact` all name `run_impact`);
//! - a few edits apart, a transposition counting as one (`run_impcat`),
//!   with the budget growing with the name: none below four characters,
//!   where nearly every name is one edit from another.
//!
//! A dotted query is near a declaration when every part is near the
//! matching segment of its trail. When no trail is, but the last part names
//! a declaration exactly, the qualified forms it is declared under are
//! offered instead: the caller had the name and guessed the wrong type.

use std::collections::{BTreeSet, HashMap};

/// Most suggestions shown. Past a handful the list is a search result, not
/// a repair; the hint says how many there were.
const MAX_SHOWN: usize = 5;

/// What a rejected name could have been, closest first.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Suggestions {
  /// At most [`MAX_SHOWN`], each spelled so it can be pasted back.
  pub names: Vec<String>,
  /// How many there were before the cap.
  pub total: usize,
  /// Set when nothing was near and the names are the qualified forms the
  /// query's last part is declared under: holds that part.
  pub declared_as: Option<String>,
}

impl Suggestions {
  pub fn is_empty(&self) -> bool {
    self.names.is_empty()
  }

  /// The hint line, or `None` when there is nothing to suggest.
  pub fn line(&self) -> Option<String> {
    if self.names.is_empty() {
      return None;
    }
    let list = self
      .names
      .iter()
      .map(|n| format!("`{n}`"))
      .collect::<Vec<_>>()
      .join(", ");
    let more = if self.total > self.names.len() {
      format!(" ({} of {} shown)", self.names.len(), self.total)
    } else {
      String::new()
    };
    Some(match &self.declared_as {
      Some(last) => format!("`{last}` is declared as {list}{more}"),
      None if self.names.len() == 1 => format!("Did you mean {list}?"),
      None => format!("Did you mean one of {list}{more}?"),
    })
  }
}

/// The hint lines for several rejected names, each prefixed with the name
/// it is for when there is more than one. `None` when no name has one.
pub fn lines(per_name: &[(String, Suggestions)]) -> Option<String> {
  let prefix = per_name.len() > 1;
  let out: Vec<String> = per_name
    .iter()
    .filter_map(|(name, s)| {
      let line = s.line()?;
      Some(if prefix {
        format!("{name}: {line}")
      } else {
        line
      })
    })
    .collect();
  (!out.is_empty()).then(|| out.join("\n"))
}

/// Every suggested name, in order, for the `suggestions` array of an
/// `ast-bro.error.v1` envelope.
pub fn all_names(per_name: &[(String, Suggestions)]) -> Vec<String> {
  let mut out: Vec<String> = Vec::new();
  for name in per_name.iter().flat_map(|(_, s)| &s.names) {
    if !out.contains(name) {
      out.push(name.clone());
    }
  }
  out
}

/// Suggestions among `pairs` of the text to compare `typed` with and the
/// name to suggest for it, where the same text counts too: for a spelling
/// the lookup cannot take as typed, whose equal is still worth naming.
pub fn rank_whole<'a>(
  typed: &str,
  pairs: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Suggestions {
  let t = Typed::new(typed);
  let mut near: HashMap<String, usize> = HashMap::new();
  for (compare, name) in pairs {
    if let Some(d) = t.distance(compare) {
      let slot = near.entry(name.to_string()).or_insert(d);
      *slot = (*slot).min(d);
    }
  }
  closest(near, None)
}

/// `near`'s names closest first (then shorter, then in order), at most
/// [`MAX_SHOWN`], with how many there were.
fn closest(near: HashMap<String, usize>, declared_as: Option<String>) -> Suggestions {
  let mut ranked: Vec<(String, usize)> = near.into_iter().collect();
  ranked.sort_by(|(a, x), (b, y)| x.cmp(y).then(a.len().cmp(&b.len())).then(a.cmp(b)));
  Suggestions {
    total: ranked.len(),
    names: ranked.into_iter().take(MAX_SHOWN).map(|(n, _)| n).collect(),
    declared_as,
  }
}

/// Whether `name` is near `typed`, or the same name.
pub fn is_near(typed: &str, name: &str) -> bool {
  Typed::new(typed).distance(name).is_some()
}

/// [`lines`] folded onto the end of a one-line note, or nothing.
pub fn note_suffix(per_name: &[(String, Suggestions)]) -> String {
  lines(per_name)
    .map(|l| format!("; {}", l.replace('\n', "; ")))
    .unwrap_or_default()
}

/// A name with case, `_` and `-` set aside: the key two spellings of one
/// name share.
pub fn loose_key(s: &str) -> String {
  s.chars()
    .filter(|c| *c != '_' && *c != '-')
    .flat_map(char::to_lowercase)
    .collect()
}

/// Suggestions for `typed`, a dotted or native-namespaced query as `show`
/// and the call graph split it, among `trails`: each declaration's name and
/// the names it is nested in, outermost first.
///
/// Tries the dotted split first and, when `typed` carries `::` or `\`, also
/// tries splitting on native namespace separators so both single-segment
/// names holding `::` (`operator std::string`, `impl_a::Foo`, Ruby `X::Y`)
/// and native namespace paths (`Geo::Core::Widget`, `App\Billing\Invoice`)
/// produce suggestions.
pub fn suggest<T, S>(typed: &str, trails: impl IntoIterator<Item = T>) -> Suggestions
where
  T: AsRef<[S]>,
  S: AsRef<str>,
{
  let dotted: Vec<&str> = typed.split('.').collect();
  if !(typed.contains("::") || typed.contains('\\')) {
    return suggest_parts(&dotted, trails);
  }
  let native: Vec<&str> = crate::core::qualified_segments(typed)
    .filter(|s| !s.is_empty())
    .collect();
  if native.is_empty() || native == dotted {
    return suggest_parts(&dotted, trails);
  }
  let trails: Vec<T> = trails.into_iter().collect();
  let (d_sugg, d_score) = suggest_parts_scored(&dotted, &trails);
  let (n_sugg, n_score) = suggest_parts_scored(&native, &trails);
  match (d_score, n_score) {
    (Some(ds), Some(ns)) if ns < ds => n_sugg,
    (Some(_), _) => d_sugg,
    (None, Some(_)) => n_sugg,
    (None, None) => {
      if !d_sugg.is_empty() {
        d_sugg
      } else {
        n_sugg
      }
    }
  }
}

/// [`suggest`] for a query already split into parts. A query compared
/// whole, such as an explicit qualified name, is one part.
pub fn suggest_parts<T, S>(parts: &[&str], trails: impl IntoIterator<Item = T>) -> Suggestions
where
  T: AsRef<[S]>,
  S: AsRef<str>,
{
  suggest_parts_scored(parts, trails).0
}

fn suggest_parts_scored<T, S>(
  parts: &[&str],
  trails: impl IntoIterator<Item = T>,
) -> (Suggestions, Option<usize>)
where
  T: AsRef<[S]>,
  S: AsRef<str>,
{
  let typed: Vec<Typed> = parts.iter().map(|p| Typed::new(p)).collect();
  let Some(last) = parts.last() else {
    return (Suggestions::default(), None);
  };
  let k = parts.len();
  let mut near: HashMap<String, usize> = HashMap::new();
  let mut declared: BTreeSet<String> = BTreeSet::new();

  for trail in trails {
    let trail = trail.as_ref();
    let n = trail.len();
    if n == 0 {
      continue;
    }
    if n >= k {
      let tail = &trail[n - k..];
      let score = typed
        .iter()
        .zip(tail)
        .try_fold(0usize, |acc, (t, s)| Some(acc + t.distance(s.as_ref())?));
      // Zero is an exact match, which the lookup itself would have found.
      if let Some(score) = score.filter(|s| *s > 0) {
        let name = join(tail);
        let slot = near.entry(name).or_insert(score);
        *slot = (*slot).min(score);
      }
    }
    if k > 1 && trail[n - 1].as_ref() == *last {
      declared.insert(join(&trail[n - k.min(n)..]));
    }
  }

  if !near.is_empty() {
    let best = near.values().copied().min();
    return (closest(near, None), best);
  }
  if declared.is_empty() {
    return (Suggestions::default(), None);
  }
  (
    closest(
      declared.into_iter().map(|n| (n, 0)).collect(),
      Some(last.to_string()),
    ),
    None,
  )
}

fn join<S: AsRef<str>>(segments: &[S]) -> String {
  segments
    .iter()
    .map(AsRef::as_ref)
    .collect::<Vec<_>>()
    .join(".")
}

/// Whether a file's text holds a word near one of the typed names, which
/// it must for a declaration in it to be suggested: every plain name a
/// declaration takes appears in its file as a whole word. Lets the search
/// for suggestions parse only those files, as `show`'s own text test does
/// for an answer (#298).
pub struct Probe {
  names: Vec<Typed>,
}

impl Probe {
  /// For the last parts of the rejected names.
  pub fn new(names: &[&str]) -> Self {
    Self {
      names: names.iter().map(|n| Typed::new(n)).collect(),
    }
  }

  pub fn in_text(&self, text: &str) -> bool {
    let word_char = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let near_word = text
      .split(|c: char| !word_char(c))
      .filter(|word| !word.is_empty())
      .any(|word| {
        // `$total` may be declared as `total`, or the other way round.
        let bare = word.trim_start_matches('$');
        self
          .names
          .iter()
          .any(|n| n.near(word) || (bare.len() < word.len() && n.near(bare)))
      });
    // A quoted name may hold a `-` (`'run-impact'() {}`): a run joined by
    // hyphens is a word too, beside the pieces it splits into.
    near_word
      || text
        .split(|c: char| !(word_char(c) || c == '-'))
        .filter(|run| run.contains('-'))
        .any(|run| self.names.iter().any(|n| n.near(run)))
  }
}

/// One typed part, with what comparing it needs worked out once.
struct Typed {
  raw: String,
  loose: Vec<char>,
  budget: usize,
}

impl Typed {
  fn new(raw: &str) -> Self {
    let loose: Vec<char> = loose_key(raw).chars().collect();
    let budget = match loose.len() {
      0..=3 => 0,
      4..=7 => 1,
      _ => 2,
    };
    Self {
      raw: raw.to_string(),
      loose,
      budget,
    }
  }

  /// [`Self::distance`] is `Some`, with a length check first that settles
  /// most words without building their loose key.
  fn near(&self, word: &str) -> bool {
    let loose = word.chars().filter(|c| *c != '_' && *c != '-');
    // Lowercasing can change the length (`İ` is two characters lowered),
    // so only an ASCII word is measured without it.
    let len = if word.is_ascii() {
      loose.count()
    } else {
      loose.flat_map(char::to_lowercase).count()
    };
    len.abs_diff(self.loose.len()) <= self.budget && self.distance(word).is_some()
  }

  /// `Some(0)` for the same name, `Some(1)` for the same loose key, one
  /// more per edit after that, `None` when the name is not near.
  fn distance(&self, name: &str) -> Option<usize> {
    if self.raw.as_str() == name {
      return Some(0);
    }
    // A name of nothing but separators has no loose key to compare.
    if self.loose.is_empty() {
      return None;
    }
    let other: Vec<char> = loose_key(name).chars().collect();
    if self.loose == other {
      return Some(1);
    }
    if self.budget == 0 {
      return None;
    }
    osa(&self.loose, &other, self.budget).map(|d| 1 + d)
  }
}

/// Optimal string alignment distance between `a` and `b`, or `None` once it
/// is sure to exceed `budget`. An adjacent transposition is one edit.
fn osa(a: &[char], b: &[char], budget: usize) -> Option<usize> {
  if a.len().abs_diff(b.len()) > budget {
    return None;
  }
  let m = b.len();
  let mut before: Vec<usize> = vec![0; m + 1];
  let mut prev: Vec<usize> = (0..=m).collect();
  let mut cur: Vec<usize> = vec![0; m + 1];
  for i in 1..=a.len() {
    cur[0] = i;
    let mut row_min = i;
    for j in 1..=m {
      let cost = usize::from(a[i - 1] != b[j - 1]);
      let mut v = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
      if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
        v = v.min(before[j - 2] + 1);
      }
      cur[j] = v;
      row_min = row_min.min(v);
    }
    if row_min > budget {
      return None;
    }
    std::mem::swap(&mut before, &mut prev);
    std::mem::swap(&mut prev, &mut cur);
  }
  let d = prev[m];
  (d <= budget).then_some(d)
}

#[cfg(test)]
mod tests {
  use super::*;

  fn trails(names: &[&str]) -> Vec<Vec<String>> {
    names
      .iter()
      .map(|n| n.split('.').map(str::to_string).collect())
      .collect()
  }

  fn names(typed: &str, decls: &[&str]) -> Vec<String> {
    suggest(typed, trails(decls)).names
  }

  #[test]
  fn a_transposition_is_one_edit() {
    let c = |a: &str, b: &str| {
      let a: Vec<char> = a.chars().collect();
      let b: Vec<char> = b.chars().collect();
      osa(&a, &b, 2)
    };
    assert_eq!(c("runimpcat", "runimpact"), Some(1));
    assert_eq!(c("abc", "abc"), Some(0));
    assert_eq!(c("abcd", "abd"), Some(1));
    assert_eq!(c("abcd", "xyzw"), None);
  }

  #[test]
  fn case_and_separators_are_one_name() {
    let decls = ["run_impact", "render", "mcp.run_impact"];
    assert_eq!(names("Run_Impact", &decls), vec!["run_impact"]);
    assert_eq!(names("runImpact", &decls), vec!["run_impact"]);
    assert_eq!(names("run-impact", &decls), vec!["run_impact"]);
  }

  #[test]
  fn a_typo_finds_the_name() {
    let decls = ["run_impact", "run_context", "render"];
    assert_eq!(names("run_impcat", &decls), vec!["run_impact"]);
    assert_eq!(names("run_impac", &decls), vec!["run_impact"]);
  }

  #[test]
  fn a_short_name_gets_no_edit_distance_match() {
    // `new` is one edit from `now`, `net`, `nee`: below four characters an
    // edit says nothing. Case and separators still do.
    assert!(names("nwe", &["new", "now"]).is_empty());
    assert_eq!(names("NEW", &["new", "now"]), vec!["new"]);
  }

  #[test]
  fn an_unrelated_name_suggests_nothing() {
    assert!(names("parse_config", &["run_impact", "render"]).is_empty());
  }

  #[test]
  fn the_closer_name_comes_first() {
    // `run_impacts` is one real edit, `RunImpact` only a convention away.
    let got = names("run_impact_", &["run_impacts", "RunImpact"]);
    assert_eq!(got, vec!["RunImpact", "run_impacts"]);
  }

  #[test]
  fn every_part_of_a_dotted_query_must_be_near() {
    let decls = ["Player.take_damage", "Enemy.take_damage", "Player.heal"];
    assert_eq!(
      names("Plyer.take_damage", &decls),
      vec!["Player.take_damage"]
    );
    assert_eq!(
      names("player.TakeDamage", &decls),
      vec!["Player.take_damage"]
    );
  }

  #[test]
  fn the_right_name_on_the_wrong_type_lists_where_it_is_declared() {
    let decls = ["mcp.run_impact", "run_impact", "render"];
    let got = suggest("Player.run_impact", trails(&decls));
    assert_eq!(got.names, vec!["run_impact", "mcp.run_impact"]);
    assert_eq!(got.declared_as.as_deref(), Some("run_impact"));
    assert_eq!(
      got.line().unwrap(),
      "`run_impact` is declared as `run_impact`, `mcp.run_impact`"
    );
  }

  #[test]
  fn the_probe_finds_a_near_word_in_text() {
    let probe = Probe::new(&["run_impcat"]);
    assert!(probe.in_text("fn main() { run_impact(); }"));
    assert!(probe.in_text("x = RunImpact.call"));
    assert!(!probe.in_text("fn render() {}"));
    // The exact name is near too: a qualified query needs its file.
    assert!(Probe::new(&["render"]).in_text("fn render() {}"));
    // A PHP property is a `$` word.
    assert!(Probe::new(&["totl"]).in_text("public $total;"));
    // A quoted name joined by hyphens.
    assert!(Probe::new(&["run_impact"]).in_text("class W { 'run-impact'() {} }"));
  }

  #[test]
  fn a_name_of_only_separators_is_near_nothing_else() {
    assert!(names("_", &["__", "-"]).is_empty());
  }

  #[test]
  fn a_case_fold_that_changes_length_still_compares() {
    // `İ` lowers to two characters; the length check must agree.
    assert!(Probe::new(&["İD"]).in_text("export function İd() {}"));
  }

  #[test]
  fn the_json_names_hold_each_name_once() {
    let a = suggest("run_impcat", trails(&["run_impact"]));
    let b = suggest("run_impac", trails(&["run_impact"]));
    assert_eq!(
      all_names(&[("run_impcat".into(), a), ("run_impac".into(), b)]),
      vec!["run_impact"]
    );
  }

  #[test]
  fn an_exact_match_is_not_a_near_miss() {
    assert!(names("render", &["render"]).is_empty());
  }

  #[test]
  fn the_list_is_capped_and_says_so() {
    let decls: Vec<String> = (0..8).map(|i| format!("T{i}.close")).collect();
    let decls: Vec<&str> = decls.iter().map(String::as_str).collect();
    let got = suggest("Door.close", trails(&decls));
    assert_eq!(got.names.len(), MAX_SHOWN);
    assert_eq!(got.total, 8);
    assert!(got.line().unwrap().ends_with("(5 of 8 shown)"));
  }

  #[test]
  fn one_name_reads_as_a_question() {
    let got = suggest("run_impcat", trails(&["run_impact"]));
    assert_eq!(got.line().unwrap(), "Did you mean `run_impact`?");
  }

  #[test]
  fn several_names_are_prefixed_with_the_name_they_are_for() {
    let a = suggest("run_impcat", trails(&["run_impact"]));
    let b = suggest("rendr", trails(&["render"]));
    let none = suggest("zzzz", trails(&["render"]));
    let got = lines(&[
      ("run_impcat".into(), a),
      ("rendr".into(), b),
      ("zzzz".into(), none),
    ])
    .unwrap();
    assert_eq!(
      got,
      "run_impcat: Did you mean `run_impact`?\nrendr: Did you mean `render`?"
    );
  }
}
