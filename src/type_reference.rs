//! Type reference spelling shared by inheritance lookup and the call graph.

/// A qualified type name and the number of generic arguments on each segment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TypeReference {
  pub(crate) segments: Vec<String>,
  pub(crate) arities: Vec<usize>,
}

impl TypeReference {
  pub(crate) fn parse(raw: &str) -> Self {
    let (segments, arities) = type_segments(raw)
      .map(|(name, arity)| (name.to_owned(), arity))
      .unzip();
    Self { segments, arities }
  }
}

/// The bare name of the referenced type. In `Outer<T>.Inner` it is `Inner`.
pub(crate) fn normalize_type_name(raw: &str) -> String {
  type_segments(raw)
    .last()
    .map_or_else(String::new, |(name, _)| name.to_owned())
}

fn type_segments(mut raw: &str) -> impl Iterator<Item = (&str, usize)> {
  std::iter::from_fn(move || {
    while !raw.is_empty() {
      let (name, arity, rest) = next_segment(raw);
      raw = rest;
      if !name.is_empty() {
        return Some((name, arity));
      }
    }
    None
  })
}

fn next_segment(raw: &str) -> (&str, usize, &str) {
  let mut chars = raw.char_indices().peekable();
  let mut name_end = raw.len();
  let mut depth = 0usize;
  let mut groups = 0usize;
  let mut arity = 0;
  let mut in_arguments = false;
  while let Some((at, ch)) = chars.next() {
    // A Rust lifetime leaves the following tokens visible. A quoted character
    // or string can contain delimiters that have no syntactic effect.
    let quoted = ch == '"'
      || (ch == '\''
        && (chars.peek().is_some_and(|&(_, c)| c == '\\')
          || chars.clone().nth(1).is_some_and(|(_, c)| c == '\'')));
    if depth > 0 && quoted {
      while let Some((_, c)) = chars.next() {
        if c == '\\' {
          chars.next();
        } else if c == ch {
          break;
        }
      }
      continue;
    }
    match ch {
      '(' | '{' => groups += 1,
      ')' | '}' => groups = groups.saturating_sub(1),
      _ if groups > 0 => {}
      '<' | '[' => {
        if depth == 0 && name_end == raw.len() {
          name_end = at;
          in_arguments = ch == '<';
          arity = usize::from(in_arguments);
        }
        depth += 1;
      }
      '>' if raw[..at].ends_with(['-', '=']) => {}
      '>' | ']' => {
        depth = depth.saturating_sub(1);
        if depth == 0 {
          in_arguments = false;
        }
      }
      ',' if depth == 1 && in_arguments => arity += 1,
      _ if depth > 0 => {}
      '.' | '#' | '\\' => return (raw[..name_end.min(at)].trim(), arity, &raw[at + 1..]),
      ':' if raw[at..].starts_with("::") => {
        return (raw[..name_end.min(at)].trim(), arity, &raw[at + 2..])
      }
      _ => {}
    }
  }
  (raw[..name_end].trim(), arity, "")
}

#[cfg(test)]
mod normalize_type_name_tests {
  #[test]
  fn separators_and_commas_inside_arguments_leave_the_qualified_name_intact() {
    let path =
      super::TypeReference::parse("pkg::Outer<fn() -> a::T, Tag<'('>>::Inner<(A, B), int[,]>");
    assert_eq!(path.segments, ["pkg", "Outer", "Inner"]);
    assert_eq!(path.arities, [0, 2, 2]);
  }

  #[test]
  fn a_type_name_is_its_last_segment_past_every_generic_argument() {
    for (written, bare) in [
      ("LanguageAdapter", "LanguageAdapter"),
      ("crate::base::LanguageAdapter", "LanguageAdapter"),
      ("LanguageAdapter<T>", "LanguageAdapter"),
      ("Map<K, List<V>>", "Map"),
      ("Outer<String>.Inner", "Inner"),
      ("Box<int>::type", "type"),
      ("typing.List[int]", "List"),
      ("Outer[Int]#Inner", "Inner"),
      ("  ns::Shape  ", "Shape"),
      // An arrow's `>` closes no argument list, nor does a comparison in
      // parentheses.
      ("Base<fn() -> u32>", "Base"),
      ("Handler[Int => String]", "Handler"),
      ("Box<(N > 3)>::type", "type"),
      ("Box<(a < b)>::type", "type"),
      // Nor does a bracket or a parenthesis in a quoted literal.
      ("Box<'('>::type", "type"),
      ("Box<'>'>::type", "type"),
      ("Tag<\"a>(b\">::type", "type"),
      ("Tag<'\\''>::type", "type"),
      // A Rust lifetime opens no literal.
      ("Ref<'a>::Target", "Target"),
      ("Pair<'a, 'b, T>", "Pair"),
    ] {
      assert_eq!(super::normalize_type_name(written), bare, "{written}");
    }
  }
}
