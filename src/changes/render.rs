//! Text and JSON for `diff`.

use std::collections::BTreeMap;

use super::compare::Part;
use super::range::FileStatus;
use super::{Change, ChangeSet, FileDiff, Section, Status};

/// A row whose only change is whitespace or comments, in place. Text output
/// counts these per file instead of listing them, so a reformatting sweep
/// cannot push the real changes past the cap; JSON keeps every row. A
/// moved or renamed one is listed: where it went is the change.
pub fn format_only(r: &Change) -> bool {
  r.status == Status::Modified && r.parts == [Part::Format]
}

/// Text a repository supplies (a path, an author, a commit subject) made
/// safe to print: a control character is shown as its escape instead of
/// being sent to the terminal, which would act on it.
pub fn printable(s: &str) -> String {
  if !s.chars().any(char::is_control) {
    return s.to_string();
  }
  s.chars()
    .map(|c| {
      if c.is_control() {
        c.escape_default().to_string()
      } else {
        c.to_string()
      }
    })
    .collect()
}

pub const JSON_SCHEMA_DIFF: &str = "ast-bro.diff.v1";

/// A path as the caller reads it from where they stand: relative to the
/// directory the command ran in (`prefix`, repository-relative).
pub fn display_path(prefix: &str, path: &str) -> String {
  if prefix.is_empty() {
    return printable(path);
  }
  if let Some(rest) = path.strip_prefix(prefix) {
    return printable(rest);
  }
  let depth = prefix.split('/').filter(|s| !s.is_empty()).count();
  printable(&format!("{}{}", "../".repeat(depth), path))
}

/// `# diff 4.7.1..4.7.2 (578264a..1bc6eb1)`, or the default range's label.
pub fn title(cs: &ChangeSet) -> String {
  let r = &cs.range;
  if r.spec == "HEAD" || r.spec == "--staged" {
    r.label.clone()
  } else {
    format!("{} ({})", r.spec, r.label)
  }
}

struct Counts {
  formatting: usize,
  modified: usize,
  added: usize,
  removed: usize,
  moved: usize,
  renamed: usize,
}

fn counts<'a>(rows: impl Iterator<Item = &'a Change>) -> Counts {
  let mut c = Counts {
    formatting: 0,
    modified: 0,
    added: 0,
    removed: 0,
    moved: 0,
    renamed: 0,
  };
  for r in rows {
    if format_only(r) {
      c.formatting += 1;
    }
    match r.status {
      Status::Modified => c.modified += 1,
      Status::Added => c.added += 1,
      Status::Removed => c.removed += 1,
      Status::Moved => c.moved += 1,
      Status::Renamed => c.renamed += 1,
    }
  }
  c
}

fn lines(r: (usize, usize)) -> String {
  if r.0 == r.1 {
    format!("L{}", r.0)
  } else {
    format!("L{}-{}", r.0, r.1)
  }
}

fn ranges(rs: &[(usize, usize)]) -> String {
  rs.iter().map(|r| lines(*r)).collect::<Vec<_>>().join(", ")
}

/// One row: `~ function resolve_via_imports  L748-818 (was L716-747)  sig,vis`.
pub fn row_line(prefix: &str, r: &Change) -> String {
  let mut s = format!("{} {} {}", r.status.mark(), r.kind, r.qualified_name);
  match r.status {
    Status::Removed => {
      if let Some(o) = r.old_lines {
        s.push_str(&format!("  (was {})", lines(o)));
      }
    }
    _ => {
      if let Some(l) = r.lines {
        s.push_str(&format!("  {}", lines(l)));
      }
      let mut was: Vec<String> = Vec::new();
      if let Some(p) = &r.old_path {
        was.push(format!("from {}", display_path(prefix, p)));
      }
      if let Some(q) = &r.old_qualified_name {
        was.push(q.clone());
      }
      if let Some(o) = r.old_lines {
        if Some(o) != r.lines || !was.is_empty() {
          was.push(lines(o));
        }
      }
      if !was.is_empty() {
        s.push_str(&format!(" (was {})", was.join(" ")));
      }
    }
  }
  if !r.parts.is_empty() {
    let parts: Vec<&str> = r.parts.iter().map(|p| p.as_str()).collect();
    s.push_str(&format!("  {}", parts.join(",")));
  }
  if r.members > 0 {
    s.push_str(&format!("  ({} member(s))", r.members));
  }
  s
}

/// `diff` as text: a header, then the rows by section and file, then the
/// files no adapter reads.
pub fn text(cs: &ChangeSet, prefix: &str, limit: usize) -> String {
  let mut out = String::new();
  let all: Vec<&Change> = cs.rows().map(|(_, r)| r).collect();
  if cs.files.is_empty() {
    out.push_str(&format!("# diff {}: no changes\n", title(cs)));
    return out;
  }
  let c = counts(all.iter().copied());
  let formatting = if c.formatting > 0 {
    format!(", {} of them formatting only", c.formatting)
  } else {
    String::new()
  };
  out.push_str(&format!(
    "# diff {}: {} file(s), {} declaration(s) changed ({} modified, {} added, {} removed, {} moved, {} renamed{})\n",
    title(cs),
    cs.files.len(),
    all.len(),
    c.modified,
    c.added,
    c.removed,
    c.moved,
    c.renamed,
    formatting
  ));

  for section in [Section::Code, Section::Tests, Section::Docs] {
    // A file's rows can sit in two sections (a Rust file's own tests), and
    // a file whose only change is outside every declaration still belongs
    // to its own section, so nothing it changed goes unlisted.
    let mut by_file: BTreeMap<&str, (Vec<&Change>, Option<&FileDiff>)> = BTreeMap::new();
    for f in &cs.files {
      let rows: Vec<&Change> = f.rows.iter().filter(|r| r.section == section).collect();
      let own = f.section == section;
      let loose = own && (!f.outside.is_empty() || !f.outside_base.is_empty() || f.rows.is_empty());
      if rows.is_empty() && !loose {
        continue;
      }
      by_file.insert(f.path(), (rows, own.then_some(f)));
    }
    if by_file.is_empty() {
      continue;
    }
    let total: usize = by_file.values().map(|(r, _)| r.len()).sum();
    let formatting: usize = by_file
      .values()
      .map(|(r, _)| r.iter().filter(|r| format_only(r)).count())
      .sum();
    let listed = total - formatting;
    let mut header = format!(
      "## {}: {} change(s) in {} file(s)",
      section.as_str(),
      total,
      by_file.len()
    );
    if formatting > 0 {
      header.push_str(&format!(", {formatting} of them formatting only"));
    }
    if listed > limit {
      header.push_str(&format!(
        " (showing {limit}; raise --limit to see the rest)"
      ));
    }
    out.push_str(&header);
    out.push('\n');
    let mut budget = limit;
    for (path, (rows, file)) in &by_file {
      let (fmt, real): (Vec<&Change>, Vec<&Change>) = rows.iter().partition(|r| format_only(r));
      if budget == 0 && !real.is_empty() {
        continue;
      }
      out.push_str(&display_path(prefix, path));
      if let Some(f) = file {
        out.push_str(&file_note(prefix, f));
      }
      out.push('\n');
      for r in real.iter().take(budget) {
        out.push_str("  ");
        out.push_str(&row_line(prefix, r));
        out.push('\n');
        if let Some((before, after)) = &r.signature {
          out.push_str(&format!("      - {before}\n      + {after}\n"));
        }
      }
      budget = budget.saturating_sub(real.len());
      if !fmt.is_empty() {
        out.push_str(&format!(
          "  · {} more reformatted only (whitespace or comments)\n",
          fmt.len()
        ));
      }
      if let Some(f) = file {
        if !f.outside.is_empty() {
          out.push_str(&format!(
            "  · outside any declaration: {}\n",
            ranges(&f.outside)
          ));
        }
        if !f.outside_base.is_empty() {
          out.push_str(&format!(
            "  · removed outside any declaration: {} at the base\n",
            ranges(&f.outside_base)
          ));
        }
      }
    }
  }

  let others: Vec<&FileDiff> = cs
    .files
    .iter()
    .filter(|f| f.section == Section::Other)
    .collect();
  if !others.is_empty() {
    let mut header = format!("## other files: {}", others.len());
    if others.len() > limit {
      header.push_str(&format!(
        " (showing {limit}; raise --limit to see the rest)"
      ));
    }
    out.push_str(&header);
    out.push('\n');
    for f in others.iter().take(limit) {
      out.push_str(&display_path(prefix, f.path()));
      out.push_str(&file_note(prefix, f));
      out.push('\n');
    }
  }
  out
}

/// `  +3 -1 (renamed from x)`: what the file-level listing says about it.
fn file_note(prefix: &str, f: &FileDiff) -> String {
  let mut s = String::new();
  match (f.change.insertions, f.change.deletions) {
    (Some(a), Some(d)) => s.push_str(&format!("  +{a} -{d}")),
    _ => s.push_str("  binary"),
  }
  match f.change.status {
    FileStatus::Added => s.push_str(" (new file)"),
    FileStatus::Deleted => s.push_str(" (deleted)"),
    FileStatus::Renamed | FileStatus::Copied => {
      if let Some(o) = &f.change.old_path {
        let verb = if f.change.status == FileStatus::Renamed {
          "renamed"
        } else {
          "copied"
        };
        s.push_str(&format!(" ({verb} from {})", display_path(prefix, o)));
      }
    }
    FileStatus::TypeChanged => s.push_str(" (type changed)"),
    FileStatus::Unmerged => s.push_str(" (unmerged)"),
    FileStatus::Modified => {}
  }
  let c = &f.change;
  match (c.base_special(), c.head_special()) {
    (None, None) => {}
    // A file on the other side, read as one: its declarations are rows.
    (Some(k), None) if c.new_path.is_some() && c.old_path.is_some() => {
      s.push_str(&format!(" (was a {k})"))
    }
    (None, Some(k)) if c.new_path.is_some() && c.old_path.is_some() => {
      s.push_str(&format!(" (now a {k})"))
    }
    (Some(k), _) | (_, Some(k)) => s.push_str(&format!(" ({k}, not read)")),
  }
  s
}

/// One row as JSON.
pub fn row_json(r: &Change) -> serde_json::Value {
  let mut v = serde_json::json!({
    "status": r.status.as_str(),
    "kind": r.kind,
    "name": r.name,
    "qualified_name": r.qualified_name,
    "section": r.section.as_str(),
    "parts": r.parts.iter().map(|p| p.as_str()).collect::<Vec<_>>(),
  });
  let o = v.as_object_mut().expect("an object");
  if let Some(l) = r.lines {
    o.insert("lines".into(), serde_json::json!([l.0, l.1]));
  }
  if let Some(l) = r.old_lines {
    o.insert("old_lines".into(), serde_json::json!([l.0, l.1]));
  }
  if let Some(q) = &r.old_qualified_name {
    o.insert("old_qualified_name".into(), serde_json::json!(q));
  }
  if let Some(p) = &r.old_path {
    o.insert("old_path".into(), serde_json::json!(p));
  }
  if let Some((b, a)) = &r.signature {
    o.insert(
      "signature".into(),
      serde_json::json!({ "before": b, "after": a }),
    );
  }
  if r.members > 0 {
    o.insert("members".into(), serde_json::json!(r.members));
  }
  if let Some(p) = &r.parent {
    o.insert("parent".into(), serde_json::json!(p));
  }
  v
}

/// The two sides, as JSON.
pub fn sides_json(cs: &ChangeSet) -> (serde_json::Value, serde_json::Value) {
  use super::range::Side;
  let side = |s: &Side| match s {
    Side::Commit(c) => serde_json::json!({ "commit": c }),
    Side::Index => serde_json::json!({ "index": true }),
    Side::Worktree => serde_json::json!({ "worktree": true }),
    Side::Empty => serde_json::json!({ "empty": true }),
  };
  (side(&cs.range.base), side(&cs.range.head))
}

/// `diff` as JSON (`ast-bro.diff.v1`): files in path order, each with its
/// rows, and per-section totals beside what the cap let through.
pub fn json(cs: &ChangeSet, limit: usize, pretty: bool) -> String {
  let (base, head) = sides_json(cs);
  let mut shown_in: BTreeMap<Section, usize> = BTreeMap::new();
  let mut total_in: BTreeMap<Section, usize> = BTreeMap::new();
  let files: Vec<serde_json::Value> = cs
    .files
    .iter()
    .map(|f| {
      let rows: Vec<serde_json::Value> = f
        .rows
        .iter()
        .filter(|r| {
          *total_in.entry(r.section).or_default() += 1;
          let shown = shown_in.entry(r.section).or_default();
          if *shown < limit {
            *shown += 1;
            true
          } else {
            false
          }
        })
        .map(row_json)
        .collect();
      let mut v = serde_json::json!({
        "path": f.path(),
        "status": f.change.status.as_str(),
        "section": f.section.as_str(),
        "changes": rows,
      });
      let o = v.as_object_mut().expect("an object");
      if let Some(old) = &f.change.old_path {
        if Some(old.as_str()) != f.change.new_path.as_deref() && f.change.new_path.is_some() {
          o.insert("old_path".into(), serde_json::json!(old));
        }
      }
      if let Some(l) = f.language {
        o.insert("language".into(), serde_json::json!(l));
      }
      match (f.change.insertions, f.change.deletions) {
        (Some(a), Some(d)) => {
          o.insert("insertions".into(), serde_json::json!(a));
          o.insert("deletions".into(), serde_json::json!(d));
        }
        _ => {
          o.insert("binary".into(), serde_json::json!(true));
        }
      }
      if !f.outside.is_empty() {
        o.insert("outside".into(), serde_json::json!(f.outside));
      }
      if !f.outside_base.is_empty() {
        o.insert("outside_base".into(), serde_json::json!(f.outside_base));
      }
      v
    })
    .collect();
  let all: Vec<&Change> = cs.rows().map(|(_, r)| r).collect();
  let c = counts(all.iter().copied());
  let sections: serde_json::Map<String, serde_json::Value> = total_in
    .iter()
    .map(|(s, t)| {
      let shown = shown_in.get(s).copied().unwrap_or(0);
      (
        s.as_str().to_string(),
        serde_json::json!({ "total": t, "shown": shown, "truncated": shown < *t }),
      )
    })
    .collect();
  let doc = serde_json::json!({
    "schema": JSON_SCHEMA_DIFF,
    "range": cs.range.spec,
    "label": cs.range.label,
    "base": base,
    "head": head,
    "summary": {
      "files": cs.files.len(),
      "changes": all.len(),
      "formatting_only": c.formatting,
      "modified": c.modified,
      "added": c.added,
      "removed": c.removed,
      "moved": c.moved,
      "renamed": c.renamed,
    },
    "sections": sections,
    "files": files,
  });
  if pretty {
    serde_json::to_string_pretty(&doc).unwrap_or_else(|_| doc.to_string())
  } else {
    doc.to_string()
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn printable_escapes_control_characters() {
    assert_eq!(printable("plain/path.rs"), "plain/path.rs");
    assert_eq!(printable("evil\u{1b}[2Jname"), "evil\\u{1b}[2Jname");
  }

  #[test]
  fn display_path_is_relative_to_where_the_command_ran() {
    assert_eq!(display_path("", "src/a.rs"), "src/a.rs");
    assert_eq!(display_path("src/", "src/a.rs"), "a.rs");
    assert_eq!(display_path("src/x/", "tests/b.rs"), "../../tests/b.rs");
  }
}
