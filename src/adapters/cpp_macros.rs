//! Macros in C and C++ source that tree-sitter reads as something else, a type or a
//! name, and then loses what stands beside them. They are blanked before the parse.

use std::collections::HashMap;
use std::ops::Range;

/// `source` with such macros blanked to spaces of their own length ([`Tokens::exports`],
/// [`Tokens::prefixes`], [`Tokens::annotations`], [`Tokens::between`]), and what else
/// can cost the parser more than itself ([`ANNOTATIONS`], [`is_sal`], [`Tokens::casts`],
/// [`Tokens::guards`], [`Tokens::initializers`], [`Tokens::titles`],
/// [`Tokens::stray_ends`], the comments in macros, [`cplusplus_lines`] in a C file,
/// `is_c`), or `None` when it holds none.
/// Every offset and line stays where it was, so the source that is shown of a declaration
/// is the file's own. Its signature lacks the macros. Comments and string literals are
/// left alone.
pub(crate) fn blank_macros(source: &str, is_c: bool) -> Option<String> {
  let lines = if is_c {
    cplusplus_lines(source)
  } else {
    Vec::new()
  };
  let as_c = (!lines.is_empty()).then(|| blank(source, lines));
  let source = as_c.as_deref().unwrap_or(source);
  let tokens = Tokens::of(source);
  let mut macros = tokens.exports();
  macros.extend(tokens.prefixes());
  macros.extend(tokens.annotations());
  macros.extend(tokens.between());
  macros.extend(tokens.casts());
  macros.extend(tokens.guards());
  macros.extend(tokens.initializers());
  macros.extend(tokens.titles());
  macros.extend(tokens.stray_ends());
  macros.extend(tokens.unknown);
  if macros.is_empty() {
    return as_c;
  }
  Some(blank(source, macros))
}

/// `source` with spaces in the place of `ranges`.
pub(crate) fn blank(source: &str, ranges: Vec<Range<usize>>) -> String {
  let mut out = source.as_bytes().to_vec();
  for range in ranges {
    // A character of several bytes in an argument leaves as many spaces.
    for b in &mut out[range] {
      if !b.is_ascii_whitespace() {
        *b = b' ';
      }
    }
  }
  String::from_utf8(out).expect("whole tokens replaced by spaces")
}

/// The lines of a C file that only a C++ compiler sees, under `#ifdef __cplusplus`.
/// `namespace roaring {` there is no C, and can hide the whole file.
fn cplusplus_lines(source: &str) -> Vec<Range<usize>> {
  if !source.contains("__cplusplus") {
    return Vec::new();
  }
  let code = code_mask(source.as_bytes());
  let mut out = Vec::new();
  // Of each conditional around a line: whether its branch is for C++ alone, and
  // whether its next one is.
  let mut open: Vec<(bool, bool)> = Vec::new();
  let mut end = 0;
  let mut goes_on = false;
  for line in source.split_inclusive('\n') {
    let start = end;
    end += line.len();
    let text = line.trim_start();
    // No `#` that a macro's own lines start with.
    let is_directive = !goes_on && text.starts_with('#') && code[end - text.len()];
    goes_on = line.trim_end_matches(['\n', '\r']).ends_with('\\');
    let text = if is_directive {
      text[1..].trim_start()
    } else {
      ""
    };
    let text = text.split("//").next().unwrap_or("");
    let text = text.split("/*").next().unwrap_or("");
    let (word, condition) = text.split_at(
      text
        .find(|c: char| !c.is_alphabetic())
        .unwrap_or(text.len()),
    );
    let condition: String = condition.split_whitespace().collect();
    let was_inside = open.iter().any(|(cplusplus, _)| *cplusplus);
    match (word, condition.as_str()) {
      ("ifdef", "__cplusplus")
      | ("if", "__cplusplus" | "defined(__cplusplus)" | "defined__cplusplus") => {
        open.push((true, false))
      }
      ("ifndef", "__cplusplus") | ("if", "!defined(__cplusplus)") => open.push((false, true)),
      ("if" | "ifdef" | "ifndef", _) => open.push((false, false)),
      ("elif" | "elifdef" | "elifndef" | "else", _) => {
        if let Some(last) = open.last_mut() {
          last.0 = last.1;
        }
      }
      ("endif", _) => {
        open.pop();
      }
      _ => {}
    }
    if was_inside && open.iter().any(|(cplusplus, _)| *cplusplus) {
      out.push(start..end);
    }
  }
  out
}

/// C or C++ source as words and single marks, without comments, blanks and
/// preprocessor lines. An empty token stands before the first and behind the last.
struct Tokens<'s> {
  source: &'s str,
  /// See [`code_mask`].
  code: Vec<bool>,
  all: Vec<Range<usize>>,
  /// The [`ANNOTATIONS`], and those of Microsoft with their arguments ([`is_sal`]), which
  /// are none of these tokens, and the comments in macros ([`solid_mask`]).
  unknown: Vec<Range<usize>>,
  /// See [`defined_macros`].
  defined: HashMap<&'s str, Range<usize>>,
  /// The token that closes each `(`, and the one that opens each `)`.
  other: Vec<Option<usize>>,
  /// Where each stands.
  scopes: Vec<Scope>,
}

/// What a `{` opens.
#[derive(Clone, Copy, PartialEq)]
enum Scope {
  /// A namespace, an `extern "C"`, and the file itself.
  File,
  Class,
  /// A function, an enum or a value.
  Body,
}

impl<'s> Tokens<'s> {
  fn of(source: &'s str) -> Self {
    let src = source.as_bytes();
    let code = code_mask(src);
    let (solid, mut unknown) = solid_mask(src, &code);
    let in_word = |i: usize| src[i].is_ascii_alphanumeric() || src[i] == b'_' || !src[i].is_ascii();
    let mut all = Vec::with_capacity(src.len() / 4);
    all.push(0..0);
    let mut end = 0;
    while end < src.len() {
      let start = end;
      end += 1;
      if !solid[start] {
        continue;
      }
      while in_word(start) && end < src.len() && solid[end] && in_word(end) {
        end += 1;
      }
      let word = &source[start..end];
      if !code[start] || !is_sal(word) && !ANNOTATIONS.contains(&word) {
        all.push(start..end);
        continue;
      }
      let next = (end..src.len()).find(|&i| solid[i]);
      if let Some(open) = next.filter(|&i| is_sal(word) && src[i] == b'(') {
        let mut depth = 0;
        let close = (open..src.len().min(open + MAX_ARGUMENTS)).find(|&i| {
          depth += i32::from(code[i] && src[i] == b'(') - i32::from(code[i] && src[i] == b')');
          depth == 0
        });
        end = close.map_or(end, |close| close + 1);
      }
      unknown.push(start..end);
    }
    all.push(src.len()..src.len());
    let mut out = Self {
      source,
      defined: defined_macros(source, &code),
      code,
      other: vec![None; all.len()],
      scopes: Vec::with_capacity(all.len()),
      all,
      unknown,
    };
    out.pair_up();
    out
  }

  /// Fills `other` and `scopes`.
  fn pair_up(&mut self) {
    let mut open: Vec<usize> = Vec::new();
    let mut scopes = Vec::new();
    let mut statement = 1;
    for i in 0..self.all.len() {
      let scope = scopes.last().copied().unwrap_or(Scope::File);
      self.scopes.push(scope);
      if !self.is_code(i) {
        continue;
      }
      match self.text(i) {
        "(" => open.push(i),
        ")" => {
          if let Some(at) = open.pop() {
            (self.other[at], self.other[i]) = (Some(i), Some(at));
          }
        }
        "{" => {
          // `void f(T a = {1});`
          if !open.is_empty() {
            self.scopes[i] = Scope::Body;
          }
          scopes.push(self.opened(statement..i));
          statement = i + 1;
        }
        "}" => {
          scopes.pop();
          statement = i + 1;
        }
        ";" => {
          statement = i + 1;
          if scope != Scope::Body {
            open.clear();
          }
        }
        _ => {}
      }
    }
  }

  /// What a `{` behind the tokens `head` opens.
  fn opened(&self, head: Range<usize>) -> Scope {
    const WORDS: [&str; 5] = ["namespace", "class", "struct", "union", "extern"];
    let is_scope = |i: &usize| {
      // `template <class T>`
      let is_parameter = matches!(self.text(i - 1), "<" | ",");
      WORDS.contains(&self.text(*i)) && self.is_code(*i) && !is_parameter
    };
    let Some(at) = head.clone().rev().find(is_scope) else {
      return Scope::Body;
    };
    let scope = match self.text(at) {
      _ if self.text(at - 1) == "enum" => return Scope::Body,
      // Nothing but the `"C"`.
      "extern" if (at + 1..head.end).all(|i| !self.is_code(i)) => return Scope::File,
      "extern" => return Scope::Body,
      "namespace" => Scope::File,
      _ => Scope::Class,
    };
    let mut at = at + 1;
    let mut is_named = false;
    while at < head.end {
      let word = self.text(at);
      let past = self.past_word(at);
      at = match word {
        "=" | "(" | ")" => return Scope::Body,
        ":" if self.text(at + 1) == ":" => at + 2,
        // The bases of a class.
        ":" => return scope,
        // `struct alignas(8) Env {`
        _ if ATTRIBUTES.contains(&word) || TYPE_OPERATORS.contains(&word) => match past {
          Some(past) => past,
          None => return Scope::Body,
        },
        // `class API(2) Env {`, and no `struct FOO MAKE(HANDLE) const {`.
        _ if !is_named && matches!(self.behind(at), Behind::Values | Behind::Types) => {
          let is_more = |i: &usize| *i < head.end && !QUALIFIERS.contains(&self.text(*i));
          match past.filter(is_more) {
            Some(past) => past,
            None => return Scope::Body,
          }
        }
        _ => {
          is_named |= is_word(word) && !is_macro(word);
          at + 1
        }
      };
    }
    scope
  }

  /// Whether the word `i` is a macro in front of a `(`: by its capitals, or in no body of
  /// a class or a function, as one that this file defines.
  fn is_macro_call(&self, i: usize) -> bool {
    let defined = self
      .defined
      .get(self.text(i))
      .filter(|_| self.scopes[i] == Scope::File);
    let is_defined = defined.is_some_and(|bytes| bytes.contains(&self.all[i].start));
    self.text(i + 1) == "(" && (is_defined || is_macro(self.text(i)))
  }

  /// Whether the token `i` stands where things are declared.
  fn is_declared(&self, i: usize) -> bool {
    self.scopes[i] != Scope::Body
  }

  fn text(&self, i: usize) -> &'s str {
    self.all.get(i).map_or("", |t| &self.source[t.clone()])
  }

  fn is_code(&self, i: usize) -> bool {
    self.code.get(self.all[i].start) == Some(&true)
  }

  /// Whether a line ends between the token `i` and the next one.
  fn ends_line(&self, i: usize) -> bool {
    let after = self.all.get(i + 1).map_or(self.source.len(), |t| t.start);
    i == 0 || after == self.source.len() || self.source[self.all[i].end..after].contains('\n')
  }

  /// How far the token `i` stands from the start of its line.
  fn column(&self, i: usize) -> usize {
    let start = self.all[i].start;
    start - self.source[..start].rfind('\n').map_or(0, |n| n + 1)
  }

  /// Each export or visibility macro between `class`, `struct` or `union` and the type's
  /// name: `class MYLIB_API Env {`, `class API [[nodiscard]] Env {`, `class
  /// CAPABILITY("mutex") Mutex {`. tree-sitter reads such a declaration as a function, so
  /// the type, its members and its bases were lost (#184).
  ///
  /// The name stands behind it, and then `:`, `final`, or a `{` opening a body that
  /// declares something (a `;` at its top level), a place only a macro can hold. So
  /// neither `class FOO final {` counts nor the field `struct STAT st{};`, nor the
  /// variable of `struct FOO bar;`.
  fn exports(&self) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    for i in (1..self.all.len() - 1).filter(|&i| self.is_code(i)) {
      if !matches!(self.text(i), "class" | "struct" | "union") {
        continue;
      }
      let mut macros: Vec<Range<usize>> = Vec::new();
      let mut at = i + 1;
      loop {
        let word = self.text(at);
        let is_one = is_macro(word) && self.behind(at) != Behind::Parameters;
        let past = match word {
          "[" => self.past_brackets(at),
          _ if is_one || ATTRIBUTES.contains(&word) => self.past_word(at),
          _ => None,
        };
        let Some(past) = past else {
          break;
        };
        if is_one {
          macros.push(at..past);
        }
        at = past;
      }
      let name = match is_word(self.text(at)) && !QUALIFIERS.contains(&self.text(at)) {
        true => Some(at),
        // `class API ENV {`: the last one is the name, and no `struct FOO MAKE(a) {`.
        false => macros
          .pop()
          .filter(|last| last.len() == 1)
          .map(|last| last.start),
      };
      let Some(name) = name else {
        continue;
      };
      at = self.past_name(name).1;
      let is_class = match self.text(at) {
        "final" => true,
        // `struct API S<int> {}`
        "{" if self.text(at - 1) == ">" => true,
        ":" => !self.is_scope(at),
        "{" => declares_members(self.source.as_bytes(), &self.code, self.all[at].start),
        _ => false,
      };
      if is_class {
        out.extend(macros.iter().map(|m| self.bytes(m)));
      }
    }
    out
  }

  /// The bytes that the tokens `tokens` span.
  fn bytes(&self, tokens: &Range<usize>) -> Range<usize> {
    self.all[tokens.start].start..self.all[tokens.end - 1].end
  }

  /// The token behind the `[…]` that opens at the token `at`.
  fn past_brackets(&self, at: usize) -> Option<usize> {
    let mut depth = 0;
    let tokens = (at..self.all.len()).take(MAX_ANGLES);
    let end = tokens.filter(|&i| self.is_code(i)).find(|&i| {
      depth += i32::from(self.text(i) == "[") - i32::from(self.text(i) == "]");
      depth == 0
    });
    end.map(|end| end + 1)
  }

  /// Each macro before a declaration that is whole without it: `ABSL_NAMESPACE_BEGIN`
  /// on the line before `namespace base_internal {` (#361), `API` in `API Status
  /// Open();` or `API Env(int n) : n_(n), m_(0) { … }` (#363). tree-sitter reads it as
  /// a type: the namespace as a function with everything in its body, and the class of
  /// the constructor can be lost.
  ///
  /// So neither an enumerator counts nor the type in `HANDLE Open(int n);`, and in
  /// `BOOL WINAPI Close(int n);` none of the two is known to be a macro. With a string or
  /// a number for an argument it is no type: `OLD("Use open") Status Open();`. Nor is one
  /// that is a statement by itself: `FLAG(int, port, 80);`.
  fn prefixes(&self) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    // The last token that is no such macro.
    let (mut before, mut i) = (0, 1);
    while i < self.all.len() - 1 {
      let may_be = is_macro(self.text(i)) || self.is_macro_call(i);
      let is_start = may_be && self.is_code(i) && self.begins_behind(before);
      match is_start.then(|| self.past_prefix(i, before)).flatten() {
        Some(past) => {
          out.push(self.all[i].start..self.all[past - 1].end);
          i = past;
        }
        None => {
          before = i;
          i += 1;
        }
      }
    }
    out
  }

  /// The token behind the macro `i`, if it is one of these.
  fn past_prefix(&self, i: usize, before: usize) -> Option<usize> {
    let next = self.text(i + 1);
    if next == "(" {
      let past = self.past_word(i).filter(|_| self.is_declared(i))?;
      let behind = self.text(past);
      // `FLAG(int, port, 80);`, or without the `;` on a line of its own. In a class it
      // is listed.
      let is_line = self.ends_line(i - 1) && self.ends_line(past - 1);
      let is_statement = is_line && self.is_whole(past, true);
      let goes_on = is_word(behind) || matches!(behind, "~" | "[");
      // No `"v" STR(VERSION);`, `static DEFINE(lock);` or `} ALIGNED(8);` of a class.
      let starts = match self.text(before) {
        "" | ";" | "{" => true,
        "}" => self.ends_line(i - 1) && self.scopes[before] != Scope::Class,
        ")" => self.ends_line(i - 1),
        _ => false,
      };
      let is_prefix = match self.scopes[i] {
        // With its `;`, which makes a variable of `int f() {}` before it.
        Scope::File if starts && behind == ";" => return Some(past + 1),
        Scope::File if is_statement => true,
        _ => goes_on && self.takes_literal(i),
      };
      return is_prefix.then_some(past);
    }
    // A parameter has no line of its own, and no enumerator is one.
    let is_parameter = matches!(self.text(before), "(" | ",");
    let is_line = !is_parameter && self.ends_line(i - 1) && self.ends_line(i);
    // The one enumerator of `enum Mode { ONLY };`, and no macro that is all a struct or a
    // namespace holds.
    let is_body = self.scopes[i] == Scope::Body;
    let is_only = is_body && self.text(before) == "{" && next == "}";
    let is_prefix = !is_only && (is_line || self.is_declared(i)) && self.is_whole(i + 1, is_line);
    is_prefix.then_some(i + 1)
  }

  /// Whether a string or a number is an argument of the word `i`, or a part of one, as in
  /// `("Use open")`, `(1, 2)` and `(ignored "-Wall")`, and no `(int a = 1)` or
  /// `(array<int, 4> a)`.
  fn takes_literal(&self, i: usize) -> bool {
    let end = self.past_word(i).filter(|end| *end > i + 1);
    let Some(close) = end.map(|end| end - 1) else {
      return false;
    };
    if self.behind(i) == Behind::Parameters {
      return false;
    }
    let mut at = i + 2;
    while at < close {
      let previous = self.text(at - 1);
      let is_first = self.is_code(at - 1) && (is_word(previous) || matches!(previous, "(" | ","));
      let is_number = self.text(at).starts_with(|c: char| c.is_ascii_digit());
      if is_first && (is_number || !self.is_code(at)) {
        return true;
      }
      at = match self.text(at) {
        "(" => self.other[at].unwrap_or(at) + 1,
        _ => self.past_angles(at).unwrap_or(at + 1),
      };
    }
    false
  }

  /// Whether a declaration can begin behind the token `i`, or its type after
  /// `static`, `template <…>` and such.
  fn begins_behind(&self, i: usize) -> bool {
    match self.text(i) {
      // `extern "C"`, and a parameter
      "" | ";" | "{" | "}" | "\"" | "(" | "," => true,
      ":" => ACCESS.contains(&self.text(i - 1)),
      ">" => self.closes_template(i),
      // `[[nodiscard]]`
      "]" => self.text(i - 1) == "]",
      ")" => self.other[i].is_some_and(|open| {
        let word = self.text(open - 1);
        // `REGISTER(Foo)` on a line of its own.
        let is_call = is_macro(word) && self.ends_line(open - 2) && self.ends_line(i);
        is_call || ATTRIBUTES.contains(&word) && word != "noexcept"
      }),
      word => SPECIFIERS.contains(&word),
    }
  }

  /// Whether the tokens from `at` are a declaration that needs no type before them.
  /// Behind a macro that has a line of its own (`is_line`), the file or a body can
  /// also end, or another macro or a label stand.
  fn is_whole(&self, first: usize, is_line: bool) -> bool {
    let (mut at, mut capitals) = (first, 0);
    for _ in 0..8 {
      let word = self.text(at);
      // `Status` in `Status Open()`, `b::Box<int>::Env` in `b::Box<int>::Env()`
      let (last, end) = self.past_name(at);
      let next = self.text(end);
      let past = match word {
        "" | "}" => return is_line,
        "~" | "template" => return true,
        // `const HANDLE h;`
        "const" if is_macro(next) && is_word(self.text(end + 1)) => return true,
        // `const Foo *p;`, and no `(HANDLE) const *p;`
        "const" | "volatile" => is_word(next).then_some(end),
        "[" if next == "[" => self.past_brackets(at),
        _ if ACCESS.contains(&word) => return is_line,
        _ if ATTRIBUTES.contains(&word) => self.past_word(at),
        _ if SPECIFIERS.contains(&word) || TYPE_WORDS.contains(&word) => return true,
        _ if BUILT_IN_TYPES.contains(&word) || TYPE_OPERATORS.contains(&word) => return true,
        _ if !is_word(word) => None,
        // A conversion operator. `PVOID operator new(size_t)` has a type.
        _ if self.text(last) == "operator" => {
          return is_word(next) && !matches!(next, "new" | "delete" | "co_await");
        }
        _ if next == "(" => {
          let Some(past) = self.past_word(end - 1) else {
            return false;
          };
          let body = self.past_macros(past);
          let is_constructor = self.text(body) == ":" && self.text(body + 1) != ":";
          // `REGISTER(Foo)` on the next line, and no `OPEN(int n);`. In C, `TEST(name) {`
          // takes one macro before it for its type.
          let may_be_call = self.behind(at) == Behind::Values;
          let is_call = match self.text(past) {
            "{" => may_be_call && at > first,
            ";" => may_be_call,
            _ => self.ends_line(past - 1),
          };
          // Behind `each(a)`, and no `HANDLE`, which can be the type of a function `each`.
          let is_known = self.text(first - 1) == ")" && end == at + 1 && self.is_macro_call(at);
          let is_macro = is_known || is_macro(word);
          return is_constructor || is_line && is_call && is_macro && self.ends_line(at - 1);
        }
        // Another macro, or the type.
        _ if is_macro(word) && end == at + 1 && !matches!(next, "*" | "&") => {
          capitals += 1;
          let (name, past) = self.past_name(end);
          let is_capital = is_macro(self.text(name));
          // `HANDLE count;`: only a function has another macro before its name.
          let is_variable = (is_line || !is_capital) && self.ends_variable(past);
          // `BOOL WINAPI open(int n);`: a type and a convention, and no more.
          let is_function = capitals > 1 && self.text(past) == "(" && !is_capital;
          if is_word(next) && (is_variable || is_function) {
            return true;
          }
          Some(end)
        }
        _ => {
          return match next {
            "*" | "&" => last < end,
            "~" => true,
            // `signals:`, and no `bits : 3;`
            ":" => is_line && self.ends_line(end),
            _ if is_macro(next) => match self.behind(end) {
              // `API Foo MAX(int a);`
              Behind::Parameters | Behind::Empty => true,
              // `API jint JNICALL open(int n);`, and no `HANDLE h UNUSED;`
              Behind::NoParentheses => is_line || is_word(self.text(end + 1)),
              _ => false,
            },
            _ => is_word(next),
          };
        }
      };
      match past {
        Some(past) => at = past,
        None => return false,
      }
    }
    false
  }

  /// Whether the token `i` stands behind the name of a variable.
  fn ends_variable(&self, i: usize) -> bool {
    let is_annotation = || is_macro(self.text(i)) && self.behind(i) == Behind::Values;
    // `HANDLE bits : 3;`
    let is_colon = self.text(i) == ":" && !self.is_scope(i);
    matches!(self.text(i), ";" | "=" | "," | "[" | "{" | ")") || is_colon || is_annotation()
  }

  /// Whether `::` stands at the token `i`.
  fn is_scope(&self, i: usize) -> bool {
    self.text(i) == ":" && self.text(i + 1) == ":"
  }

  /// The last word of the name at the token `at`, and the token behind the name.
  fn past_name(&self, mut at: usize) -> (usize, usize) {
    loop {
      let end = self.past_angles(at + 1).unwrap_or(at + 1);
      if !self.is_scope(end) {
        return (at, end);
      }
      at = end + 2;
      // `Env::~Env`, `int Env::*p`
      if !is_word(self.text(at)) {
        return (at, at);
      }
    }
  }

  /// Each macro behind what a declaration names, with its arguments: `GUARDED_BY(mu)`
  /// in `int count GUARDED_BY(mu);`, `NOTHROW` in `void stop() NOTHROW { … }`, `BOUND`
  /// in `void put(T&& value BOUND);`.
  /// tree-sitter reads it as the name, and leaves that in an error (#358).
  fn annotations(&self) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    for i in (1..self.all.len() - 1).filter(|&i| self.is_declared(i) && self.is_code(i)) {
      if !is_macro(self.text(i)) {
        continue;
      }
      let Some(own) = self.past_word(i) else {
        continue;
      };
      // `void stop() NOTHROW LOCKS(mu);`
      let next = self.text(self.past_macros(own));
      let is_end = matches!(next, ";" | "{" | "=" | "," | ")");
      let is_annotation = match (self.named_before(i), self.behind(i)) {
        // `T MAX(T a, T b);` is a function of this name.
        (None, _) | (_, Behind::Parameters) => false,
        // Nor is one called that: `HANDLE h GUARDED_BY(Mu);`, `BOOL b GUARDED_BY(mu){0};`
        _ if self.text(i).ends_with("GUARDED_BY") => is_end,
        // `Env() LOCKS(mu) : size(0) {`, `void f() LOCKS(mu) override;`
        (Some(Named::Function), _) => {
          is_end || matches!(next, ":" | "const" | "override" | "final" | "-")
        }
        // `T MIN();`
        (_, Behind::Empty) => false,
        (Some(Named::Variable), _) => is_end,
        (Some(Named::Capital), args) => is_end && args != Behind::Types,
        // And no `END` (a line) `TEST(b) {`.
        (Some(Named::InCapitals), args) => {
          let is_line = self.ends_line(i - 1) && self.ends_line(i - 2);
          is_end && next != "{" && args == Behind::Values && !is_line
        }
        // `TEST(Env, Open) NO_SANITIZE {`, `ENV() LOCKS(mu) : size(0) {`
        (Some(Named::Call), _) => matches!(next, "{" | ":"),
      };
      if is_annotation {
        out.push(self.all[i].start..self.all[own - 1].end);
      }
    }
    out
  }

  /// Each macro between a type and a name, as `WINAPI` in `void *WINAPI open(int n);` and
  /// `RESTRICT` in `char *RESTRICT text`. In `BOOL WINAPI open();` it could be the type.
  fn between(&self) -> Vec<Range<usize>> {
    let ends_type = |i: usize| match self.text(i) {
      "*" | "&" => true,
      ">" => !self.closes_template(i),
      word => BUILT_IN_TYPES.contains(&word),
    };
    let is_name = |i: usize| {
      let (name, end) = self.past_name(i);
      let may_be = matches!(self.behind(name), Behind::Parameters | Behind::Empty);
      let is_capital = is_macro(self.text(name));
      let is_variable = matches!(self.text(end), ";" | "," | "=" | "[" | ")") && !is_capital;
      let is_function = self.text(end) == "(" && (may_be || !is_capital);
      is_word(self.text(i)) && (is_variable || is_function)
    };
    let mut out = Vec::new();
    for i in (1..self.all.len() - 1).filter(|&i| is_macro(self.text(i))) {
      if !self.is_code(i) || !self.is_declared(i) {
        continue;
      }
      let past = self.past_word(i).unwrap_or(i);
      // `HANDLE OLD(8.2, "Use open") open(int n);`: no type has a text in it.
      let is_literal = self.takes_literal(i);
      let is_between = match is_literal {
        true => is_word(self.text(i - 1)) || ends_type(i - 1),
        false => past == i + 1 && ends_type(i - 1),
      };
      if is_between && is_name(past) {
        out.push(self.all[i].start..self.all[past - 1].end);
      }
    }
    out
  }

  /// The type in `if (unsigned(a) < n())`. There it reads as that of a declaration, and
  /// the class around it can be lost.
  fn casts(&self) -> Vec<Range<usize>> {
    let is_cast = |i: &usize| {
      let is_sized = matches!(self.text(*i), "long" | "short" | "signed" | "unsigned");
      // `new unsigned(3)`, `function<unsigned(int)>`
      let first = self.text(i + 2);
      let is_alone = matches!(self.text(i + 3), ")" | ",");
      let is_type = matches!(first, "*" | "&" | ")") || self.text(i - 1) == "new";
      let is_type = is_type || is_alone && BUILT_IN_TYPES.contains(&first);
      is_sized && self.text(i + 1) == "(" && !is_type && !self.is_declared(*i) && self.is_code(*i)
    };
    let casts = (1..self.all.len() - 1).filter(is_cast);
    casts.map(|i| self.all[i].clone()).collect()
  }

  /// The parentheses around a function's name, which keep a macro of this name from
  /// expanding: `int (getc)(FILE *file);`. In C++ it reads as a call with a product.
  fn guards(&self) -> Vec<Range<usize>> {
    let is_guard = |i: &usize| {
      let marks = (self.text(*i), self.text(i + 2), self.text(i + 3));
      let is_name = || is_word(self.text(i + 1)) && self.is_code(*i) && self.is_declared(*i);
      let has_type = || self.is_type_end(i - 1) && !is_operator(self.text(i - 1));
      // `int n = get(a)(b);`, `void f(int n = get(a)(b));`
      let head = (1..*i).rev().take(MAX_ANGLES);
      let head = head.take_while(|&n| !matches!(self.text(n), ";" | "{" | "}"));
      let is_open = |n: usize| self.text(n) == "(" && self.other[n].is_none_or(|end| end > *i);
      let is_value = || head.clone().any(|n| self.text(n) == "=" || is_open(n));
      marks == ("(", ")", "(") && is_name() && has_type() && !is_value()
    };
    let found = (1..self.all.len() - 1).filter(is_guard);
    found
      .flat_map(|i| [self.all[i].clone(), self.all[i + 2].clone()])
      .collect()
  }

  /// What stands in the braces of each variable of a file, which nobody asks for. A
  /// `#define` in there, or an `#ifdef` around a half entry, can hide the rest of the
  /// file.
  fn initializers(&self) -> Vec<Range<usize>> {
    let is_start = |i: &usize| {
      let is_file = self.scopes[*i] == Scope::File && self.is_code(*i);
      is_file && self.text(*i) == "{" && self.text(i - 1) == "="
    };
    let starts = (1..self.all.len() - 1).filter(is_start);
    let inside = starts.filter_map(|i| {
      let end = (i + 1..self.all.len()).find(|&n| self.scopes[n] == Scope::File)?;
      (end > i + 1).then(|| self.all[i].end..self.all[end - 1].start)
    });
    inside.collect()
  }

  /// The arguments of each macro that defines a function and has a text for its name:
  /// `TEST_CASE("opens a file", "[file]") { … }`. In C++ it reads as one without them, as
  /// `TEST(File, Opens) { … }` does.
  fn titles(&self) -> Vec<Range<usize>> {
    let title = |i: usize| {
      let is_start = || i == 1 || self.begins_behind(i - 1) || is_macro(self.text(i - 1));
      let is_macro = self.scopes[i] == Scope::File && is_macro(self.text(i)) && is_start();
      let past = self.past_word(i).filter(|past| is_macro && *past > i + 2)?;
      let has_body = self.text(past) == "{" && self.takes_literal(i);
      has_body.then(|| self.all[i + 1].end..self.all[past - 1].start)
    };
    (1..self.all.len() - 1).filter_map(title).collect()
  }

  /// The `;` behind a function with an empty body, `void stop() {};`. With it, C++ has a
  /// variable there (#372).
  fn stray_ends(&self) -> Vec<Range<usize>> {
    let is_stray = |i: &usize| {
      let is_end = self.text(i - 2) == "{" && self.text(i - 1) == "}" && self.text(*i) == ";";
      let behind = self.text(i - 3);
      let may_be = is_end && (behind == ")" || QUALIFIERS.contains(&behind));
      let is_there = self.scopes[*i] == Scope::File && self.is_code(*i);
      may_be && is_there && self.is_function_head(i - 2)
    };
    let found = (4..self.all.len().saturating_sub(1)).filter(is_stray);
    found.map(|i| self.all[i].clone()).collect()
  }

  /// Whether what stands before the `{` at the token `open` can be a function's, its
  /// parentheses aside: no `auto f = []() {}`, `void (*hook)() {}`, `int n GUARDED_BY(mu) {}`
  /// or `struct A : decltype(b(0)) {}`.
  fn is_function_head(&self, open: usize) -> bool {
    let (mut at, mut has_parameters) = (open, false);
    for _ in 0..MAX_ANGLES {
      at -= 1;
      match self.text(at) {
        "" | ";" | "{" | "}" => return has_parameters,
        "=" => return false,
        "class" | "struct" | "union" if !matches!(self.text(at - 1), "<" | ",") => return false,
        ")" => {
          let Some(first) = self.other[at] else {
            return false;
          };
          // `void (Env::*hook)()`
          let is_pointer = self.text(at + 1) == "(" && (first..at).any(|n| self.text(n) == "*");
          let word = self.text(first - 1);
          if is_pointer || word.ends_with("GUARDED_BY") {
            return false;
          }
          // `int n __attribute__((aligned(16))) {};`, `int n ALIGNED(16) {};` and
          // `int all[8] ALIGNED(16) {};`, but not `[[nodiscard]] INIT() {}`
          let is_name_end = first > 3
            && match self.text(first - 2) {
              "]" => self.text(first - 3) != "]",
              _ => self.is_type_end(first - 3),
            };
          let is_behind_a_name = is_macro(word) && is_name_end;
          has_parameters |= !ATTRIBUTES.contains(&word) && !is_behind_a_name;
          at = first;
        }
        _ => {}
      }
    }
    false
  }

  /// Whether the `&` at the token `i` is that of `void stop() &` or `&&`, and no type's.
  fn is_ref_qualifier(&self, i: usize) -> bool {
    let first = if self.text(i - 1) == "&" { i - 1 } else { i };
    matches!(self.text(first - 1), ")" | "const")
  }

  /// The token behind the word `i` and its arguments.
  fn past_word(&self, i: usize) -> Option<usize> {
    match self.text(i + 1) {
      "(" => self.other[i + 1].map(|close| close + 1),
      _ => Some(i + 1),
    }
  }

  /// The token behind the macros that stand at the token `at`, with their arguments.
  fn past_macros(&self, mut at: usize) -> usize {
    for _ in 0..8 {
      let word = self.text(at);
      match self
        .past_word(at)
        .filter(|_| is_macro(word) || word == "noexcept")
      {
        Some(past) => at = past,
        None => break,
      }
    }
    at
  }

  /// What is declared right before the token `at`, past other macros.
  fn named_before(&self, mut at: usize) -> Option<Named> {
    let mut is_function = false;
    // What is passed of `BOOL`, and of `MAX()`.
    let (mut capitals, mut calls) = (0, 0);
    for _ in 0..8 {
      let before = at - 1;
      at = match self.text(before) {
        "volatile" | "noexcept" | "override" | "final" => {
          is_function = true;
          before
        }
        // `void stop() const`, and no `const T p` or `T *const p`.
        "const" if self.text(before - 1) == ")" || is_macro(self.text(before - 1)) => {
          is_function = true;
          before
        }
        // `void stop() &&`
        "&" if self.is_ref_qualifier(before) => {
          is_function = true;
          before
        }
        // `int count[2] GUARDED_BY(mu);`
        "]" => (1..before)
          .rev()
          .take(MAX_ANGLES)
          .find(|&i| self.text(i) == "[")?,
        ")" => {
          let name = self.other[before]? - 1;
          // `operator==(…)`, `operator()(…)`, `operator<<=(…)`
          let marks = name.saturating_sub(3)..name;
          if !is_word(self.text(name)) {
            let is_operator = marks.rev().any(|i| self.text(i) == "operator");
            return is_operator.then_some(Named::Function);
          }
          let previous = self.text(name - 1);
          let starts = matches!(previous, "" | ";" | "{" | "}");
          // `PRAGMA(x)` on a line before `TEST(Env, Open) {` is a statement of its own.
          let is_other = self.text(at + 1) == "("
            && self.ends_line(before)
            && self.column(at) <= self.column(name);
          if starts && is_other {
            return None;
          }
          match self.text(name) {
            "noexcept" => {
              is_function = true;
              name
            }
            // `~MAX()`, `operator bool()`, `Env::MAX()`
            _ if matches!(previous, "~" | "operator") || name > 1 && self.is_scope(name - 2) => {
              return Some(Named::Function);
            }
            word if is_macro(word) && (is_function || self.behind(name) == Behind::Parameters) => {
              return Some(Named::Function);
            }
            word if is_macro(word) && !starts && !SPECIFIERS.contains(&previous) => {
              calls += 1;
              name
            }
            word if is_macro(word) => return Some(Named::Call),
            // `typeof(x) MAX`
            word if TYPE_OPERATORS.contains(&word) => {
              return (capitals == 1).then_some(Named::Capital);
            }
            word => return is_name(word).then_some(Named::Function),
          }
        }
        word if is_macro(word) => {
          capitals += 1;
          before
        }
        word => {
          let is_known = is_reserved(word) || word == "restrict" || !is_name(word);
          return match capitals {
            _ if is_function => None,
            _ if !is_known && self.is_type_end(before - 1) => Some(Named::Variable),
            // `HANDLE h`, `BOOL MAX`
            _ if !is_known && is_macro(self.text(before - 1)) => Some(Named::InCapitals),
            // `int MAX()`, `BOOL MAX()`
            _ if calls > 0 && (capitals > 0 || self.is_type_end(before)) => Some(Named::Function),
            0 => None,
            1 => self.is_type_end(before).then_some(Named::Capital),
            _ => Some(Named::InCapitals),
          };
        }
      };
    }
    None
  }

  /// What the parentheses behind the word `i` hold.
  fn behind(&self, i: usize) -> Behind {
    let Some(end) = self.past_word(i).filter(|end| *end > i + 1) else {
      return Behind::NoParentheses;
    };
    let (mut at, close) = (i + 2, end - 1);
    if at == close {
      return Behind::Empty;
    }
    if (at..close).all(|i| self.text(i) == ".") {
      return Behind::Parameters;
    }
    let mut may_be_types = true;
    while at < close {
      let word = self.text(at);
      let past = |marks: &[&str]| (at + 1..close).find(|&n| !marks.contains(&self.text(n)));
      // `T a`, `const T &a`, `Box<T> a`
      let name = past(&["&", "*", ">"]);
      let is_typed = is_word(word) && name.is_some_and(|n| is_word(self.text(n)));
      let is_first = is_word(word) && matches!(self.text(at - 1), "(" | ",");
      let behind = past(&["&", "*"]);
      // `void`, `char **, int`
      let is_alone = behind.is_none_or(|n| self.text(n) == ",") && BUILT_IN_TYPES.contains(&word);
      // `int (*f)(T)`
      let is_function = behind.is_some_and(|n| {
        let close = self.other[n].filter(|_| self.text(n) == "(" && self.text(n + 1) == "*");
        close.is_some_and(|close| self.text(close + 1) == "(")
      });
      // `typeof(x) a`
      let is_operator = TYPE_OPERATORS.contains(&word);
      let is_parameter = is_typed || is_first && (is_alone || is_function || is_operator);
      if self.is_code(at) && is_parameter {
        return Behind::Parameters;
      }
      // `HANDLE`, `Config`, `std::string`
      let is_scope = self.is_scope(at + 1) || at > 2 && self.is_scope(at - 2);
      let is_capital = is_word(word) && word.starts_with(|c: char| c.is_uppercase());
      may_be_types &= is_capital || is_scope || matches!(word, "," | "*" | "&" | ":");
      at = self.other[at].filter(|_| word == "(").unwrap_or(at) + 1;
    }
    match may_be_types {
      true => Behind::Types,
      false => Behind::Values,
    }
  }

  /// Whether a type can end with the token `i`.
  fn is_type_end(&self, i: usize) -> bool {
    match self.text(i) {
      ">" => !self.closes_template(i),
      "*" | "&" => true,
      "const" => self.text(i - 1) == "*",
      // `typeof(x)`
      ")" => self.other[i].is_some_and(|open| TYPE_OPERATORS.contains(&self.text(open - 1))),
      // `T *_Nonnull`, `unsigned __int128`
      word if is_reserved(word) => self.is_type_end(i - 1),
      word => {
        let is_before = SPECIFIERS.contains(&word) || TYPE_WORDS.contains(&word);
        is_word(word) && !is_macro(word) && !is_before
      }
    }
  }

  /// Whether the `>` at the token `at` is that of a `template <…>`.
  fn closes_template(&self, mut at: usize) -> bool {
    let mut depth = 0;
    for _ in 0..MAX_ANGLES {
      match self.text(at) {
        ">" => depth += 1,
        "<" if depth == 1 => return self.text(at - 1) == "template",
        "<" => depth -= 1,
        ")" => at = self.other[at].unwrap_or(at),
        "" | ";" | "{" | "}" => return false,
        _ => {}
      }
      at -= 1;
    }
    false
  }

  /// The token behind the `<…>` that opens at the token `at`, if one does.
  fn past_angles(&self, at: usize) -> Option<usize> {
    if self.text(at) != "<" {
      return None;
    }
    let (mut depth, mut i) = (0, at);
    while i < at + MAX_ANGLES {
      match self.text(i) {
        "<" => depth += 1,
        ">" if depth == 1 => return Some(i + 1),
        ">" => depth -= 1,
        "(" => i = self.other[i]?,
        "" | ";" | "{" | "}" => return None,
        _ => {}
      }
      i += 1;
    }
    None
  }
}

/// What stands behind a word.
#[derive(PartialEq)]
enum Behind {
  NoParentheses,
  /// `()`
  Empty,
  /// `(T a)`, `(void)`
  Parameters,
  /// `(HANDLE)`, `(std::string)`: types or values.
  Types,
  /// `(mu)`, `(a->mu, 1)`
  Values,
}

/// What a macro behind a name can belong to.
enum Named {
  /// `int count`
  Variable,
  /// `int MAX`: a type and a name, or a type and a macro.
  Capital,
  /// `BOOL MAX`, `HANDLE h`: a type and a name, or macros and a type.
  InCapitals,
  /// `void stop() const`
  Function,
  /// The call of a macro, which declares something (`TEST(Env, Open)`) or is a type
  /// (`STACK_OF(X509)`).
  Call,
}

/// How many tokens of a `<…>` are looked at.
const MAX_ANGLES: usize = 200;

/// How many bytes of an annotation's arguments are looked at.
const MAX_ARGUMENTS: usize = 2000;

/// Calling conventions, which the grammar knows in a definition only, and what says
/// whether a pointer can be null.
const ANNOTATIONS: [&str; 11] = [
  "_Null_unspecified",
  "_Nullable",
  "__cdecl",
  "__clrcall",
  "__fastcall",
  "__stdcall",
  "__thiscall",
  "__vectorcall",
  "absl_nonnull",
  "absl_nullability_unknown",
  "absl_nullable",
];

/// What can stand before a type.
const SPECIFIERS: [&str; 24] = [
  "_Noreturn",
  "_Thread_local",
  "__constant__",
  "__device__",
  "__extension__",
  "__forceinline",
  "__global__",
  "__host__",
  "__inline",
  "__inline__",
  "consteval",
  "constexpr",
  "constinit",
  "explicit",
  "extern",
  "friend",
  "inline",
  "mutable",
  "register",
  "static",
  "thread_local",
  "typedef",
  "virtual",
  "volatile",
];

/// What stands before the name of a type or a namespace.
const TYPE_WORDS: [&str; 7] = [
  "class",
  "enum",
  "namespace",
  "struct",
  "typename",
  "union",
  "using",
];

/// What can stand behind the parameters of a function.
const QUALIFIERS: [&str; 5] = ["const", "final", "noexcept", "override", "volatile"];

const ACCESS: [&str; 3] = ["private", "protected", "public"];

/// Words with arguments beside a name that are no function.
const ATTRIBUTES: [&str; 5] = [
  "_Alignas",
  "__attribute__",
  "__declspec",
  "alignas",
  "noexcept",
];

/// Words that are a type with their arguments.
const TYPE_OPERATORS: [&str; 6] = [
  "_Atomic",
  "__typeof",
  "__typeof__",
  "decltype",
  "typeof",
  "typeof_unqual",
];

const BUILT_IN_TYPES: [&str; 11] = [
  "auto", "bool", "char", "double", "float", "int", "long", "short", "signed", "unsigned", "void",
];

fn is_word(text: &str) -> bool {
  !text.is_empty()
    && !text.starts_with(|c: char| c.is_ascii_digit() || c.is_ascii_punctuation() && c != '_')
}

/// Whether `text` is a word as macros are written, in capitals.
pub(super) fn is_macro(text: &str) -> bool {
  text.len() > 1
    && is_word(text)
    && text.contains(|c: char| c.is_ascii_uppercase())
    && !text.contains(|c: char| c.is_lowercase())
}

/// Whether the word `text` is one of Microsoft's annotations (SAL): `_In_ int n`,
/// `_Out_writes_(n) int *all`.
fn is_sal(text: &str) -> bool {
  const FIRST: &str = "Acquires Always Analysis At COM Check Deref Enum Field Frees Function \
    Group Guarded IRQL In Inout Interlocked Kernel Maybenull Must Notnull Null NullNull Out \
    Outptr Outref Post Pre Prepost Printf Raises Readable Releases Requires Reserved Ret Return \
    Scanf Struct Success Translates Unchanged Use When Writable";
  let words = text.strip_prefix('_').filter(|_| text.ends_with('_'));
  let first = words.and_then(|words| words.split('_').next());
  first.is_some_and(|first| FIRST.split(' ').any(|word| word == first))
}

/// Whether the word `text` has arguments and is no function.
fn is_operator(text: &str) -> bool {
  ATTRIBUTES.contains(&text) || TYPE_OPERATORS.contains(&text)
}

/// Whether the word `text` is the compiler's own: `__inline__`, `__int64`, `_Nonnull`.
fn is_reserved(text: &str) -> bool {
  text
    .strip_prefix('_')
    .is_some_and(|rest| rest.starts_with(|c: char| c == '_' || c.is_ascii_uppercase()))
}

/// Whether `text` can be the name of a function or a variable.
fn is_name(text: &str) -> bool {
  let is_known = [
    &SPECIFIERS[..],
    &TYPE_WORDS[..],
    &ATTRIBUTES[..],
    &TYPE_OPERATORS[..],
    &BUILT_IN_TYPES[..],
    &["const", "operator"][..],
  ];
  is_word(text) && !is_macro(text) && !is_known.iter().any(|known| known.contains(&text))
}

/// Per byte of C++ source, whether it is more than a blank, a comment or a part of
/// a preprocessor line. Also the comments in the preprocessor lines that go on behind
/// them, without the `\\` at the end of each line: one ends a `#define` for the parser,
/// and the other lines of the macro read as code (#373).
fn solid_mask(src: &[u8], code: &[bool]) -> (Vec<bool>, Vec<Range<usize>>) {
  let mut solid: Vec<bool> = src.iter().map(|b| !b.is_ascii_whitespace()).collect();
  let all = comments_and_literals(src).into_iter();
  let comments: Vec<_> = all
    .filter(|(_, is_comment)| *is_comment)
    .map(|(range, _)| range)
    .collect();
  for range in &comments {
    solid[range.clone()].fill(false);
  }
  let mut in_macros = Vec::new();
  let mut start = 0;
  while start < src.len() {
    let end = line_comment_end(src, start);
    let first = (start..end).find(|&i| solid[i]);
    if first.is_some_and(|i| src[i] == b'#' && code[i]) {
      solid[start..end].fill(false);
      let from = comments.partition_point(|c| c.start < start);
      for comment in comments[from..].iter().take_while(|c| c.end < end) {
        let mut at = comment.start;
        for line in src[comment.clone()].split_inclusive(|&b| b == b'\n') {
          let text = line.trim_ascii_end();
          let text = text.strip_suffix(b"\\").unwrap_or(text);
          in_macros.push(at..at + text.len());
          at += line.len();
        }
      }
    }
    start = end + 1;
  }
  (solid, in_macros)
}

/// The macros with arguments that C or C++ source defines, `each` of `#define each(T) …`, and
/// the bytes up to their `#undef`. No word of the language is one, as `typeof` and
/// `__attribute__` can be there.
fn defined_macros<'s>(source: &'s str, code: &[bool]) -> HashMap<&'s str, Range<usize>> {
  let mut out: HashMap<&str, Range<usize>> = HashMap::new();
  let mut start = 0;
  for line in source.split_inclusive('\n') {
    let text = line.trim_start();
    let at = start + line.len() - text.len();
    start += line.len();
    let Some(directive) = text.strip_prefix('#').filter(|_| code[at]) else {
      continue;
    };
    let directive = directive.trim_start().split_once([' ', '\t']);
    let (word, rest) = directive.unwrap_or_default();
    let rest = rest.trim_start();
    let is_end = |c: char| !c.is_alphanumeric() && c != '_';
    let (name, behind) = rest.split_at(rest.find(is_end).unwrap_or(rest.len()));
    let is_word = ATTRIBUTES.contains(&name) || TYPE_OPERATORS.contains(&name);
    match word {
      "define" if behind.starts_with('(') && !is_word => {
        out.entry(name).or_insert(at..0).end = source.len();
      }
      "undef" => out.entry(name).or_insert(at..0).end = at,
      _ => {}
    }
  }
  out
}

/// Whether the braces opening at `open` declare something, as a class body
/// does and a braced initializer (`st{}`, `v{1, f(2)}`) does not: a `;` at
/// their own top level, an access label (`public:`), or a member function
/// defined inline, a `{` that follows a parameter list. Empty braces cannot
/// be told from `st{}`, and do not count.
fn declares_members(src: &[u8], code: &[bool], open: usize) -> bool {
  let mut depth = 0usize;
  // A parameter list since the last top-level `;` or `,`, and how many of
  // its parentheses are open: a `,` inside them separates parameters.
  let mut params = false;
  let mut parens = 0usize;
  for (i, &b) in src.iter().enumerate().skip(open) {
    if !code[i] {
      continue;
    }
    match b {
      b'{' => {
        if depth == 1 && params {
          return true;
        }
        depth += 1;
      }
      b'}' => {
        if depth <= 1 {
          return false;
        }
        depth -= 1;
      }
      _ if depth != 1 => {}
      b';' => return true,
      b',' if parens == 0 => params = false,
      b'(' => {
        params = true;
        parens += 1;
      }
      b')' => parens = parens.saturating_sub(1),
      b':' if ends_with_access_label(&src[open..i]) => return true,
      _ => {}
    }
  }
  false
}

/// Whether `text` ends in `public`, `private` or `protected`, as a word.
fn ends_with_access_label(text: &[u8]) -> bool {
  let text = text.trim_ascii_end();
  ["public", "private", "protected"].iter().any(|label| {
    text.ends_with(label.as_bytes())
      && text[..text.len() - label.len()]
        .last()
        .is_none_or(|&c| !(c.is_ascii_alphanumeric() || c == b'_'))
  })
}

/// Whether the token `before` ends in starts with a digit: a number.
fn starts_with_digit(before: &[u8]) -> bool {
  let token = before
    .iter()
    .rev()
    .take_while(|&&c| c.is_ascii_alphanumeric() || c == b'_' || c == b'\'' || c == b'.')
    .count();
  before[before.len() - token..]
    .first()
    .is_some_and(u8::is_ascii_digit)
}

/// Where the `//` comment starting at `start` ends: at its newline, unless a
/// backslash before the newline splices the next line into the comment.
fn line_comment_end(src: &[u8], start: usize) -> usize {
  let mut from = start;
  loop {
    let Some(n) = src[from..].iter().position(|&b| b == b'\n') else {
      return src.len();
    };
    let newline = from + n;
    let before = if newline > 0 && src[newline - 1] == b'\r' {
      newline - 1
    } else {
      newline
    };
    if before == 0 || src[before - 1] != b'\\' {
      return newline;
    }
    from = newline + 1;
  }
}

/// Per byte of C++ source, whether it is code: not inside a comment, a
/// string or character literal, or a raw string.
pub(super) fn code_mask(src: &[u8]) -> Vec<bool> {
  let mut code = vec![true; src.len()];
  for (range, _) in comments_and_literals(src) {
    code[range].fill(false);
  }
  code
}

/// The comments and the literals of C++ source, and whether each is a comment.
fn comments_and_literals(src: &[u8]) -> Vec<(Range<usize>, bool)> {
  let mut out = Vec::new();
  let mut i = 0;
  while i < src.len() {
    let start = i;
    let end = match src[i] {
      b'/' if src.get(i + 1) == Some(&b'/') => line_comment_end(src, i),
      b'/' if src.get(i + 1) == Some(&b'*') => src[i + 2..]
        .windows(2)
        .position(|w| w == b"*/")
        .map_or(src.len(), |n| i + 2 + n + 2),
      b'"' if i > 0 && src[i - 1] == b'R' => {
        // A raw string, `R"delim( … )delim"`.
        let open = src[i + 1..].iter().position(|&b| b == b'(');
        match open {
          Some(n) => {
            let delim = &src[i + 1..i + 1 + n];
            let mut close = Vec::with_capacity(delim.len() + 2);
            close.push(b')');
            close.extend_from_slice(delim);
            close.push(b'"');
            let body = i + 2 + n;
            src[body..]
              .windows(close.len())
              .position(|w| w == close.as_slice())
              .map_or(src.len(), |m| body + m + close.len())
          }
          None => src.len(),
        }
      }
      // A digit separator (`1'000`, `0xFF'FF`) is no quote: the token it
      // sits in starts with a digit.
      b'\'' if starts_with_digit(&src[..i]) => {
        i += 1;
        continue;
      }
      quote @ (b'"' | b'\'') => {
        let mut j = i + 1;
        while j < src.len() && src[j] != quote && src[j] != b'\n' {
          j += if src[j] == b'\\' { 2 } else { 1 };
        }
        (j + 1).min(src.len())
      }
      _ => {
        i += 1;
        continue;
      }
    };
    out.push((start..end, src[start] == b'/'));
    i = end.max(start + 1);
  }
  out
}

#[cfg(test)]
mod tests {
  use super::blank_macros;

  /// Blanked is what stands in backticks, and nothing else.
  fn check(marked: &str) {
    let source = marked.replace('`', "");
    let mut want = String::new();
    for (i, part) in marked.split('`').enumerate() {
      let blank = |c: char| match c.is_whitespace() {
        true => c.to_string(),
        false => " ".repeat(c.len_utf8()),
      };
      match i % 2 {
        0 => want.push_str(part),
        _ => want.extend(part.chars().map(blank)),
      }
    }
    assert_eq!(blank_macros(&source, false).unwrap_or(source), want);
  }

  #[test]
  fn cplusplus_in_a_c_file() {
    let source = "#ifdef __cplusplus  // C++\nextern \"C\" {\n#if X\nnamespace a {\n#endif\n#else\nint c;\n#endif\n\
       # if !defined(__cplusplus)\nint d;\n#elif Y\nclass E {};\n#endif\n#if X\nint f;\n#endif\n";
    let lines: Vec<String> = blank_macros(source, true)
      .unwrap()
      .lines()
      .map(|line| line.trim().to_string())
      .collect();
    let want = [
      "#ifdef __cplusplus  // C++",
      "",
      "",
      "",
      "",
      "#else",
      "int c;",
      "#endif",
      "# if !defined(__cplusplus)",
      "int d;",
      "#elif Y",
      "",
      "#endif",
      "#if X",
      "int f;",
      "#endif",
    ];
    assert_eq!(lines, want);
    assert_eq!(blank_macros(source, false), None);
    // A macro's own `#if_x` is no conditional.
    let source = "#ifdef __cplusplus\n#define S(if_x) \\\n  #if_x\n#endif\nint a;\n";
    let blanked = blank_macros(source, true).unwrap();
    assert!(blanked.ends_with("\n#endif\nint a;\n"), "{blanked}");
  }

  #[test]
  fn a_line_of_its_own() {
    check("`A_BEGIN`\nnamespace b {\nint f();\n}\n`A_END`\n`B_END`\n");
    check("class `API` C : D {\n  `Q_OBJECT`\n public:\n  `COLD`  // rare\n\n  void f();\n};\n");
    check("int a;\n#ifdef X\n`COLD`\n#endif\n[[nodiscard]] int f();\n`END`\n`STRUCT(a, b);`\n");
    check(
      "class `API` [[nodiscard]] Env : Base {\n  int a;\n};\nstruct `API` [[x]] [[y]] S<int> {};\n",
    );
    // In C, a function that a macro declares has no type otherwise.
    check("TEST(a) {\n}\nEND\nTEST(b) {\n}\n`END`\nPOP\nTEST(b) {\n}\n`END`\nint c;\n");
    // A table, with a macro of its own in it.
    check("T t[] = {`\n#define OP(m) {NAME(#m)},\n  ALL_OPS\n#undef OP\n  {NAME(\"x\"), {1}}\n`};\nint a;\nint b = {`1`}, c = f({2});\nvoid f(T a = {3}) { int d[] = {3}; }\n");
    // A type, an enumerator, a value.
    check("STATUS\nEnv<T>::Open(int n) {}\nBOOL\nAPI_INIT(int n);\nBOOL\nAPI_EXIT() {}\nHANDLE\nconst *open_handle(int n) {}\n`A_BEGIN`\n`REGISTER(Foo)`\n");
    check("struct S {\n  UINT\n  bits : 4;\n  UINT\n  more : 1 + 2;\n  HANDLE\n  h{0};\n  HANDLE\n  const c = 0;\n  `Q_OBJECT`\n signals:\n  void f();\n  `COLD`\n  const int n = 1;\n};\n");
    check("BOOL\n`__stdcall`\nhandler(int n) {}\nHRESULT\nBox<int, A<B>>::open() {}\nvoid `__cdecl` run(int);\n");
    check(
      "HANDLE\nWINAPI\nOpen(int n) {}\nBOOL\nEnv::Close() {}\nstruct S {\n  UINT\n    size;\n};\n",
    );
    check("enum E {\n  ONLY\n};\nenum F {\n  RED,\n  BLUE\n};\nint a[] = {`\n  ONE\n`};\n");
    check("struct S {\n  `FIELDS`\n};\nunion U {\n  `A_FIELDS`\n  `B_FIELDS`\n};\nenum class E {\n  ONLY\n};\nnamespace n {\n  `DECLARATIONS`\n}\n");
    check("#define F(a) \\\n  FOO\nconst char *s = \"\\\nFOO\\\n\";\n/*\nFOO\n*/\nint b;\n");
  }

  /// The `\\` at the end of a line stays, so the macro goes on.
  #[test]
  fn a_comment_in_a_macro() {
    check("#define NEG(a) do { \\\n  `/*` \\\n  `* unsigned` \\\n  `*/` \\\n  use(-(a)); `/* é */` \\\n} while (0) /* x */\n/* y */\n#define ONE 1 /* one */\n");
  }

  /// One that the file defines needs no capitals, where it is a statement by itself.
  #[test]
  fn a_macro_of_the_file() {
    check("#define each(T) int get_##T;\n# define test(a) \\\n  void test_##a()\n`each(a)`\n`each(b)`\n\nstatic int run() { return 1; }\n`each(c);`\ntest(a) { each(d); }\nother(e)\nint stop() { return 2; }\nstruct A {\n  each(f)\n  int g;\n};\n// #define other(a)\n");
    check("#define each(T) int get_##T;\n`each(a)`\n`each(b)`\n#undef each\nint h();\n");
    check("#define close(x) my_close(x)\n#define open(x) my_open(x)\n#undef open\n#define typeof(x) __typeof__(x)\nHANDLE\nclose(fd_t);\nopen(int)\nint f();\ntypeof(0) g(int n);\n");
  }

  #[test]
  fn before_a_declaration() {
    check("`API` Status Open(int n);\n`API` const db::Cache *f();\n`API` cache_t* g();\n`API` std::string h();\n`API` Box<int, A<B>> k();\nstatic `API` int m();\nextern \"C\" `API` Foo n();\n`API` `COLD` void o();\n`API` struct foo *p();\n");
    check("template <class T> `API` T f();\n[[nodiscard]] `API` T g();\n__attribute__((cold)) `API` T h();\n`API` __inline__ T k();\n`API` [[x]] T m();\n`API` jint JNICALL open(int n);\n`API` Foo MAX(int a);\n`API` FILE *p();\n`REGISTER(Foo)`\n`API` int q();\n");
    check("struct S {\n  `OLD(\"Use g\")` T f();\n  `OLD(\"é\")` API S(int n);\n  `OLD(\"é\")` `API` int g();\n  `SIZED(1, 2)`\n  ~S();\n  Q_ENUM(Mode)\n  OLD(Foo) T h();\n  FOO(T a = 1, T b = \"x\") noexcept;\n};\n`PRAGMA(ignored \"-Wall\")`\n`A_BEGIN`\nnamespace a {}\n");
    check("class `CAPABILITY(\"mutex\")` Mutex {\n  int n;\n};\nclass `API(2)` `COLD` S : T {};\nclass `API` ENV final {\n  ENV(Box<T> b `AT(1)`) noexcept;\n};\nTEST(`\"a\", 1`) {\n  OLD(1)\n  T f();\n}\n");
    check("struct S {\n  `API` ~S();\n  `API` S& operator=(const S&);\n  static `API` int n;\n};\n`API` S::~S() {}\n`API` S::operator bool() const {}\n");
    check("(x) API int f();\n");
    // Between the type and the name.
    check("void `WINAPI` f(int n);\nFoo &`CALLBACK` Env::g();\nBox<int> `API` MAX(T a) {}\nBox<int> `API` MIN(decltype(x) a) {}\ntemplate <class T> HANDLE h();\nint MAX(f(x));\nint x = a * MAX(3);\nint `OLD(8.2, \"Use g\")`\n  f(void);\nHANDLE `OLD(8.2, \"Use g\")` h(int n);\nstruct S {\n  char *`RESTRICT` text;\n  char *TEXT;\n  int `FAR` n = 0;\n};\nvoid f(`IN` HANDLE h, `NOESCAPE` const T* `RESTRICT` p, HANDLE, HANDLE *q, HANDLE);\nvoid LOG(...) `PRINTF(1, 2)`;\n");
    check("const char* `absl_nonnull` f(T* `absl_nullable` p) {\n  if (`unsigned`(a) < n()) {}\n  unsigned (*g)(int) = new unsigned(3);\n}\n");
    // A name like one, and one that is no macro's.
    check("void _Init_(int x) { work(x); }\nint _Value_;\nint `__stdcall` `(`open`)`(int n);\nconst char *s = \"={\";\nconst char *t = \"= {a:200}\";\n");
    check("void FOO(array<int, 4> a) {}\nvoid BAR(array<int, 4>);\nHANDLE INIT(std::array<int, 4> a) {}\nclass ENV {\n  ENV(Box<int, 4> b) noexcept { init(b); }\n};\n");
    check("struct FOO MAKE(int a) noexcept { return {a}; }\nstruct FOO BAR(int a) final { return {a}; }\nauto f = []<class T> { if (1) DO_WORK(3); };\nstruct FOO *next;\n");
    check("__u32 CRC32(const void *p);\n_Bool IS_READY(int fd) {}\n`API` __u32 crc(int n);\n__inline__\nint f();\n");
    check(
      "BOOL WINAPI CLOSE(Config) { return 1; }\nBOOL WINAPI OPEN(std::string);\nint MAX(Config);\n",
    );
    check("void g(int x = get(a)(b));\nint y = get(a)(b);\nvoid h() {\n  function<unsigned(int)> f;\n}\n");
    // A method that returns a struct is no class, and a bracket in a text closes none.
    check("struct S {\n  struct FOO MAKE(HANDLE) const { DO_WORK(3); }\n  struct FOO EMPTY() const { DO_WORK(3); }\n  struct FOO RUN(Config) override { DO_WORK(3); }\n};\nclass `API` [[deprecated(\"use [foo\")]] Env {\n  int a;\n};\nclass `API` NS::Env {\n  int a;\n};\nint init(int a), CLOSE(int b);\nFoo a, BAR(x);\n");
    check("void reset() {}`;`\nvoid Env::stop() const {}`;`\nauto f = []() {};\nvoid (*hook)() {};\nFoo x{};\nclass A {};\n");
    check("static inline void f(struct s *p, int n = 3, void (*g)(int)) {}`;`\nvoid (*hook)(struct s *) {};\nint n `GUARDED_BY(mu)`{};\n");
    check("void (Env::*hook)() {};\nvoid (CALLBACK *cb)(int) {};\nint `(`max`)`(int a) {}`;`\nstatic_assert(true, \"void f() {};\");\n");
    check("template <class T, class U> void reset(T) {}`;`\ntemplate <class T> struct A : decltype(b<T>(0)) {};\n");
    check("int n __attribute__((aligned(16))) {};\nint m `ALIGNED(16)` {};\nint final {};\nvoid f() __attribute__((cold)) {}`;`\nvoid INIT() {}`;`\n");
    check("static int all[8] `ALIGNED(16)` {};\n[[noreturn]] void STOP() {}`;`\n");
    // What is no statement of its own.
    check("const char *version = \"v\" STR(VERSION);\nint f() {}\nstatic DEFINE_MUTEX(lock);\nint g() {}\nextern \"C\" DECLARE(h);\ntypedef FUNC(h);\nint h() {}\n");
    check("struct Ring {\n  int a;\n} ALIGNED(64);\nstruct Last {\n  int a;\n}\nALIGNED(64);\nint i() {}\n`REGISTER(i);`\nint j() {}\n");
    check("BOOL done `GUARDED_BY(mu)`{false};\nHANDLE h `GUARDED_BY(Mu)`;\nint MAX `GUARDED_BY(State::mu)`;\nAPI INLINE TEST(b) {}\ntemplate<> struct `API` A7<int> {\n  int a;\n};\n`BEGIN(x)`\nint `(`getc`)`(FILE *f);\n");
    check("BOOL `_Success_(return != 0)` Read(`_In_` HANDLE h, `_Out_writes_(n * f(\")\"))` char* p);\nint _FOO_;\n");
    // A function with a title.
    check("TEST_CASE(`\"a b\", \"[c]\"`) {\n  CHECK(\"x\");\n}\nTEST(A, b) {}\nclass C {\n  CASE(\"x\") {}\n};\n");
    // A statement of its own.
    check("int e() {}\n`FLAG(int, port, 80);`\n`HELPER(NE, !=)`\n`HELPER(LE, <=)`\n\n`API` Foo f();\nnamespace a {\n`REGISTER(Foo);`\nint OPEN(int a);\n}\nclass C {\n  Q_ENUM(Mode)\n  Q_ENUM(Mode);\n  int n;\n};\nvoid g() {\n  CHECK(x);\n}\n");
    // Around the name.
    check("int `(`next`)` (S *s);\nS *`(`open`)`(int n);\nvoid C_SYMBOL(yield)(int n);\nint (*f)(int);\ntypeof(x)(y);\nvoid g() {\n  int (h)(S *s);\n}\n");
    check("`EXTERN` BOOL WINAPI f(int n);\n`COLD`\nAPI HANDLE g();\n");
    // The type itself.
    check("HANDLE Open(int n);\nBOOL WINAPI Close(int n);\nAPI HANDLE Env::Open() {}\nHANDLE const *p;\nHANDLE const c = 0;\nstatic HANDLE h, g;\nHANDLE *q;\nHANDLE Env::operator*() {}\nFILE *`absl_nonnull` f();\nVOID __attribute__((x)) g();\n");
    check("struct S {\n  HANDLE h UNUSED;\n  UINT SIZE[3];\n  UINT BITS : 3;\n  T Env::*p;\n  HANDLE operator*();\n};\nvoid f() {\n  HANDLE h = open(1);\n  API int n;\n}\n");
  }

  #[test]
  fn behind_a_name() {
    check("void f() `NOTHROW`;\nint g(int) const `LOCKS(a->mu)` `COLD` {\n  return 1;\n}\n");
    check("template <class T = int> class C {\n  C() `LOCKS(mu)` : n(0) {}\n  int n `GUARDED_BY(mu)` = 0;\n};\n");
    check("struct S {\n  T* p `PT(\"é\")`;\n  T* const q `PT(mu)`;\n  virtual void f() `AT(x)` = 0;\n};\n");
    check("struct O {\n  bool operator==(O) const `COLD`;\n  void operator()(int) `COLD` {}\n  O& operator<<=(int) `COLD`;\n};\n");
    check("TEST(A, b) `NO_SANITIZE` {\n  each(x) LOG(y);\n  int n GUARD(x);\n}\nextern \"C\" { int h() `COLD`; }\n");
    check("class C {\n  `API` C(int n) : n(n) {}\n  `API` explicit C(long n) noexcept : n(n) {}\n  explicit `API` C() `LOCKS(mu)` : n(0) {}\n  API C(char c) {}\n  `API` int f();\n  UINT n : 3;\n  `API` operator bool() const;\n  `API` explicit operator a::B() const {}\n  `API` bool operator==(C c);\n  PVOID operator new(size_t n);\n};\n`API` C::C(int n) : n(n) {}\n");
    check("struct P {\n  void put(T&& value `BOUND`, const U* u `AT(1)`) `BOUND`;\n  int a `BY(mu)`, b;\n};\n`REGISTER(Foo, BAR, b)`\nvoid f(struct stat ST, std::size_t LEN, const Foo BAR, int N);\n");
    // On the next line.
    check("TEST(Ab, c)\n`NO_SANITIZE` {\n}\nstruct S {\n  S(int a)\n      `LOCKS(mu)` {}\n};\n");
    check("PRAGMA(x)\nTEST(Ab, c) {\n}\nmq_gen(static, q)\n\nTEST_BEGIN(d) {\n}\n");
    // An array's, and behind a literal.
    check("struct A {\n  int count[2] `GUARDED_BY(mu)`;\n  Foo grid[M][N] `GUARDED_BY(mu)` = {};\n  HANDLE operator co_await() const { return h; }\n};\n");
    check(
      "extern \"C\"/* ( */ {\n  void f() `NOTHROW`;\n}\nconst char* s = \"a\"// int bar\nBAZ;\n",
    );
    // Behind and before more, and with a type or a name in capitals.
    check("int *MAX(struct Foo b, int list[]) `LOCKS(mu)`;\nvoid f(char b) noexcept(true)`LOCKS(mu)`;\nint e() noexcept(true) `PRINTF(1, 2)` `LOCKS(mu)`;\nstruct Foo {\n  void g() `LOCKS(mu)` override;\n  auto h() `COLD` -> int;\n  FOO(int a) `COLD` : a(a) {}\n  [[x]] foo_t MAX() `PRINTF(1, 2)` {}\n  BOOL MIN() `UNLOCK()` `LOCKS(mu)`;\n  T&& get() && `BOUND`;\n  const T& at() const& `BOUND`;\n  ~FOO() `COLD`;\n  explicit FOO() `LOCKS(mu)` : a(0) {}\n  void MAX(int (*f)(T)) `COLD`;\n  explicit operator bool() const `COLD`;\n  int* MIN() noexcept `LOCKS(mu)`;\n  T Env::MID() `LOCKS(mu)`;\n  constexpr S(int a)\n      `LOCKS(mu)` : a(a) {}\n};\n");
    check("struct T {\n  HANDLE h `GUARDED_BY(mu)`;\n  BOOL MAX `GUARDED_BY(mu)`;\n  Foo MIN `GUARDED_BY(a->mu)`;\n  const char *TOP `BY(mu)`;\n  typeof(x) a `UNUSED`;\n  typeof(x) OLD `BY(mu)`;\n  T *const ONE `BY(mu)`;\n  T *_Nonnull two `COLD`;\n  HANDLE b;\n  BOOL\n  ODD `BY(mu)`;\n  int LOW `BY(mu)`;\n  Foo &&TEN `UNUSED`;\n  `COLD`\n  HANDLE last `BY(mu)`;\n  `COLD`\n  const BOOL OFF;\n  `COLD`\n  HANDLE ALL[2];\n  `COLD`\n  HANDLE FEW : 3;\n  `API` HANDLE end[2];\n  UINT SIZE UNUSED;\n  const HANDLE WHO `BY(mu)`;\n};\nSTATIC VOID FOO(VOID);\nBOOL WINAPI CLOSE(HANDLE, UINT *);\n__attribute__((cold)) foo MAX;\n");
    // The name itself.
    check("struct Q {\n  char *restrict BUF;\n  char *_Nonnull NP;\n  T *`absl_nonnull` PTR;\n  unsigned __int128 MAX;\n  typeof(x) VAL;\n  static _Atomic(int) NUM;\n};\nvoid copy(char *restrict DST, const char *restrict SRC);\n");
    check("struct Foo MAKE(int a) { if (a) DO_WORK(a); }\nstruct Foo MAKE() { if (a) DO_WORK(a); }\nextern \"C\" void RUN(int a) { if (a) DO_WORK(a); }\ntemplate <class T> void EXEC(T a) { if (a) DO_WORK(a); }\nstruct FOO MAKE(int a) { if (a) DO_WORK(a); }\n");
    check("template <typename T>\nT MAX(T a, T b) { return a; }\ntemplate <class T, IF(N > 1)> T AS() {}\ntemplate <class T> T MAX(const Box<T> &a);\ntemplate <class T> T PI = T(3);\n");
    check("static __inline__ uint32_t ROTL32(uint32_t x, int r) { return x; }\nunsigned __int64 RDTSC(void) {}\nstatic force_inline u32 HASH(u32 *x);\nstatic __thread foo_t CACHE = 1;\n");
    check("PyAPI_FUNC(int) PY_INIT(void) {}\nstruct V {\n  STACK_OF(X509) CERTS;\n  int x `GUARDED_BY(mu)`{0};\n  T y `GUARDED_BY(a->mu)`;\n  void f() `IF(Same<T, int>)`;\n  void g() `UNLOCK()` {}\n  T h(int) `SIZED(sizeof(int), \"an int\")`;\n};\n");
    check(
      "static const int MAX = 5;\nextern Foo BAR;\nconst size_t SIZE = 1;\nAPI Foo KIND = 1;\n",
    );
    check(
      "typedef struct foo FOO;\nstruct foo BAR = {` ONE `};\nclass FOO {};\nint a, BB;\nstd::x YY;\n",
    );
    check("_Atomic(int) COUNT;\nint (*handler)(int), FOO;\nenum E { A DEPRECATED, B OLD };\n");
  }
}
