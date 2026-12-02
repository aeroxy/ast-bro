use crate::deps::extract::cpp_aliases::Alias;
use crate::type_reference::TypeReference;

enum Selection<'a> {
  Alias(&'a Alias, usize),
  Target(TypeReference),
}

/// Expand an alias to the exact qualified name of its target.
pub(super) fn expand(
  aliases: &[Alias],
  written: &str,
  scope: &str,
  at: usize,
  known: impl Fn(&[String], usize) -> bool,
) -> Option<TypeReference> {
  if aliases.is_empty() {
    return None;
  }
  let context = TypeReference::parse(scope);
  let mut scope = context.segments.as_slice();
  let mut reference = TypeReference::parse(written);
  let mut rooted = written.trim_start().starts_with("::");
  let mut at = at;
  let mut tails = Vec::new();

  loop {
    match select(aliases, &reference, scope, rooted, at, &known) {
      Selection::Alias(alias, consumed) => {
        tails.push((
          reference.segments.split_off(consumed),
          reference.arities.split_off(consumed),
        ));
        reference = alias.target.clone();
        scope = &alias.scope;
        rooted = alias.rooted;
        at = alias.declared_at;
      }
      Selection::Target(mut target) => {
        if tails.is_empty() {
          return None;
        }
        for (segments, arities) in tails.into_iter().rev() {
          target.segments.extend(segments);
          target.arities.extend(arities);
        }
        return Some(target);
      }
    }
  }
}

fn select<'a>(
  aliases: &'a [Alias],
  written: &TypeReference,
  scope: &[String],
  rooted: bool,
  at: usize,
  known: &impl Fn(&[String], usize) -> bool,
) -> Selection<'a> {
  let depth = if rooted { 0 } else { scope.len() };
  for depth in (0..=depth).rev() {
    let path: Vec<_> = scope[..depth]
      .iter()
      .chain(&written.segments)
      .cloned()
      .collect();
    for offset in depth..path.len() {
      if let Some(alias) = aliases
        .iter()
        .filter(|a| a.scope == path[..offset] && a.name == path[offset] && a.declared_at < at)
        .max_by_key(|a| a.declared_at)
      {
        return Selection::Alias(alias, offset - depth + 1);
      }
    }
    if path.get(..=depth).is_some_and(|head| known(head, at)) {
      let arities = std::iter::repeat_n(0, depth)
        .chain(written.arities.iter().copied())
        .collect();
      return Selection::Target(TypeReference {
        segments: path,
        arities,
      });
    }
  }
  Selection::Target(written.clone())
}
