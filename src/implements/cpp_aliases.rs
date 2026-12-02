use crate::deps::extract::cpp_aliases::Alias;
use crate::type_reference::TypeReference;
use std::collections::HashMap;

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
  binding: impl Fn(&[String], usize) -> Option<Vec<String>>,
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
  let mut remaining = HashMap::new();
  let mut expanded = false;

  loop {
    match select(aliases, &reference, scope, rooted, at, &binding) {
      Selection::Alias(alias, consumed) => {
        let suffix_len = reference.segments.len() - consumed;
        // A repeated alias must consume part of the qualifier at this position.
        let previous = remaining
          .entry((alias.declared_at, at))
          .or_insert(usize::MAX);
        if suffix_len >= *previous {
          return None;
        }
        *previous = suffix_len;
        expanded = true;
        if suffix_len != 0 {
          tails.push((
            reference.segments.split_off(consumed),
            reference.arities.split_off(consumed),
            at,
          ));
        }
        reference = alias.target.clone();
        scope = &alias.scope;
        rooted = alias.rooted;
        at = alias.declared_at;
      }
      Selection::Target(mut target) => {
        if let Some((segments, arities, use_at)) = tails.pop() {
          target.segments.extend(segments);
          target.arities.extend(arities);
          reference = target;
          scope = &[];
          rooted = true;
          at = use_at;
        } else {
          return expanded.then_some(target);
        }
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
  binding: &impl Fn(&[String], usize) -> Option<Vec<String>>,
) -> Selection<'a> {
  let Some((head, tail)) = written.segments.split_first() else {
    return Selection::Target(written.clone());
  };
  let depth = if rooted { 0 } else { scope.len() };
  for depth in (0..=depth).rev() {
    let head_path: Vec<_> = scope[..depth]
      .iter()
      .chain(std::iter::once(head))
      .cloned()
      .collect();
    if let Some(alias) = find_alias(aliases, &head_path, at) {
      return Selection::Alias(alias, 1);
    }
    if let Some(mut canonical) = binding(&head_path, at) {
      let head_width = canonical.len();
      for (position, segment) in tail.iter().enumerate() {
        canonical.push(segment.clone());
        if let Some(alias) = find_alias(aliases, &canonical, at) {
          return Selection::Alias(alias, position + 2);
        }
      }
      let arities = std::iter::repeat_n(0, head_width - 1)
        .chain(written.arities.iter().copied())
        .collect();
      return Selection::Target(TypeReference {
        segments: canonical,
        arities,
      });
    }
  }
  Selection::Target(written.clone())
}

fn find_alias<'a>(aliases: &'a [Alias], path: &[String], at: usize) -> Option<&'a Alias> {
  let (name, scope) = path.split_last()?;
  aliases
    .iter()
    .filter(|alias| alias.scope == scope && alias.name == *name && alias.declared_at < at)
    .max_by_key(|alias| alias.declared_at)
}
