//! Python runs the imports of every block of a module when it loads, and not
//! only those at the top level (#331). One in a function or for type checkers
//! runs later, if at all, so it is an edge, but no part of an import cycle.

mod common;

use common::{stderr, stdout, Repo};

fn repo(files: &[(&str, &str)]) -> Repo {
  let r = Repo::new();
  for (path, text) in files {
    r.write(path, text);
  }
  r
}

/// The lines of `ast-bro <args>`.
fn lines(r: &Repo, args: &[&str]) -> Vec<String> {
  let out = r.run(args);
  assert!(out.status.success(), "{args:?}: {}", stderr(&out));
  stdout(&out).lines().map(|l| l.trim().to_string()).collect()
}

#[test]
fn an_import_counts_wherever_it_stands() {
  let app = "\
from typing import TYPE_CHECKING
import typing as t

try:
    from m.tried import a
except ImportError:
    from m.instead import a
else:
    import m.after
finally:
    import m.last
if a:
    import m.then
elif t:
    import m.other
else:
    import m.third
if TYPE_CHECKING:
    import m.types
else:
    import m.runs
if not t.TYPE_CHECKING:
    import m.runs_too
else:
    import m.types_too
if __name__ == '__main__':
    import m.types_script
with a:
    for x in a:
        import m.loop
while a:
    import m.again
match a:
    case 1:
        import m.case
class Box:
    import m.in_class
    def method(self):
        import m.in_method
@a
def deco():
    if a:
        import m.in_branch
    class Local:
        import m.in_local
async def go():
    def inner():
        import m.in_inner
    return lambda: inner
";
  let (late, runs): (Vec<&str>, Vec<&str>) = app
    .lines()
    .filter_map(|l| l.trim().split("m.").nth(1))
    .filter(|m| !m.contains("CHECKING"))
    .map(|m| m.split(' ').next().unwrap())
    .partition(|m| m.starts_with("types") || m.starts_with("in_") && *m != "in_class");
  assert_eq!((late.len(), runs.len()), (7, 13));
  let mut files = vec![("app.py".to_string(), app.to_string())];
  for m in late.iter().chain(&runs) {
    files.push((format!("m/{m}.py"), "a = 1\n".to_string()));
  }
  let files: Vec<_> = files.iter().map(|(p, t)| (&**p, &**t)).collect();
  let r = repo(&files);
  let found = lines(&r, &["deps", "app.py"]);
  for (modules, mark) in [(&runs, ")"), (&late, ", late)")] {
    for m in modules.iter() {
      let start = format!("m/{m}.py (");
      let line = found.iter().find(|l| l.starts_with(&start));
      let line = line.unwrap_or_else(|| panic!("{m}: {found:#?}"));
      assert_eq!(line.ends_with(", late)"), mark != ")", "{line}");
    }
  }
}

#[test]
fn a_late_import_closes_no_cycle() {
  let late = "def go():\n    import a\n    return a\n";
  for (b, by_default) in [
    (late, false),
    (
      "from typing import TYPE_CHECKING\nif TYPE_CHECKING:\n    import a\n",
      false,
    ),
    (
      "from typing import TYPE_CHECKING\n\n\nclass Box:\n    if TYPE_CHECKING:\n        import a\n",
      false,
    ),
    (
      "try:\n    import a\nexcept ImportError:\n    a = None\n",
      true,
    ),
    ("if __name__ == '__main__':\n    import a\n", false),
    ("if __name__ == 'b':\n    import a\n", true),
    // The same file, once late and once not.
    ("def go():\n    import a\n\nimport a\n", true),
  ] {
    let r = repo(&[("a.py", "import b\n"), ("b.py", b)]);
    let out = r.run(&["cycles", "."]);
    assert_eq!(out.status.code() == Some(3), by_default, "{b}");
    let note = stderr(&out).contains("there are 1 cycle(s), not 0");
    assert_eq!(note, !by_default, "{b}: {}", stderr(&out));
    let out = r.run(&["cycles", ".", "--include-refs"]);
    assert_eq!(out.status.code(), Some(3), "{b}");
  }
  let r = repo(&[("a.py", "import b\n"), ("b.py", late)]);
  let graph = lines(&r, &["graph", ".", "--json", "--compact"]).concat();
  assert!(
    graph.contains(r#""from":"b.py","to":"a.py","kind":"import","line":2,"late":true"#),
    "{graph}"
  );
  // The other way round too.
  for (file, is_late) in [("a.py", true), ("b.py", false)] {
    let args = ["reverse-deps", file, "--depth", "1", "--json", "--compact"];
    let found = lines(&r, &args).concat();
    assert_eq!(found.contains(r#""late":true"#), is_late, "{found}");
  }
}

/// What a file imports later is in reach of its own calls, and not of another file's.
#[test]
fn a_late_import_leads_its_own_file_only() {
  let late = "def go(x):\n    from lazy import Lazy\n    x.save()\n    return Lazy\n";
  let r = repo(&[
    ("api.py", "class Api:\n    def save(self): pass\n"),
    ("lazy.py", "class Lazy:\n    def save(self): pass\n"),
    ("app.py", late),
    (
      "test_app.py",
      "import app\nfrom api import Api\n\n\ndef check(x):\n    x.save()\n",
    ),
  ]);
  let save = |caller| {
    let found = lines(&r, &["callees", caller, "."]);
    let row = found.iter().find(|l| l.contains("save"));
    row.map(|l| l.split_whitespace().skip(1).collect::<Vec<_>>().join(" "))
  };
  assert_eq!(
    save("go").as_deref(),
    Some("lazy.py::Lazy::save (Inferred)")
  );
  assert_eq!(
    save("check").as_deref(),
    Some("api.py::Api::save (Inferred)")
  );
  // Once `app` runs the import as it loads, both are in reach.
  let app = late.replace("    from lazy import Lazy\n", "");
  r.write("app.py", &format!("from lazy import Lazy\n\n\n{app}"));
  let open = Some("[unresolved] save (Ambiguous)");
  assert_eq!(save("check").as_deref(), open);
}

/// An external module counts once, however many functions import it.
#[test]
fn an_external_module_is_listed_once() {
  let text = "def a():\n    import json\n\n\ndef b():\n    import json\n";
  let found = lines(&repo(&[("app.py", text)]), &["deps", "app.py"]);
  let listed = found.iter().filter(|l| l.contains("json")).count();
  assert_eq!(listed, 1, "{found:#?}");
}

/// A file's import for type checkers keeps its names, whatever a function imports from there.
#[test]
fn a_type_is_found_beside_an_import_in_a_function() {
  let r = repo(&[
    (
      "box.py",
      "def helper(): pass\n\n\nclass Box:\n    def load(self): pass\n\n\n\
       class Zoo:\n    def load(self): pass\n",
    ),
    (
      "app.py",
      "from typing import TYPE_CHECKING\n\nif TYPE_CHECKING:\n    import box\n\n\n\
       def lazy():\n    from box import helper\n    return helper()\n\n\n\
       def typed(b: box.Box):\n    b.load()\n",
    ),
  ]);
  let found = lines(&r, &["callees", "typed", "."]);
  assert!(
    found[1].ends_with("box.py::Box::load  (Exact)"),
    "{found:#?}"
  );
}

/// Two branches of an `if` that import a name, and what the rest of the project has of it.
#[test]
fn a_name_that_two_branches_import_is_no_sure_answer() {
  let files = |app: &str| {
    repo(&[
      ("windows.py", "def size(): pass\n\n\nclass Size: pass\n"),
      ("posix_.py", "def size(): pass\n\n\nclass Size: pass\n"),
      ("app.py", app),
      (
        "use.py",
        "from app import Size\n\n\ndef build():\n    return Size()\n",
      ),
    ])
  };
  let branches = "if win32:\n    from windows import size, Size\nelse:\n    \
                  from posix_ import size, Size\n";
  let use_ = "\n\ndef go():\n    return size()\n";
  for (app, size, built) in [
    (
      format!("{branches}{use_}"),
      "[unresolved] size  (Ambiguous)",
      "[unresolved] Size  (Ambiguous)",
    ),
    // One of them, and another for type checkers only.
    (
      format!(
        "if TYPE_CHECKING:\n    from posix_ import size, Size\n\
         if win32:\n    from windows import size, Size\n{use_}"
      ),
      "windows.py::size  (Exact)",
      "windows.py::Size  (Exact)",
    ),
    // One of them may be another than the last one before them.
    (
      format!(
        "from posix_ import size, Size\nfrom windows import size, Size\n\
         if win32:\n    from other import size, Size\n{use_}"
      ),
      "[unresolved] size  (Ambiguous)",
      "[unresolved] Size  (Ambiguous)",
    ),
    // The same in both.
    (
      format!("{}{use_}", branches.replace("posix_", "windows")),
      "windows.py::size  (Exact)",
      "windows.py::Size  (Exact)",
    ),
    // One of them alone, and a later one.
    (
      format!("if win32:\n    from windows import size, Size\n{use_}"),
      "windows.py::size  (Exact)",
      "windows.py::Size  (Exact)",
    ),
    (
      format!("{branches}from posix_ import size, Size\n{use_}"),
      "posix_.py::size  (Exact)",
      "posix_.py::Size  (Exact)",
    ),
  ] {
    let r = files(&app);
    for (name, want) in [("go", size), ("build", built)] {
      let found = lines(&r, &["callees", name, "."]);
      assert!(found[1].ends_with(want), "{name}: {app}: {found:#?}");
    }
  }
}

/// What a module gives to others: its own class before one for type checkers, and nothing
/// that only its run as a script imports.
#[test]
fn a_module_passes_on_what_it_runs() {
  for (module, want) in [
    (
      "from typing import TYPE_CHECKING\n\n\nclass Job: pass\n\n\n\
       if TYPE_CHECKING:\n    from other import Job\n",
      "m.py::Job  (Exact)",
    ),
    (
      "from helpers import Job\n\n\nif __name__ == '__main__':\n    from other import Job\n",
      "helpers.py::Job  (Exact)",
    ),
  ] {
    let r = repo(&[
      ("helpers.py", "class Job: pass\n"),
      ("other.py", "class Job: pass\n"),
      ("m.py", module),
      (
        "app.py",
        "from m import Job\n\n\ndef build():\n    return Job()\n",
      ),
    ]);
    let found = lines(&r, &["callees", "build", "."]);
    assert!(found[1].ends_with(want), "{module}: {found:#?}");
  }
}

#[test]
fn a_call_goes_through_an_import_below_the_top() {
  let r = repo(&[
    (
      "helpers.py",
      "def run():\n    return 1\n\n\nclass Job:\n    def go(self): pass\n",
    ),
    (
      "other.py",
      "def run():\n    return 2\n\n\nclass Job:\n    def go(self): pass\n",
    ),
    (
      "app.py",
      "from __future__ import annotations\nfrom typing import TYPE_CHECKING\n\n\
       try:\n    from helpers import run\nexcept ImportError:\n    from other import run\n\n\
       if TYPE_CHECKING:\n    from other import Job\n\n\n\
       def call():\n    return run()\n\n\n\
       def typed(job: Job):\n    job.go()\n",
    ),
    (
      "lazy.py",
      "def lazy():\n    from helpers import run\n    return run()\n",
    ),
    (
      "build.py",
      "try:\n    from helpers import Job\nexcept ImportError:\n    from other import Job\n\n\n\
       def build():\n    return Job()\n",
    ),
  ]);
  for (source, target) in [
    ("call", "helpers.py::run  (Exact)"),
    ("typed", "other.py::Job::go  (Exact)"),
    ("lazy", "helpers.py::run  (Inferred)"),
    ("build", "helpers.py::Job  (Exact)"),
  ] {
    let found = lines(&r, &["callees", source, "."]);
    assert!(found[1].ends_with(target), "{source}: {found:#?}");
  }
}

/// An annotation in quotes names the type as one without them does.
#[test]
fn an_annotation_in_quotes_is_a_type() {
  let r = repo(&[
    (
      "b.py",
      "class Console:\n    def render(self): pass\n\n\nclass Other:\n    def render(self): pass\n",
    ),
    (
      "a.py",
      "from typing import TYPE_CHECKING, Optional\n\nif TYPE_CHECKING:\n    import b\n    from b import Console\n\n\n\
       def plain(c: Console):\n    c.render()\n\n\ndef quoted(c: \"Console\"):\n    c.render()\n\n\n\
       def dotted(c: 'b.Console'):\n    c.render()\n\n\n\
       def local():\n    c: \"Console\" = make()\n    c.render()\n\n\n\
       class Own:\n    c: \"Console\"\n\n    def field(self):\n        self.c.render()\n\n\n\
       def maybe(c: \"Optional[Console]\"):\n    c.render()\n\n\n\
       def either(c: \"Console | None\"):\n    c.render()\n\n\n\
       def generic(c: \"Console[int]\"):\n    c.render()\n\n\n\
       def both(c: \"Console[int] | Other[str]\"):\n    c.render()\n",
    ),
  ]);
  for source in ["plain", "quoted", "dotted", "local", "field", "generic"] {
    let found = lines(&r, &["callees", source, "."]).concat();
    assert!(
      found.contains("b.py::Console::render  (Exact)"),
      "{source}: {found}"
    );
  }
  for source in ["maybe", "either", "both"] {
    let found = lines(&r, &["callees", source, "."]).concat();
    assert!(!found.contains("(Exact)"), "{source}: {found}");
  }
}
