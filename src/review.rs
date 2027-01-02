//! `review`: the brief a reviewer reads before the diff — what a change
//! touches beyond the lines it edits.
//!
//! It is `diff` read against the call graph at the head of the range:
//! signature changes with every call site and whether the change updated it,
//! removed declarations still named somewhere, types whose members changed
//! with their construction sites, the calls each function started or stopped
//! making, and which tests statically reach what changed. Static only, and
//! every section says when it is a guess (an unresolved call site matched by
//! name) or a cut (a depth that ran out), never a text match presented as a
//! result.
//!
//! The graph at the head is the working tree's own cache when the head is
//! what is checked out; otherwise the head is written out of the object
//! store into a temporary tree and its graph is built there.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::adapters::cpp::PROTOTYPE;
use crate::calls::graph::{CallEdge, CallGraph, CallTarget, Qn};
use crate::changes::compare::Part;
use crate::changes::range::Side;
use crate::changes::{Change, ChangeSet, FileDiff, Section, Status};
use crate::core::{DeclarationKind, ReceiverScope};
use crate::git::Repo;
use crate::graph_cache::UnifiedGraph;

pub const JSON_SCHEMA_REVIEW: &str = "ast-bro.review.v1";

/// A call site, construction or implementation at the head.
#[derive(Debug, Clone)]
pub struct Site {
  pub file: String,
  pub line: u32,
  /// The enclosing declaration, as the call graph names it after its file.
  pub caller: String,
  /// Whether that declaration is one this change touched.
  pub changed: bool,
}

/// A declaration whose signature or visibility changed, and its callers.
pub struct ApiChange {
  pub path: String,
  pub row: Change,
  /// Resolved call sites (constructions, for a type).
  pub sites: Vec<Site>,
  /// Unresolved call sites that name it.
  pub possible: Vec<Site>,
  /// When several project declarations share the name, how many: the
  /// unresolved sites are evidence about all of them, so they are counted,
  /// not listed (`callers` does the same).
  pub possible_shared: Option<(usize, usize)>,
}

/// A removed declaration something at the head still names.
pub struct StillNamed {
  pub path: String,
  pub row: Change,
  /// The name the call sites use: the removed declaration's, or the one a
  /// renamed declaration had.
  pub name: String,
  pub sites: Vec<Site>,
}

/// A type whose members changed, and the code that builds or implements it.
pub struct MembersChanged {
  pub path: String,
  pub type_name: String,
  pub kind: String,
  pub line: Option<usize>,
  pub added: Vec<String>,
  pub removed: Vec<String>,
  /// Members whose own signature or type changed.
  pub changed: Vec<String>,
  /// `construction` or `implementation`.
  pub site_kind: &'static str,
  pub sites: Vec<Site>,
}

/// A changed function and the tests that reach it.
pub struct Reach {
  pub path: String,
  pub row: Change,
  pub tests: Vec<String>,
}

pub struct Brief {
  pub cs: ChangeSet,
  /// Where the head's call graph came from.
  pub graph_from: String,
  pub depth: usize,
  pub api: Vec<ApiChange>,
  pub still_named: Vec<StillNamed>,
  pub members: Vec<MembersChanged>,
  pub calls: Vec<(String, Change)>,
  pub reached: Vec<Reach>,
  pub unreached: Vec<(String, Change)>,
  /// Whether `depth` cut any test walk short.
  pub frontier_truncated: bool,
  /// Per test file: rows the change added, modified, removed there.
  pub tests_changed: Vec<(String, usize, usize, usize)>,
  pub tally: Tally,
}

#[derive(Default)]
pub struct Tally {
  pub body: usize,
  pub value: usize,
  pub docs: usize,
  pub format: usize,
  pub other_files: usize,
}

/// The head's call graph, and whatever keeps its tree alive.
struct HeadGraph {
  root: PathBuf,
  graph: Arc<UnifiedGraph>,
  /// A tree written out of the object store, removed on drop.
  mirror: Option<tempfile::TempDir>,
  from: String,
}

impl Drop for HeadGraph {
  fn drop(&mut self) {
    if self.mirror.is_some() {
      crate::graph_cache::shared::forget(&self.root);
    }
  }
}

fn head_graph(repo: &Repo, cs: &ChangeSet) -> Result<HeadGraph, String> {
  let worktree = |from: String| -> Result<HeadGraph, String> {
    // Canonical, as `project_root::find_root_for` gives `callers` its
    // root: the graph cache keys a root by its canonical spelling, and a
    // graph built from another spelling (git's `C:/…` against Windows'
    // `\\?\C:\…`) names every file absolutely.
    let root = repo
      .root
      .canonicalize()
      .map_err(|e| format!("cannot resolve {}: {e}", repo.root.display()))?;
    let graph = crate::graph_cache::ensure_with_calls(&root, false).map_err(|e| e.to_string())?;
    Ok(HeadGraph {
      root,
      graph,
      mirror: None,
      from,
    })
  };
  let tree = match &cs.range.head {
    Side::Worktree => return worktree("the working tree".into()),
    // The index as a tree. One git cannot write (mid-merge, say) is an
    // error: the working tree would answer for different code.
    Side::Index => repo
      .run_str(&["write-tree"])
      .map_err(|e| format!("cannot read the index as a tree: {e}"))?,
    Side::Commit(c) => {
      // The checkout answers for the commit only when nothing differs from
      // it, untracked files included (the walk would read those too), and
      // git is not told to look away from any file: a sparse checkout
      // leaves tracked files out while `status` stays empty, and a file
      // marked skip-worktree or assume-unchanged can differ unreported.
      let clean = repo
        .run_str(&["status", "--porcelain", "--untracked-files=normal"])
        .map(|s| s.is_empty())
        .unwrap_or(false);
      let all_seen = || {
        repo.run(&["ls-files", "-v", "-z"]).is_ok_and(|out| {
          out.split(|b| *b == 0).all(|e| {
            e.first()
              .is_none_or(|t| *t != b'S' && !t.is_ascii_lowercase())
          })
        })
      };
      if repo.resolve_commit("HEAD").as_deref() == Some(c.as_str()) && clean && all_seen() {
        return worktree(format!("the checkout of {}", repo.short(c)));
      }
      c.clone()
    }
    Side::Empty => return Err("the head of the range holds nothing".into()),
  };
  let dir = tempfile::Builder::new()
    .prefix("ast-bro-review-")
    .tempdir()
    .map_err(|e| format!("cannot create a temporary directory: {e}"))?;
  repo.materialize(&tree, &[], dir.path())?;
  // Canonical, as `project_root::find_root_for` makes every other graph
  // root: a temporary directory can sit behind a symlink (`/var` on
  // macOS), and a graph keyed through one spelling of its root names its
  // files absolutely under the other.
  let root = dir
    .path()
    .canonicalize()
    .map_err(|e| format!("cannot resolve {}: {e}", dir.path().display()))?;
  let graph = crate::graph_cache::ensure_with_calls(&root, false).map_err(|e| e.to_string())?;
  let from = match &cs.range.head {
    Side::Index => "the index".to_string(),
    _ => format!("{} (built for this review)", repo.short(&tree)),
  };
  Ok(HeadGraph {
    root,
    graph,
    mirror: Some(dir),
    from,
  })
}

fn qn(path: &str, scope: &[String]) -> Qn {
  if scope.is_empty() {
    Qn::new(path.to_string())
  } else {
    Qn::new(format!("{}::{}", path, scope.join("::")))
  }
}

fn is_callable(k: DeclarationKind) -> bool {
  use DeclarationKind::*;
  matches!(k, Function | Method | Constructor | Destructor | Operator)
}

fn is_type(k: DeclarationKind) -> bool {
  use DeclarationKind::*;
  matches!(k, Class | Struct | Interface | Enum | Record)
}

/// A call-graph name after its file: `src/a.rs::Store::get` → `Store::get`.
fn after_file(q: &Qn) -> String {
  let s = q.as_str();
  match s.split_once("::") {
    Some((_, rest)) => rest.to_string(),
    None => s.to_string(),
  }
}

/// The first segments a call path into the project can start with; see
/// `resolve::path_roots`.
fn project_roots(calls: &CallGraph, root: &Path) -> HashSet<String> {
  use crate::calls::resolve::{path_roots, rust_crate_names};
  let qns = || calls.forward.keys().chain(calls.types.keys());
  path_roots(
    rust_crate_names(root, qns().chain(&calls.namespaces)),
    qns(),
    calls.namespaces.iter(),
  )
}

/// Build the brief for `cs`.
pub fn brief(repo: &Repo, cs: ChangeSet, depth: usize) -> Result<Brief, String> {
  let head = head_graph(repo, &cs)?;
  let calls: &CallGraph = head
    .graph
    .calls
    .as_ref()
    .ok_or("the call graph is unavailable")?;

  // What the change touched at the head, as the call graph names it. An
  // added declaration is listed once, at the outermost one, and what it
  // holds (a new type's methods) is new as well.
  let touched: HashSet<String> = cs
    .rows()
    .filter(|(_, r)| r.status != Status::Removed)
    .map(|(f, r)| qn(f.path(), &r.scope).to_string())
    .collect();
  let added: Vec<String> = cs
    .rows()
    .filter(|(_, r)| r.status == Status::Added)
    .map(|(f, r)| format!("{}::", qn(f.path(), &r.scope).0))
    .collect();
  let is_touched = |q: &str| touched.contains(q) || added.iter().any(|a| q.starts_with(a.as_str()));
  // Whether the change touched a call in no declaration, where a file itself calls (#345).
  let files: HashMap<&str, &FileDiff> = cs.files.iter().map(|f| (f.path(), f)).collect();
  let is_changed_call = |file: &str, e: &CallEdge| {
    let name = e.target.name_or_raw();
    let name = name.rsplit([':', '.']).next().unwrap_or_default();
    let line = e.line as usize;
    files.get(file).is_some_and(|f| {
      let here = f.changed_calls.get(&line).into_iter().flatten();
      let named = here.clone().filter(|(n, _)| n == name);
      let named: Vec<bool> = named.map(|(_, is_changed)| *is_changed).collect();
      if !named.is_empty() {
        return named.contains(&true);
      }
      // Under another name, as `sum` after `import { total as sum }`, it is any of the line.
      let mut lines = f.outside.iter();
      here.clone().any(|(_, is_changed)| *is_changed)
        || lines.any(|(first, last)| (*first..=*last).contains(&line))
    })
  };
  let site = |e: &CallEdge| {
    let file = e.file.to_string_lossy().replace('\\', "/");
    let changed = match e.source.name() == crate::calls::build::TOP_LEVEL {
      true => is_changed_call(&file, e),
      false => is_touched(e.source.as_str()),
    };
    Site {
      file,
      line: e.line,
      caller: after_file(&e.source),
      changed,
    }
  };

  let code = |r: &Change| r.section == Section::Code;
  let removed_names: HashSet<String> = cs
    .rows()
    .filter(|(_, r)| r.status == Status::Removed)
    .map(|(_, r)| r.name.clone())
    .collect();
  let roots = project_roots(calls, &head.root);
  let marks = crate::test_marks::TestMarks::new(calls);
  let mut api = Vec::new();
  let mut still_named: Vec<StillNamed> = Vec::new();
  let mut calls_delta = Vec::new();
  let mut reached = Vec::new();
  let mut unreached = Vec::new();
  let mut frontier_truncated = false;
  let mut tally = Tally::default();
  let mut members: BTreeMap<(String, String), MembersChanged> = BTreeMap::new();
  // Built on the first removal that needs it: one pass over the edges
  // rather than one per removed declaration.
  let mut unresolved: Option<UnresolvedByName> = None;

  for (f, r) in cs.rows() {
    if !code(r) {
      continue;
    }
    let path = f.path().to_string();
    let target = qn(&path, &r.scope);
    let callable = is_callable(r.decl_kind);
    let typ = is_type(r.decl_kind);
    let field = crate::changes::compare::field_like(r.decl_kind);
    let sig_or_vis = r.parts.iter().any(|p| matches!(p, Part::Sig | Part::Vis));
    let mut placed = false;

    // A member that came, went, or changed its type or visibility, under
    // the type that holds it.
    if let (Some(parent), Some(pk)) = (&r.parent, r.parent_kind) {
      let came_or_went = matches!(r.status, Status::Added | Status::Removed);
      let renamed = r.old_qualified_name.is_some() && r.old_path.is_none();
      if is_type(pk) && (came_or_went || renamed || (field && sig_or_vis)) {
        let entry = members
          .entry((path.clone(), parent.clone()))
          .or_insert_with(|| MembersChanged {
            path: path.clone(),
            type_name: parent.clone(),
            kind: pk.to_string(),
            line: None,
            added: Vec::new(),
            removed: Vec::new(),
            changed: Vec::new(),
            site_kind: "construction",
            sites: Vec::new(),
          });
        match r.status {
          Status::Added => entry.added.push(r.name.clone()),
          Status::Removed => entry.removed.push(r.name.clone()),
          _ => entry.changed.push(match &r.old_qualified_name {
            Some(old) => format!("{}→{}", old.rsplit('.').next().unwrap_or(old), r.name),
            None => r.name.clone(),
          }),
        }
        placed = true;
      }
    }

    if (callable || typ) && r.status != Status::Removed && sig_or_vis {
      let mut sites: Vec<Site> = if typ {
        crate::calls::cli::collect_type_callers(calls, &target)
          .constructions
          .iter()
          .map(&site)
          .collect()
      } else {
        calls.callers_of(&target).map(&site).collect()
      };
      sites.sort_by(|a, b| (a.changed, &a.file, a.line).cmp(&(b.changed, &b.file, b.line)));
      sites.dedup_by(|a, b| a.file == b.file && a.line == b.line && a.caller == b.caller);
      // A type a plain call builds has possible callers, as a function does.
      let by_call = calls.types.get(&target).is_some_and(|m| m.by_call);
      let (possible, possible_shared) = if callable || by_call {
        let listed = |s: &Site| {
          let same = |t: &Site| (&t.file, t.line, &t.caller) == (&s.file, s.line, &s.caller);
          sites.iter().any(same)
        };
        let unresolved: Vec<Site> = crate::calls::traverse::unattributed_callers(
          calls,
          &head.graph.deps,
          std::slice::from_ref(&target),
        )
        .iter()
        .map(&site)
        .filter(|s| !listed(s))
        .collect();
        let declarers =
          crate::calls::traverse::name_declarers(calls, std::slice::from_ref(&target));
        if declarers > 1 && !unresolved.is_empty() {
          (Vec::new(), Some((unresolved.len(), declarers)))
        } else {
          (unresolved, None)
        }
      } else {
        (Vec::new(), None)
      };
      api.push(ApiChange {
        path: path.clone(),
        row: r.clone(),
        sites,
        possible,
        possible_shared,
      });
      placed = true;
    }

    // A declaration that is gone, or that is now called something else:
    // what still calls it by the name it had.
    let old_name = match r.status {
      Status::Removed => Some(r.name.clone()),
      Status::Renamed | Status::Moved => r
        .old_qualified_name
        .as_deref()
        .map(|q| q.rsplit('.').next().unwrap_or(q).to_string())
        .filter(|old| *old != r.name),
      _ => None,
    };
    if let (true, Some(old_name)) = (callable || typ, old_name) {
      let unresolved = unresolved.get_or_insert_with(|| UnresolvedByName::new(calls));
      let owner = r
        .parent
        .as_deref()
        .map(|p| p.rsplit('.').next().unwrap_or(p).to_string());
      // A moved declaration's old callers name its old module.
      let old_path = r.old_path.as_deref().unwrap_or(&path);
      let module = crate::calls::resolve::module_name(old_path);
      let dirs: Vec<&str> = Path::new(old_path)
        .parent()
        .into_iter()
        .flat_map(Path::iter)
        .filter_map(|d| d.to_str())
        .collect();
      let sites = unresolved.sites(&old_name, typ, owner.as_deref(), &module, &dirs, &site);
      if !sites.is_empty() {
        still_named.push(StillNamed {
          path: path.clone(),
          row: r.clone(),
          name: old_name,
          sites,
        });
        placed = true;
      }
      placed |= r.status == Status::Removed;
    }

    // Calls to the project's own declarations only: a method on a string
    // or an iterator says nothing a reviewer needs from this section. A call
    // through a path is the project's only when the path starts in the
    // project: `std::fs::read` is not, whatever `read` the project declares,
    // while `Settings::new()` is when the file imports `Settings` from it.
    let in_project = |module: &str| {
      module.starts_with('.')
        || module
          .split(['/', ':', '.'])
          .find(|s| !s.is_empty())
          .is_some_and(|m| matches!(m, "crate" | "self" | "super") || roots.contains(m))
    };
    let project = |c: &String| {
      let bare = c.rsplit(['.', ':']).next().unwrap_or(c);
      let known = calls.symbol_table.contains_key(bare)
        || calls
          .type_by_name
          .keys()
          .any(|k| k.rsplit(':').next() == Some(bare))
        || removed_names.contains(bare);
      let starts_here = match c.split_once("::") {
        None => true,
        Some((first, _)) => {
          matches!(first, "crate" | "self" | "super" | "Self")
            || roots.contains(first)
            || calls.type_by_name.contains_key(first)
            || removed_names.contains(first)
            || f
              .imports
              .iter()
              .any(|b| b.local == first && in_project(&b.module))
        }
      };
      known && starts_here
    };
    let mut delta = r.clone();
    delta.calls_added.retain(|c| project(c));
    delta.calls_removed.retain(|c| project(c));
    if !delta.calls_added.is_empty() || !delta.calls_removed.is_empty() {
      calls_delta.push((path.clone(), delta));
      placed = true;
    }

    // Tests that reach a function whose behaviour may have changed, through
    // the callers' cone. A reformat or a doc edit asks no such question.
    let behaviour = r.status != Status::Modified
      || r
        .parts
        .iter()
        .any(|p| matches!(p, Part::Body | Part::Sig | Part::Value));
    if callable
      && r.status != Status::Removed
      && behaviour
      && calls.callable_meta.contains_key(&target)
    {
      let info =
        crate::calls::traverse::callers_info(calls, &target, depth, crate::UNLIMITED, |_| true);
      frontier_truncated |= info.frontier_truncated;
      let mut tests: Vec<String> = info
        .hits
        .iter()
        .filter(|h| marks.is_test(&h.edge.file, &h.edge.source))
        // One that calls itself is not reached by that (#190).
        .filter(|h| h.edge.source != target)
        // The full name, file included: two files' `tests::parses` are two
        // tests.
        .map(|h| h.edge.source.as_str().to_string())
        .collect();
      tests.sort();
      tests.dedup();
      if tests.is_empty() {
        unreached.push((path.clone(), r.clone()));
      } else {
        reached.push(Reach {
          path: path.clone(),
          row: r.clone(),
          tests,
        });
      }
    }

    // A change none of the sections above shows is counted, not listed.
    if !placed && r.status == Status::Modified {
      if r.parts == [Part::Format] {
        tally.format += 1;
      } else if r.parts.contains(&Part::Body) {
        tally.body += 1;
      } else if r.parts.contains(&Part::Value) {
        tally.value += 1;
      } else if r.parts.contains(&Part::Docs) {
        tally.docs += 1;
      }
    }
  }

  // Who builds (or, for an interface, implements) each type whose members
  // changed.
  let mut members: Vec<MembersChanged> = members.into_values().collect();
  for m in &mut members {
    let type_scope: Vec<String> = m.type_name.split('.').map(str::to_string).collect();
    let type_qn = qn(&m.path, &type_scope);
    let group = crate::calls::cli::collect_type_callers(calls, &type_qn);
    m.line = calls.types.get(&type_qn).map(|t| t.line as usize);
    let interface = matches!(m.kind.as_str(), "interface" | "trait");
    if interface {
      m.site_kind = "implementation";
      m.sites = group
        .implementations
        .iter()
        .map(|h| Site {
          file: h.file.to_string_lossy().replace('\\', "/"),
          line: h.line,
          caller: after_file(&h.qn),
          changed: is_touched(h.qn.as_str()),
        })
        .collect();
    } else {
      m.sites = group.constructions.iter().map(&site).collect();
    }
    m.sites
      .sort_by(|a, b| (a.changed, &a.file, a.line).cmp(&(b.changed, &b.file, b.line)));
    m.sites
      .dedup_by(|a, b| a.file == b.file && a.line == b.line);
  }

  let mut tests_changed: BTreeMap<String, (usize, usize, usize)> = BTreeMap::new();
  for (f, r) in cs.rows().filter(|(_, r)| r.section == Section::Tests) {
    let e = tests_changed.entry(f.path().to_string()).or_default();
    match r.status {
      Status::Added => e.0 += 1,
      Status::Removed => e.2 += 1,
      _ => e.1 += 1,
    }
  }
  // A function that went with its prototype is named once. It has the full name of the
  // prototype or, as `void Alpha::run() { … }`, not all of its scopes. One that was renamed
  // has another name by now, so it goes by the one that the calls use.
  let calls_of = |s: &StillNamed, scopes: &[String]| {
    let name = [scopes, std::slice::from_ref(&s.name)].concat();
    let site = move |at: &Site| (name.clone(), at.file.clone(), at.line);
    s.sites.iter().map(site).collect::<Vec<_>>()
  };
  // `namespace A::B {` is one of them in the row.
  let scopes_of = |s: &StillNamed| -> Vec<String> {
    let around = &s.row.scope[..s.row.scope.len().saturating_sub(1)];
    let each = around.iter().flat_map(|scope| scope.split("::"));
    each.map(str::to_string).collect()
  };
  let functions = still_named.iter().filter(|s| s.row.kind != PROTOTYPE);
  let listed = functions.flat_map(|s| calls_of(s, &scopes_of(s)));
  let listed: HashSet<_> = listed.collect();
  let is_listed = |s: &StillNamed| {
    let scopes = scopes_of(s);
    let has_all = |n| {
      let calls = calls_of(s, &scopes[..n]);
      calls.iter().all(|site| listed.contains(site))
    };
    (0..=scopes.len()).any(has_all)
  };
  still_named.retain(|s| s.row.kind != PROTOTYPE || !is_listed(s));
  tally.other_files = cs
    .files
    .iter()
    .filter(|f| f.section == Section::Other)
    .count();

  let graph_from = head.from.clone();
  drop(head);
  Ok(Brief {
    cs,
    graph_from,
    depth,
    api,
    still_named,
    members,
    calls: calls_delta,
    reached,
    unreached,
    frontier_truncated,
    tests_changed: tests_changed
      .into_iter()
      .map(|(p, (a, m, r))| (p, a, m, r))
      .collect(),
    tally,
  })
}

/// The call sites at the head that resolve to nothing, by the name they
/// use: what still refers to a declaration the change removed. Calls on a
/// type as a receiver (`Foo::new()`) are kept apart, for a removed type.
struct UnresolvedByName<'g> {
  by_name: HashMap<String, Vec<&'g CallEdge>>,
  by_receiver: HashMap<String, Vec<&'g CallEdge>>,
  /// Rust calls through a path that starts outside the project at the
  /// head (`CallEdge::path_root`), by name: `utilities::read()` once the
  /// change removed `mod utilities;`.
  outside: HashMap<String, Vec<&'g CallEdge>>,
}

impl<'g> UnresolvedByName<'g> {
  fn new(calls: &'g CallGraph) -> Self {
    let tail = |s: &str| {
      let s = s.rsplit("::").next().unwrap_or(s);
      s.rsplit('.').next().unwrap_or(s).to_string()
    };
    let mut by_name: HashMap<String, Vec<&CallEdge>> = HashMap::new();
    let mut by_receiver: HashMap<String, Vec<&CallEdge>> = HashMap::new();
    let mut outside: HashMap<String, Vec<&CallEdge>> = HashMap::new();
    // A call of a value, such as a parameter, or on a global of the runtime names no declaration.
    let is_named = |e: &&CallEdge| {
      !matches!(
        e.receiver_scope,
        ReceiverScope::Own | ReceiverScope::Runtime
      )
    };
    for edges in calls.forward.values() {
      for e in edges.iter().filter(is_named) {
        // An external target is resolved, to another package: it does not
        // name a project declaration, whatever its last segment says.
        match &e.target {
          CallTarget::Bare(s) => by_name.entry(tail(s)).or_default().push(e),
          CallTarget::External(s) if e.path_root.is_some() => {
            outside.entry(tail(s)).or_default().push(e)
          }
          _ => {}
        }
        if let Some(r) = e.receiver.as_deref() {
          by_receiver.entry(tail(r)).or_default().push(e);
        }
      }
    }
    UnresolvedByName {
      by_name,
      by_receiver,
      outside,
    }
  }

  /// The sites that may call `name`, declared in `module` (see
  /// [`crate::calls::resolve::module_name`]) in the folders `dirs`,
  /// under the type `owner` when it is a member. A call qualified by some
  /// other path (`serde_json::from_str`) is not one of them: a removed
  /// free function is called bare, through `self` / `crate` / `super`, or
  /// through its own module; a removed method through its type, `self`, or
  /// a value whose type nothing here knows.
  fn sites(
    &self,
    name: &str,
    is_type: bool,
    owner: Option<&str>,
    module: &str,
    dirs: &[&str],
    site: &dyn Fn(&CallEdge) -> Site,
  ) -> Vec<Site> {
    let admits = |e: &CallEdge| {
      let Some(r) = e.receiver.as_deref().filter(|r| !r.is_empty()) else {
        return true;
      };
      let tail = r.rsplit("::").next().unwrap_or(r);
      let tail = tail.rsplit('.').next().unwrap_or(tail);
      if matches!(r, "self" | "Self" | "this" | "crate" | "super") {
        return true;
      }
      match owner {
        Some(t) => tail == t || tail.chars().next().is_some_and(char::is_lowercase),
        None => tail == module,
      }
    };
    let mut out: Vec<Site> = self
      .by_name
      .get(name)
      .into_iter()
      .flatten()
      .filter(|e| admits(e))
      .map(|e| site(e))
      .collect();
    // A free function of a removed module is still called through the
    // module's path, which now starts outside the project: `a::b::read()`
    // for `src/a/b.rs`. The path ends at the module, and each name before
    // it is a folder of the file; a path from another root
    // (`std::fs::read`) is not such a call. Nor is one whose `use` leads
    // to another root (`fs::read()` after `use std::fs;`): the path's
    // root (`CallEdge::path_root`) is the module or one of its folders.
    // The path is read as written (`b::read()` after `use a::b;`) and with
    // its first name replaced by the root its `use` leads to
    // (`renamed::b::read()` after `use a as renamed;` is `a::b::read()`),
    // as the resolver follows it. A path from `::` is read without it
    // (`::a::b::read()` is `a::b::read()`), as main reads it.
    let module_path = |e: &CallEdge| {
      let receiver = e.receiver.as_deref().unwrap_or("");
      let receiver = receiver.strip_prefix("::").unwrap_or(receiver);
      let Some(root) = e.path_root.as_deref() else {
        return false;
      };
      if !(root == module || dirs.contains(&root)) {
        return false;
      }
      let ends_at_module = |segs: &[&str]| {
        segs
          .split_last()
          .is_some_and(|(last, before)| *last == module && before.iter().all(|s| dirs.contains(s)))
      };
      let mut segs: Vec<&str> = receiver.split("::").collect();
      if ends_at_module(&segs) {
        return true;
      }
      segs[0] = root;
      ends_at_module(&segs)
    };
    if owner.is_none() {
      out.extend(
        self
          .outside
          .get(name)
          .into_iter()
          .flatten()
          .filter(|e| module_path(e))
          .map(|e| site(e)),
      );
    }
    if is_type {
      out.extend(
        self
          .by_receiver
          .get(name)
          .into_iter()
          .flatten()
          .map(|e| site(e)),
      );
    }
    out.sort_by(|a, b| (&a.file, a.line).cmp(&(&b.file, b.line)));
    out.dedup_by(|a, b| a.file == b.file && a.line == b.line);
    out
  }
}

// ---------------------------------------------------------------- text

fn sites_text(out: &mut String, label: &str, sites: &[Site], limit: usize) {
  let unchanged = sites.iter().filter(|s| !s.changed).count();
  if sites.is_empty() {
    out.push_str(&format!("    {label} at the head: none\n"));
    return;
  }
  let verdict = if unchanged == 0 {
    "all in declarations this change touched".to_string()
  } else {
    format!("{unchanged} in declarations this change did not touch")
  };
  out.push_str(&format!(
    "    {label} at the head: {} ({verdict})\n",
    sites.len()
  ));
  for s in sites.iter().take(limit) {
    out.push_str(&format!(
      "      {}:{}  {}{}\n",
      s.file,
      s.line,
      s.caller,
      if s.changed { "" } else { "  (unchanged)" }
    ));
  }
  if sites.len() > limit {
    out.push_str(&format!(
      "      … {} more (raise --limit to see them)\n",
      sites.len() - limit
    ));
  }
}

/// `… 3 more (raise --limit to see them)` under a list the cap cut.
fn more_line(out: &mut String, total: usize, limit: usize) {
  if total > limit {
    out.push_str(&format!(
      "      … {} more (raise --limit to see them)\n",
      total - limit
    ));
  }
}

fn section_header(out: &mut String, title: &str, total: usize, limit: usize) {
  out.push_str(&format!("## {title}: {total}"));
  if total > limit {
    out.push_str(&format!(
      " (showing {limit}; raise --limit to see the rest)"
    ));
  }
  out.push('\n');
}

fn at(path: &str, line: Option<(usize, usize)>) -> String {
  match line {
    Some((s, _)) => format!("{path}:{s}"),
    None => path.to_string(),
  }
}

fn parts(r: &Change) -> String {
  r.parts
    .iter()
    .map(|p| p.as_str())
    .collect::<Vec<_>>()
    .join(",")
}

/// The brief as text.
pub fn text(b: &Brief, limit: usize) -> String {
  let mut out = String::new();
  let title = crate::changes::render::title(&b.cs);
  let rows = b.cs.rows().count();
  if b.cs.files.is_empty() {
    out.push_str(&format!("# review {title}: no changes\n"));
    return out;
  }
  out.push_str(&format!(
    "# review {title}: {} file(s), {} declaration(s) changed; call graph of {}\n",
    b.cs.files.len(),
    rows,
    b.graph_from
  ));

  if !b.api.is_empty() {
    section_header(
      &mut out,
      "signature and visibility changes",
      b.api.len(),
      limit,
    );
    for a in b.api.iter().take(limit) {
      out.push_str(&format!(
        "{} {} {}  {}  {}\n",
        a.row.status.mark(),
        a.row.kind,
        a.row.qualified_name,
        at(&a.path, a.row.lines),
        parts(&a.row)
      ));
      if let Some((before, after)) = &a.row.signature {
        out.push_str(&format!("    - {before}\n    + {after}\n"));
      }
      let label = if is_type(a.row.decl_kind) {
        "constructions"
      } else {
        "callers"
      };
      // The call graph has the callers at the definition.
      if a.row.kind != PROTOTYPE {
        sites_text(&mut out, label, &a.sites, limit);
      }
      if let Some((n, declarers)) = a.possible_shared {
        out.push_str(&format!(
          "    possible: {n} unresolved call site(s) name `{}`, which {declarers} project declarations share; not listed\n",
          a.row.name
        ));
      } else if !a.possible.is_empty() {
        out.push_str(&format!(
          "    possible: {} unresolved call site(s) name `{}`\n",
          a.possible.len(),
          a.row.name
        ));
        for s in a.possible.iter().take(limit) {
          out.push_str(&format!("      {}:{}  {}\n", s.file, s.line, s.caller));
        }
        more_line(&mut out, a.possible.len(), limit);
      }
    }
  }

  if !b.still_named.is_empty() {
    section_header(
      &mut out,
      "still called by a name that is gone",
      b.still_named.len(),
      limit,
    );
    for s in b.still_named.iter().take(limit) {
      let now = if s.row.status == Status::Removed {
        format!("(was {})", at(&s.path, s.row.old_lines))
      } else {
        format!(
          "(now {} at {})",
          s.row.qualified_name,
          at(&s.path, s.row.lines)
        )
      };
      out.push_str(&format!(
        "{} {} {}  {}\n",
        s.row.status.mark(),
        s.row.kind,
        s.name,
        now
      ));
      out.push_str(&format!(
        "    {} unresolved call site(s) name `{}`\n",
        s.sites.len(),
        s.name
      ));
      for site in s.sites.iter().take(limit) {
        out.push_str(&format!(
          "      {}:{}  {}\n",
          site.file, site.line, site.caller
        ));
      }
      more_line(&mut out, s.sites.len(), limit);
    }
  }

  if !b.members.is_empty() {
    section_header(
      &mut out,
      "types whose members changed",
      b.members.len(),
      limit,
    );
    for m in b.members.iter().take(limit) {
      let mut what: Vec<String> = Vec::new();
      what.extend(m.added.iter().map(|n| format!("+{n}")));
      what.extend(m.removed.iter().map(|n| format!("-{n}")));
      what.extend(m.changed.iter().map(|n| format!("~{n}")));
      out.push_str(&format!(
        "~ {} {}  {}  {}\n",
        m.kind,
        m.type_name,
        at(&m.path, m.line.map(|l| (l, l))),
        what.join(" ")
      ));
      let label = if m.site_kind == "implementation" {
        "implementations"
      } else {
        "constructions"
      };
      sites_text(&mut out, label, &m.sites, limit);
    }
  }

  if !b.calls.is_empty() {
    section_header(&mut out, "calls added or dropped", b.calls.len(), limit);
    for (path, r) in b.calls.iter().take(limit) {
      let mut s = format!("~ {} {}  {}", r.kind, r.qualified_name, at(path, r.lines));
      if !r.calls_added.is_empty() {
        s.push_str(&format!("  + {}", r.calls_added.join(", ")));
      }
      if !r.calls_removed.is_empty() {
        s.push_str(&format!("  - {}", r.calls_removed.join(", ")));
      }
      out.push_str(&s);
      out.push('\n');
    }
  }

  let changed_fns = b.reached.len() + b.unreached.len();
  if changed_fns > 0 || !b.tests_changed.is_empty() {
    out.push_str("## tests\n");
    if changed_fns > 0 {
      out.push_str(&format!(
        "reached statically within depth {}: {} of {} changed function(s){}\n",
        b.depth,
        b.reached.len(),
        changed_fns,
        if b.frontier_truncated {
          " (the walk stopped at the depth with more callers beyond it; raise --depth)"
        } else {
          ""
        }
      ));
      for r in b.reached.iter().take(limit) {
        let shown: Vec<&str> = r.tests.iter().take(3).map(String::as_str).collect();
        let more = if r.tests.len() > 3 {
          format!(" +{} more", r.tests.len() - 3)
        } else {
          String::new()
        };
        out.push_str(&format!(
          "  {}  {}  <- {}{}\n",
          r.row.qualified_name,
          at(&r.path, r.row.lines),
          shown.join(", "),
          more
        ));
      }
      if !b.unreached.is_empty() {
        out.push_str(&format!(
          "no static test path within depth {}: {}\n",
          b.depth,
          b.unreached.len(),
        ));
        let names: Vec<String> = b
          .unreached
          .iter()
          .take(limit)
          .map(|(p, r)| format!("{} ({})", r.qualified_name, at(p, r.lines)))
          .collect();
        out.push_str(&format!("  {}\n", names.join(", ")));
      }
    }
    if !b.tests_changed.is_empty() {
      let list: Vec<String> = b
        .tests_changed
        .iter()
        .map(|(p, a, m, r)| {
          let mut parts = Vec::new();
          if *a > 0 {
            parts.push(format!("{a} added"));
          }
          if *m > 0 {
            parts.push(format!("{m} changed"));
          }
          if *r > 0 {
            parts.push(format!("{r} removed"));
          }
          format!("{p} ({})", parts.join(", "))
        })
        .collect();
      out.push_str(&format!("tests this change touched: {}\n", list.join(", ")));
    }
  }

  let t = &b.tally;
  let mut also: Vec<String> = Vec::new();
  for (n, what) in [
    (t.body, "in the body"),
    (t.value, "in a value"),
    (t.docs, "in the doc comment"),
    (t.format, "in formatting only"),
  ] {
    if n > 0 {
      also.push(format!("{n} {what}"));
    }
  }
  if t.other_files > 0 {
    also.push(format!("{} file(s) no adapter reads", t.other_files));
  }
  if !also.is_empty() {
    let spec = match b.cs.range.spec.as_str() {
      "HEAD" => String::new(),
      s => format!(" {s}"),
    };
    out.push_str(&format!(
      "## also changed: {}; `ast-bro diff{spec}` lists them\n",
      also.join(", ")
    ));
  }
  out
}

// ---------------------------------------------------------------- json

fn sites_json(sites: &[Site], limit: usize) -> serde_json::Value {
  let shown: Vec<serde_json::Value> = sites
    .iter()
    .take(limit)
    .map(|s| {
      serde_json::json!({ "file": s.file, "line": s.line, "caller": s.caller, "changed": s.changed })
    })
    .collect();
  serde_json::json!({
    "total": sites.len(),
    "unchanged": sites.iter().filter(|s| !s.changed).count(),
    "truncated": sites.len() > limit,
    "sites": shown,
  })
}

fn capped<T>(items: &[T], limit: usize, f: impl Fn(&T) -> serde_json::Value) -> serde_json::Value {
  serde_json::json!({
    "total": items.len(),
    "truncated": items.len() > limit,
    "items": items.iter().take(limit).map(f).collect::<Vec<_>>(),
  })
}

fn row_with_path(path: &str, r: &Change) -> serde_json::Value {
  let mut v = crate::changes::render::row_json(r);
  v["path"] = serde_json::json!(path);
  v
}

/// The brief as JSON (`ast-bro.review.v1`).
pub fn json(b: &Brief, limit: usize, pretty: bool) -> String {
  let (base, head) = crate::changes::render::sides_json(&b.cs);
  let doc = serde_json::json!({
    "schema": JSON_SCHEMA_REVIEW,
    "range": b.cs.range.spec,
    "label": b.cs.range.label,
    "base": base,
    "head": head,
    "graph_from": b.graph_from,
    "files": b.cs.files.len(),
    "changes": b.cs.rows().count(),
    "api": capped(&b.api, limit, |a| {
      let mut v = row_with_path(&a.path, &a.row);
      v["sites"] = sites_json(&a.sites, limit);
      match a.possible_shared {
        Some((n, d)) => v["possible"] = serde_json::json!({ "total": n, "shared_by": d, "sites": [] }),
        None => v["possible"] = sites_json(&a.possible, limit),
      }
      v
    }),
    "still_named": capped(&b.still_named, limit, |s| {
      let mut v = row_with_path(&s.path, &s.row);
      v["called_as"] = serde_json::json!(s.name);
      v["sites"] = sites_json(&s.sites, limit);
      v
    }),
    "members": capped(&b.members, limit, |m| serde_json::json!({
      "path": m.path,
      "type": m.type_name,
      "kind": m.kind,
      "line": m.line,
      "added": m.added,
      "removed": m.removed,
      "changed": m.changed,
      "site_kind": m.site_kind,
      "sites": sites_json(&m.sites, limit),
    })),
    "calls": capped(&b.calls, limit, |(p, r)| {
      let mut v = row_with_path(p, r);
      v["calls_added"] = serde_json::json!(r.calls_added);
      v["calls_removed"] = serde_json::json!(r.calls_removed);
      v
    }),
    "tests": {
      "depth": b.depth,
      "frontier_truncated": b.frontier_truncated,
      "reached": capped(&b.reached, limit, |r| {
        let mut v = row_with_path(&r.path, &r.row);
        v["tests"] = serde_json::json!(r.tests);
        v
      }),
      "unreached": capped(&b.unreached, limit, |(p, r)| row_with_path(p, r)),
      "touched": b.tests_changed.iter().map(|(p, a, m, r)| serde_json::json!({
        "path": p, "added": a, "changed": m, "removed": r,
      })).collect::<Vec<_>>(),
    },
    "also": {
      "body": b.tally.body,
      "value": b.tally.value,
      "docs": b.tally.docs,
      "formatting_only": b.tally.format,
      "other_files": b.tally.other_files,
    },
  });
  if pretty {
    serde_json::to_string_pretty(&doc).unwrap_or_else(|_| doc.to_string())
  } else {
    doc.to_string()
  }
}

// ---------------------------------------------------------------- entry points

/// `review` on the command line; returns the exit code.
pub fn run(
  args: &[String],
  after_dashes: &[PathBuf],
  staged: bool,
  depth: usize,
  limit: usize,
  json_out: bool,
  compact: bool,
) -> i32 {
  use crate::cli_error::{CliError, ErrorKind};
  let repo = match Repo::discover_cwd() {
    Ok(r) => r,
    Err(e) => return CliError::new("review", ErrorKind::BadArgument, e).emit(json_out),
  };
  let cs = crate::changes::cli::split_args(&repo, args, after_dashes).and_then(|(spec, paths)| {
    crate::changes::cli::change_set(&repo, spec.as_deref(), staged, &paths)
  });
  let cs = match cs {
    Ok(cs) => cs,
    Err(r) => return r.into_cli("review").emit(json_out),
  };
  match brief(&repo, cs, depth) {
    Ok(b) => {
      if json_out {
        println!("{}", json(&b, limit, !compact));
      } else {
        print!("{}", text(&b, limit));
      }
      0
    }
    Err(e) => CliError::new("review", ErrorKind::IndexError, e).emit(json_out),
  }
}

#[derive(serde::Deserialize)]
struct McpArgs {
  #[serde(default)]
  range: Option<String>,
  #[serde(default)]
  paths: Vec<PathBuf>,
  #[serde(default)]
  staged: bool,
  #[serde(default = "crate::defaults::impact_depth")]
  depth: usize,
  #[serde(default = "crate::defaults::limit")]
  limit: usize,
  #[serde(default)]
  json: bool,
}

/// `review` over MCP.
pub fn run_mcp(args: serde_json::Value) -> Result<String, String> {
  let a: McpArgs = serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
  let repo = Repo::discover_cwd()?;
  let cs = crate::changes::cli::change_set(&repo, a.range.as_deref(), a.staged, &a.paths)
    .map_err(|r| r.message())?;
  let b = brief(&repo, cs, a.depth)?;
  Ok(if a.json {
    json(&b, a.limit, true)
  } else {
    text(&b, a.limit)
  })
}
