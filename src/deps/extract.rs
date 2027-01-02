//! Per-language import extraction. Wraps existing `surface::imports`
//! extractors for Rust/Python/TS/JS/Scala and adds new tree-sitter
//! passes for Java/C#/Kotlin/Go.
//!
//! All extractors emit `RawImport` records — language-agnostic units
//! the resolver consumes. Each record carries enough info that the
//! renderer can show the original statement + line.

use ast_grep_core::{Doc, Node};
use ast_grep_language::SupportLang;
use serde::{Deserialize, Serialize};
use std::path::Path;

use crate::adapters::base::{children_through_conditionals, collapse_ws};
use crate::core::Visible;
use crate::deps::graph::ImportKind;
use crate::deps::resolver::build::Lang;
use crate::surface::imports as surface_imports;
use crate::surface::imports::Listed;

mod java_static;

/// One extracted import. Targets are normalised slash-joined module
/// paths (e.g. `com/foo/Bar`, `crate/net/client`); resolver does the
/// final mapping to a file.
///
/// The cache keeps these per file (`DepGraph::imports`), so an incremental
/// update resolves an unchanged file again without parsing it (#93).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawImport {
  pub spec: String,
  pub kind: ImportKind,
  pub line: u32,
  /// Display-only: the original statement source line. Not cached: no
  /// reader uses it, and it would be most of the cached bytes.
  #[allow(dead_code)]
  #[serde(skip)]
  pub statement: String,
  pub local_name: Option<String>,
  /// Source dotted path (preserves dots, no slashes).
  pub raw_path: Option<String>,
  /// TypeScript/JavaScript: the statement binds the whole module under one
  /// name (`import * as ns from './x'`, `export * as ns from './x'`), so it
  /// re-exports none of the module's names, unlike `export * from './x'`.
  /// Both are `ImportKind::StarFrom`.
  #[serde(default)]
  pub namespace: bool,
  /// TypeScript/JavaScript: the names an `export { … } from` line gives the
  /// module (`Other` in `export { Svc as Other } from './x'`). Empty for an
  /// import and for `export *`.
  #[serde(default)]
  pub exports: Vec<String>,
  /// TypeScript/JavaScript: `true` for CommonJS `require('...')` calls and
  /// declarations so package `"exports"` evaluation selects `"require"` rather
  /// than `"import"`.
  #[serde(default)]
  pub require: bool,
  #[serde(default)]
  pub scope: UseScope,
}

/// Where a Rust `use` binds its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UseScope {
  /// In the file's module, and who else sees it there.
  Module(Visible),
  /// In an inline module of the file (`mod tests { use …; }`).
  Inline,
}

impl Default for UseScope {
  fn default() -> Self {
    Self::Module(Visible::Own)
  }
}

/// Top-level dispatch — extract every import from `path`. Returns
/// nothing for unrecognised extensions. Caller is responsible for
/// reading the file (we do it here).
pub fn extract(path: &Path, lang: Lang) -> Vec<RawImport> {
  let Ok(src) = crate::file_filter::read_source(path) else {
    return Vec::new();
  };
  let (imports, gave_up) = crate::parse::gave_up_during(|| match lang {
    Lang::Rust => extract_rust(&src),
    Lang::Python => extract_python(&src),
    Lang::TypeScript | Lang::Tsx | Lang::JavaScript => extract_typescript(&src, lang),
    Lang::Scala => extract_scala(&src),
    Lang::Java => extract_java(&src),
    Lang::Kotlin => extract_kotlin(&src),
    Lang::CSharp => extract_csharp(&src),
    Lang::Go => extract_go(&src),
    Lang::C => extract_c_family(&src, SupportLang::C),
    Lang::Cpp => extract_c_family(&src, SupportLang::Cpp),
    Lang::Php => extract_php(&src),
    Lang::Ruby => extract_ruby(&src),
    Lang::Elixir => extract_elixir(&src),
    Lang::Other => Vec::new(),
  });
  if gave_up {
    crate::parse::note_gave_up(path);
  }
  imports
}

#[derive(Debug, Clone)]
pub(crate) enum CjsExportTarget {
  Local(String),
  RequireDefault(String),
  RequireMember { specifier: String, name: String },
}

#[derive(Debug)]
pub(crate) struct ScriptExports {
  pub es: surface_imports::TsExports,
  pub cjs_default: Option<CjsExportTarget>,
  pub cjs_named: Vec<(String, CjsExportTarget)>,
  pub cjs_stars: Vec<String>,
  pub cjs_dynamic: bool,
  pub has_module_syntax: bool,
}

#[derive(Debug, Default)]
pub(crate) enum HierarchyImports {
  #[default]
  Adapter,
  Script(ScriptExports),
  Java {
    static_member_types: std::collections::HashSet<usize>,
  },
  Php(Vec<(std::ops::Range<usize>, RawImport)>),
  Plain {
    lang: Lang,
    bindings: Vec<RawImport>,
  },
}

pub(crate) fn hierarchy_imports<D: Doc>(
  lang: SupportLang,
  root: &Node<'_, D>,
  source: &str,
) -> HierarchyImports {
  let (lang, bindings) = match lang {
    SupportLang::TypeScript | SupportLang::Tsx | SupportLang::JavaScript => {
      return HierarchyImports::Script(extract_script_exports(root, source));
    }
    SupportLang::Java => {
      return HierarchyImports::Java {
        static_member_types: java_static::static_member_types(root),
      };
    }
    SupportLang::Php => return HierarchyImports::Php(php_imports_from_tree(root, source)),
    SupportLang::Python => (Lang::Python, python_imports_from_tree(root, source, true)),
    SupportLang::Scala => (Lang::Scala, scala_imports_from_tree(root)),
    SupportLang::Kotlin => (Lang::Kotlin, kotlin_imports_from_tree(root)),
    SupportLang::Go => (Lang::Go, go_imports_from_tree(root)),
    _ => return HierarchyImports::Adapter,
  };
  HierarchyImports::Plain { lang, bindings }
}

fn extract_script_exports<D: Doc>(root: &Node<'_, D>, source: &str) -> ScriptExports {
  let es = surface_imports::ts_exports_from_tree(root, source);
  let mut out = ScriptExports {
    es,
    cjs_default: None,
    cjs_named: Vec::new(),
    cjs_stars: Vec::new(),
    cjs_dynamic: false,
    has_module_syntax: false,
  };
  for child in root.children() {
    match child.kind().as_ref() {
      "import_statement" => out.has_module_syntax = true,
      "export_statement" => {
        out.has_module_syntax = true;
        // TypeScript `export = Foo;` (`seq('export', '=', $.expression, ...)`,
        // where the expression is a named child rather than `field("value")`).
        if child.children().any(|c| c.kind() == "=") {
          let rhs = child.field("value").or_else(|| {
            child
              .children()
              .find(|c| c.is_named() && c.kind() != "comment")
          });
          match rhs.and_then(|v| cjs_rhs_target(&v)) {
            Some(target) => {
              if let CjsExportTarget::RequireDefault(spec) = &target {
                out.cjs_stars.push(spec.clone());
              }
              out.cjs_default = Some(target);
            }
            None => out.cjs_dynamic = true,
          }
        }
      }
      _ => {}
    }
  }
  if source.contains("exports") {
    collect_cjs_exports(root, &mut out);
  }
  out
}

fn cjs_rhs_target<'a, D: Doc>(node: &Node<'a, D>) -> Option<CjsExportTarget> {
  let node = unwrap_parens(node);
  match node.kind().as_ref() {
    "identifier" => Some(CjsExportTarget::Local(node.text().into_owned())),
    "call_expression" => ts_require_spec(&node).map(CjsExportTarget::RequireDefault),
    "member_expression" => {
      let obj = node.field("object")?;
      let prop = node.field("property")?;
      if prop.kind() != "property_identifier" {
        return None;
      }
      let specifier = ts_require_spec(&obj)?;
      Some(CjsExportTarget::RequireMember {
        specifier,
        name: prop.text().into_owned(),
      })
    }
    _ => None,
  }
}

fn unwrap_parens<'a, D: Doc>(node: &Node<'a, D>) -> Node<'a, D> {
  let mut cur = node.clone();
  while cur.kind() == "parenthesized_expression" {
    let Some(inner) = cur.children().find(|c| c.is_named()) else {
      break;
    };
    cur = inner;
  }
  cur
}

fn is_module_exports<'a, D: Doc>(node: &Node<'a, D>) -> bool {
  node.kind() == "member_expression"
    && node
      .field("object")
      .is_some_and(|o| o.kind() == "identifier" && o.text() == "module")
    && node
      .field("property")
      .is_some_and(|p| p.kind() == "property_identifier" && p.text() == "exports")
}

fn is_exports_ident<'a, D: Doc>(node: &Node<'a, D>) -> bool {
  node.kind() == "identifier" && node.text() == "exports"
}

fn cjs_named_target_prop<'a, D: Doc>(node: &Node<'a, D>) -> Option<String> {
  if node.kind() != "member_expression" {
    return None;
  }
  let obj = node.field("object")?;
  let prop = node.field("property")?;
  if prop.kind() != "property_identifier" {
    return None;
  }
  (is_exports_ident(&obj) || is_module_exports(&obj)).then(|| prop.text().into_owned())
}

fn collect_cjs_exports<'a, D: Doc>(node: &Node<'a, D>, out: &mut ScriptExports) {
  for child in node.children() {
    match child.kind().as_ref() {
      "expression_statement" => {
        if let Some(expr) = child.children().find(|c| c.is_named()) {
          inspect_cjs_expr(&expr, out);
        }
      }
      "statement_block" | "if_statement" | "else_clause" | "try_statement" | "catch_clause" => {
        collect_cjs_exports(&child, out);
      }
      _ => {}
    }
  }
}

fn inspect_cjs_expr<'a, D: Doc>(expr: &Node<'a, D>, out: &mut ScriptExports) {
  let expr = unwrap_parens(expr);
  match expr.kind().as_ref() {
    "assignment_expression" => {
      let (Some(left), Some(right)) = (expr.field("left"), expr.field("right")) else {
        return;
      };
      // Unwrap chained `module.exports = exports = Base`.
      let effective_right = if right.kind() == "assignment_expression"
        && right
          .field("left")
          .is_some_and(|l| is_exports_ident(&l) || is_module_exports(&l))
      {
        right.field("right").unwrap_or(right)
      } else {
        right
      };
      if is_module_exports(&left) {
        let rhs = unwrap_parens(&effective_right);
        if rhs.kind() == "object" {
          for prop in rhs.children().filter(|c| c.is_named()) {
            match prop.kind().as_ref() {
              "shorthand_property_identifier" => {
                let name = prop.text().into_owned();
                out
                  .cjs_named
                  .push((name.clone(), CjsExportTarget::Local(name)));
              }
              "pair" => {
                let key = prop.field("key").and_then(|k| match k.kind().as_ref() {
                  "property_identifier" => Some(k.text().into_owned()),
                  "string" => Some(strip_quotes(&k.text())),
                  _ => None,
                });
                let val = prop.field("value").and_then(|v| cjs_rhs_target(&v));
                match (key, val) {
                  (Some(k), Some(v)) if !k.is_empty() => out.cjs_named.push((k, v)),
                  _ => out.cjs_dynamic = true,
                }
              }
              "spread_element" => {
                if let Some(spec) = prop
                  .children()
                  .find(|c| c.is_named())
                  .and_then(|c| ts_require_spec(&c))
                {
                  out.cjs_stars.push(spec);
                } else {
                  out.cjs_dynamic = true;
                }
              }
              _ => out.cjs_dynamic = true,
            }
          }
        } else if let Some(target) = cjs_rhs_target(&rhs) {
          if let CjsExportTarget::RequireDefault(spec) = &target {
            out.cjs_stars.push(spec.clone());
          }
          out.cjs_default = Some(target);
        } else {
          out.cjs_dynamic = true;
        }
      } else if let Some(prop) = cjs_named_target_prop(&left) {
        match cjs_rhs_target(&effective_right) {
          Some(target) => out.cjs_named.push((prop, target)),
          None => out.cjs_dynamic = true,
        }
      } else if left.kind() == "subscript_expression"
        && left
          .field("object")
          .is_some_and(|o| is_exports_ident(&o) || is_module_exports(&o))
      {
        out.cjs_dynamic = true;
      }
    }
    "call_expression" => {
      let Some(args) = expr.field("arguments") else {
        return;
      };
      let named_args: Vec<_> = args
        .children()
        .filter(|c| c.is_named() && c.kind() != "comment")
        .collect();
      let touches_exports = named_args
        .iter()
        .any(|a| is_exports_ident(a) || is_module_exports(a));
      if touches_exports {
        // TypeScript compiled `__exportStar(require('./a'), exports)`.
        if expr
          .field("function")
          .is_some_and(|f| f.text() == "__exportStar")
        {
          if let Some(spec) = named_args.first().and_then(ts_require_spec) {
            out.cjs_stars.push(spec);
            return;
          }
        }
        out.cjs_dynamic = true;
      }
    }
    _ => {}
  }
}

// ---- Rust ----

fn extract_rust(src: &str) -> Vec<RawImport> {
  let imports = surface_imports::extract_rust_imports(src);
  let mut out = Vec::new();
  for u in imports.uses {
    let kind = match u.kind {
      surface_imports::UseSegmentKind::Item => ImportKind::Use,
      surface_imports::UseSegmentKind::Glob => ImportKind::Glob,
    };
    // A first segment that names an inline module the file declares
    // beside the `use` (`mod a { pub mod b; }`, then `use a::b::f;`) is
    // that module, which has no file of its own: the path starts at the
    // file's module, as `self::a::b::f` does.
    let head = u.path.split("::").next().unwrap_or_default();
    let path = if names_inline_module(&imports.mods, &u.inline, head) {
      format!("self::{}", u.path)
    } else {
      u.path.clone()
    };
    out.push(RawImport {
      spec: rust_path_from_file(&path, &u.inline),
      kind,
      line: u.line as u32,
      statement: u.statement,
      local_name: u.alias,
      raw_path: Some(u.path),
      namespace: false,
      exports: Vec::new(),
      require: false,
      scope: match u.visibility.as_str() {
        _ if !u.inline.is_empty() => UseScope::Inline,
        "" => UseScope::default(),
        visibility => UseScope::Module(Visible::of(visibility)),
      },
    });
  }
  for m in imports.mods {
    if !m.is_external_file {
      continue;
    }
    // `#[path = "…"]` on a `mod x;` at the top of the file names the file,
    // relative to the importer's folder. Inside an inline module the
    // folder also depends on the inline modules, so that form keeps the
    // module walk.
    let spec = match &m.path_attr {
      Some(rel) if m.inline.is_empty() => format!("{MOD_PATH_ATTR}{rel}"),
      _ => rust_path_from_file(&format!("self::{}", m.name), &m.inline),
    };
    out.push(RawImport {
      spec,
      kind: ImportKind::Mod,
      line: m.line as u32,
      statement: format!("mod {};", m.name),
      local_name: None,
      raw_path: Some(m.name),
      namespace: false,
      exports: Vec::new(),
      require: false,
      scope: UseScope::default(),
    });
  }
  out
}

/// The start of the spec of a Rust `mod x;` with `#[path = "…"]`: the
/// rest is the path as written (`resolver::resolve_mod`).
pub const MOD_PATH_ATTR: &str = "#[path]";

/// Whether `mods` holds an inline module `name` declared in the inline
/// modules `inline` (the same level as a `use` there), with a module
/// file below it (`mod a { pub mod b; }`): only then can a path through
/// `name` reach a file the walk finds.
fn names_inline_module(mods: &[surface_imports::ModRef], inline: &[String], name: &str) -> bool {
  let declared = mods
    .iter()
    .any(|m| !m.is_external_file && m.name == name && m.inline == inline);
  declared
    && mods.iter().any(|m| {
      m.is_external_file
        && m.inline.len() > inline.len()
        && m.inline[..inline.len()] == *inline
        && m.inline[inline.len()] == name
    })
}

/// A Rust path written inside the inline modules `inline` (`mod a { … }`),
/// as a path from the file's own module: `self::x` in `mod a` is
/// `self::a::x`, and each `super` first leaves one inline module, so
/// `super::f` in `mod tests` is `self::f`. Other paths are unchanged.
pub(crate) fn rust_path_from_file(path: &str, inline: &[String]) -> String {
  if inline.is_empty() {
    return path.to_string();
  }
  let segs: Vec<&str> = path.split("::").collect();
  let ups = segs.iter().take_while(|s| **s == "super").count();
  let rest = if segs[0] == "self" {
    &segs[1..]
  } else if ups > 0 {
    &segs[ups..]
  } else {
    return path.to_string();
  };
  let mut out: Vec<&str> = if ups > inline.len() {
    vec!["super"; ups - inline.len()]
  } else {
    let mut v = vec!["self"];
    v.extend(inline[..inline.len() - ups].iter().map(String::as_str));
    v
  };
  out.extend_from_slice(rest);
  out.join("::")
}

// ---- Python ----

fn extract_python(src: &str) -> Vec<RawImport> {
  let Some(ast) = crate::parse::ast_grep(SupportLang::Python, src) else {
    return Vec::new();
  };
  python_imports_from_tree(&ast.root(), src, false)
}

fn python_imports_from_tree<D: Doc>(
  root: &Node<'_, D>,
  src: &str,
  include_conditionals: bool,
) -> Vec<RawImport> {
  let mut out = Vec::new();
  let imports = if include_conditionals {
    surface_imports::python_imports_from_tree_with_conditionals(root, src)
  } else {
    surface_imports::python_imports_of(root, src)
  };
  for fi in imports.from_imports {
    let prefix: String = ".".repeat(fi.relative_dots);
    let module = if fi.module.is_empty() {
      prefix.clone()
    } else {
      format!("{}{}", prefix, fi.module)
    };
    if fi.is_glob {
      // Treat `from x import *` as one edge to the source module.
      let spec = normalise_python(&module, fi.relative_dots);
      out.push(RawImport {
        spec,
        kind: ImportKind::StarFrom,
        line: fi.line as u32,
        statement: fi.statement.clone(),
        local_name: None,
        raw_path: Some(module.clone()),
        namespace: false,
        exports: Vec::new(),
        require: false,
        scope: UseScope::default(),
      });
      continue;
    }
    // For each name imported, emit one edge — first try resolving
    // the full `module.name` path (e.g. `pkg.sub.fn`), the resolver
    // will fall back to dropping the trailing segment.
    if fi.names.is_empty() {
      let spec = normalise_python(&module, fi.relative_dots);
      out.push(RawImport {
        spec,
        kind: ImportKind::From,
        line: fi.line as u32,
        statement: fi.statement.clone(),
        local_name: None,
        raw_path: Some(module),
        namespace: false,
        exports: Vec::new(),
        require: false,
        scope: UseScope::default(),
      });
      continue;
    }
    for n in fi.names {
      let dotted = if fi.module.is_empty() {
        format!("{}{}", prefix, n.name)
      } else {
        format!("{}.{}", module, n.name)
      };
      let spec = normalise_python(&dotted, fi.relative_dots);
      out.push(RawImport {
        spec,
        kind: ImportKind::From,
        line: fi.line as u32,
        statement: fi.statement.clone(),
        local_name: n.alias,
        raw_path: Some(dotted),
        namespace: false,
        exports: Vec::new(),
        require: false,
        scope: UseScope::default(),
      });
    }
  }
  // Bare `import x.y` — surface::imports doesn't extract these.
  _walk_python_bare(root, include_conditionals, &mut out);
  let about = |kind, line, name: Option<String>, exports| RawImport {
    spec: String::new(),
    kind,
    line,
    statement: String::new(),
    local_name: name,
    raw_path: None,
    namespace: false,
    exports,
    require: false,
    scope: UseScope::default(),
  };
  // A name that the module gives to something else is none of its imports or
  // classes from there on, and a star import of the module brings it in.
  let rebound = crate::adapters::python::rebound_names(root).into_iter();
  out.extend(rebound.map(|(name, line)| about(ImportKind::Assigned, line, Some(name), Vec::new())));
  // `*` stands for names that `__all__` may have too, `?` for a list that is not
  // known.
  let listed = imports.dunder_all_is;
  if imports.dunder_all.is_some() || listed > Listed::Whole {
    let sure = imports.dunder_all.filter(|_| listed < Listed::Unsure);
    let more = match listed {
      Listed::Whole => None,
      Listed::Part => Some("*"),
      Listed::Unsure => Some("?"),
    };
    let names = sure.into_iter().flatten().chain(more.map(str::to_string));
    out.push(about(ImportKind::Exports, 0, None, names.collect()));
  }
  out
}

pub(crate) fn normalise_python(module: &str, dots: usize) -> String {
  if dots == 0 {
    // Absolute: `a.b.c` → `a/b/c`.
    return module.replace('.', "/");
  }
  // Relative: leading `.` or `..` becomes `./` or `../`.
  let body = module.trim_start_matches('.').replace('.', "/");
  let mut s = String::new();
  if dots == 1 {
    s.push_str("./");
  } else {
    for _ in 0..dots - 1 {
      s.push_str("../");
    }
  }
  s.push_str(&body);
  if s.ends_with('/') {
    s.pop();
  }
  s
}

fn _walk_python_bare<'a, D: Doc>(
  node: &Node<'a, D>,
  include_conditionals: bool,
  out: &mut Vec<RawImport>,
) {
  for c in node.children() {
    if !c.is_named() {
      continue;
    }
    if c.kind() == "import_statement" {
      // Children include `dotted_name` or `aliased_import` for each name.
      let line = (c.start_pos().line() + 1) as u32;
      let stmt = c.text().into_owned();
      for n in c.children() {
        let k = n.kind();
        if k == "dotted_name" {
          let mod_name = n.text().into_owned();
          out.push(RawImport {
            spec: mod_name.replace('.', "/"),
            kind: ImportKind::Bare,
            line,
            statement: stmt.clone(),
            local_name: None,
            raw_path: Some(mod_name),
            namespace: false,
            exports: Vec::new(),
            require: false,
            scope: UseScope::default(),
          });
        } else if k == "aliased_import" {
          let name = n.field("name").map(|f| f.text().into_owned());
          let alias = n.field("alias").map(|f| f.text().into_owned());
          if let Some(name) = name {
            out.push(RawImport {
              spec: name.replace('.', "/"),
              kind: ImportKind::Bare,
              line,
              statement: stmt.clone(),
              local_name: alias,
              raw_path: Some(name),
              namespace: false,
              exports: Vec::new(),
              require: false,
              scope: UseScope::default(),
            });
          }
        }
      }
    } else if include_conditionals
      && matches!(
        c.kind().as_ref(),
        "if_statement"
          | "elif_clause"
          | "else_clause"
          | "try_statement"
          | "except_clause"
          | "finally_clause"
          | "with_statement"
          | "match_statement"
          | "case_clause"
          | "block"
      )
    {
      _walk_python_bare(&c, true, out);
    }
  }
}

// ---- TS / JS ----

fn extract_typescript(src: &str, lang: Lang) -> Vec<RawImport> {
  let support = match lang {
    Lang::TypeScript => SupportLang::TypeScript,
    Lang::Tsx => SupportLang::Tsx,
    Lang::JavaScript => SupportLang::JavaScript,
    _ => return Vec::new(),
  };
  let Some(ast) = crate::parse::ast_grep(support, src) else {
    return Vec::new();
  };
  let root = ast.root();
  let mut out = Vec::new();
  _walk_ts(&root, &mut out);
  out
}

fn _walk_ts<'a, D: Doc>(node: &Node<'a, D>, out: &mut Vec<RawImport>) {
  for c in node.children() {
    if !c.is_named() {
      continue;
    }
    let kind = c.kind();
    let kind = kind.as_ref();
    if kind == "import_statement" {
      consume_ts_import(&c, out);
    } else if kind == "export_statement" {
      // Re-exports are also dependency edges.
      consume_ts_export(&c, out);
    } else if kind == "expression_statement" {
      // Top-level CommonJS `require('x')` calls.
      consume_ts_require(&c, out);
    } else if matches!(kind, "lexical_declaration" | "variable_declaration") {
      // `const x = require('./m')`, the common CommonJS form (#153).
      consume_ts_require_declaration(&c, out);
    }
  }
}

/// `const x = require('./m')` and `const { a } = require('./m')`: an import
/// for each declarator whose value is a `require` of a string literal.
fn consume_ts_require_declaration<'a, D: Doc>(node: &Node<'a, D>, out: &mut Vec<RawImport>) {
  let line = (node.start_pos().line() + 1) as u32;
  for decl in node.children() {
    if decl.kind() != "variable_declarator" {
      continue;
    }
    let Some(spec) = decl.field("value").and_then(|v| ts_require_spec(&v)) else {
      continue;
    };
    out.push(RawImport {
      spec: spec.clone(),
      kind: ImportKind::Bare,
      line,
      statement: node.text().into_owned(),
      local_name: None,
      raw_path: Some(spec),
      namespace: false,
      exports: Vec::new(),
      require: true,
      scope: UseScope::default(),
    });
  }
}

/// The module a `require('<literal>')` call names, if `call` is one. Read
/// from the syntax tree, so `myrequire('x')` or a string that mentions
/// `require(` is not one.
pub(crate) fn ts_require_spec<'a, D: Doc>(call: &Node<'a, D>) -> Option<String> {
  if call.kind() != "call_expression" || call.field("function")?.text() != "require" {
    return None;
  }
  let first = call
    .field("arguments")?
    .children()
    .find(|c| c.is_named() && c.kind() != "comment")?;
  if first.kind() != "string" {
    return None;
  }
  let spec = strip_quotes(&first.text());
  (!spec.is_empty()).then_some(spec)
}

fn consume_ts_import<'a, D: Doc>(node: &Node<'a, D>, out: &mut Vec<RawImport>) {
  let Some(source) = node.field("source") else {
    return;
  };
  let from = strip_quotes(&source.text());
  if from.is_empty() {
    return;
  }
  let line = (node.start_pos().line() + 1) as u32;
  let stmt = node.text().into_owned();

  // Detect what kind of import this is.
  let mut named_seen = false;
  let mut star_seen = false;
  for c in node.children() {
    let k = c.kind();
    if k == "import_clause" {
      for sub in c.children() {
        let sk = sub.kind();
        if sk == "named_imports" {
          named_seen = true;
        } else if sk == "namespace_import" {
          star_seen = true;
        }
      }
    }
  }
  let kind = if star_seen {
    ImportKind::StarFrom
  } else if named_seen {
    ImportKind::NamedFrom
  } else {
    ImportKind::Bare
  };
  out.push(RawImport {
    spec: from.clone(),
    kind,
    line,
    statement: stmt,
    local_name: None,
    raw_path: Some(from),
    namespace: star_seen,
    exports: Vec::new(),
    require: false,
    scope: UseScope::default(),
  });
}

fn consume_ts_export<'a, D: Doc>(node: &Node<'a, D>, out: &mut Vec<RawImport>) {
  let Some(source) = node.field("source") else {
    return;
  };
  let from = strip_quotes(&source.text());
  if from.is_empty() {
    return;
  }
  let line = (node.start_pos().line() + 1) as u32;
  let stmt = node.text().into_owned();
  let mut star = false;
  let mut namespace = false;
  for c in node.children() {
    let k = c.kind();
    if k == "export_clause" {
      // `export { Foo } from 'x'`
      out.push(RawImport {
        spec: from.clone(),
        kind: ImportKind::NamedFrom,
        line,
        statement: stmt.clone(),
        local_name: None,
        raw_path: Some(from.clone()),
        namespace: false,
        exports: ts_exported_names(&c),
        require: false,
        scope: UseScope::default(),
      });
      return;
    } else if k == "*" || k.as_ref() == "namespace_export" {
      star = true;
      namespace |= k.as_ref() == "namespace_export";
    }
  }
  out.push(RawImport {
    spec: from.clone(),
    kind: if star {
      ImportKind::StarFrom
    } else {
      ImportKind::NamedFrom
    },
    line,
    statement: stmt,
    local_name: None,
    raw_path: Some(from),
    namespace,
    exports: Vec::new(),
    require: false,
    scope: UseScope::default(),
  });
}

/// The names an `export { … }` clause gives: the alias where there is one.
fn ts_exported_names<'a, D: Doc>(clause: &Node<'a, D>) -> Vec<String> {
  clause
    .children()
    .filter(|c| c.kind() == "export_specifier")
    .filter_map(|c| c.field("alias").or_else(|| c.field("name")))
    .map(|n| n.text().into_owned())
    .collect()
}

fn consume_ts_require<'a, D: Doc>(node: &Node<'a, D>, out: &mut Vec<RawImport>) {
  // Look for `require('x')` or `require("x")` calls, top-level only.
  let text = node.text();
  let s = text.as_ref();
  if !s.contains("require(") {
    return;
  }
  let line = (node.start_pos().line() + 1) as u32;
  if let Some(start) = s.find("require(") {
    let after = &s[start + "require(".len()..];
    let arg = after.split(')').next().unwrap_or("").trim();
    let from = arg.trim_matches('\'').trim_matches('"');
    if !from.is_empty() && (from.starts_with('.') || !from.contains(' ')) {
      out.push(RawImport {
        spec: from.to_string(),
        kind: ImportKind::Bare,
        line,
        statement: s.to_string(),
        local_name: None,
        raw_path: Some(from.to_string()),
        namespace: false,
        exports: Vec::new(),
        require: true,
        scope: UseScope::default(),
      });
    }
  }
}

fn strip_quotes(s: &str) -> String {
  let t = s.trim();
  // Length guard: a single `"` or `'` satisfies both starts_with and
  // ends_with against itself, but `t[1..t.len() - 1]` would panic on
  // `1..0`. Require a real pair (>= 2 bytes) before stripping.
  if t.len() >= 2
    && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')))
  {
    t[1..t.len() - 1].to_string()
  } else {
    t.to_string()
  }
}

// ---- Scala ----

fn extract_scala(src: &str) -> Vec<RawImport> {
  let lang = SupportLang::Scala;
  let Some(ast) = crate::parse::ast_grep(lang, src) else {
    return Vec::new();
  };
  scala_imports_from_tree(&ast.root())
}

fn scala_imports_from_tree<D: Doc>(root: &Node<'_, D>) -> Vec<RawImport> {
  let mut out = Vec::new();
  // `package cats` and then `package data` sees the members of `cats` as well
  // as those of `cats.data`; `package cats.data` sees only the latter.
  let mut package = String::new();
  for c in root.children().filter(|c| c.kind() == "package_clause") {
    let Some(name) = c.field("name").filter(|_| c.field("body").is_none()) else {
      break;
    };
    if !package.is_empty() {
      out.push(scala_import(&c, ImportKind::Package, &package, None));
      package.push('.');
    }
    package.push_str(&collapse_ws(&name.text()));
  }
  _walk_scala(root, &mut out);
  out
}

fn scala_import<'a, D: Doc>(
  at: &Node<'a, D>,
  kind: ImportKind,
  path: &str,
  local_name: Option<String>,
) -> RawImport {
  RawImport {
    spec: path.trim_start_matches("_root_.").replace('.', "/"),
    kind,
    line: (at.start_pos().line() + 1) as u32,
    statement: at.text().into_owned(),
    local_name,
    raw_path: Some(path.to_string()),
    namespace: false,
    exports: Vec::new(),
    require: false,
    scope: UseScope::default(),
  }
}

fn _walk_scala<'a, D: Doc>(node: &Node<'a, D>, out: &mut Vec<RawImport>) {
  for c in node.children() {
    if !c.is_named() {
      continue;
    }
    let kind = c.kind();
    let kind = kind.as_ref();
    if kind == "import_declaration" {
      _scala_imports(&c, out);
    } else if matches!(
      kind,
      "package_clause" | "object_definition" | "class_definition" | "trait_definition"
    ) {
      // Descend into bodies — Scala 3 allows nested imports.
      _walk_scala(&c, out);
    }
  }
}

/// The names that the Scala import `stmt` binds, with `*` for a wildcard.
pub(crate) fn scala_import_names<'a, D: Doc>(stmt: &Node<'a, D>) -> Vec<String> {
  let mut imports = Vec::new();
  _scala_imports(stmt, &mut imports);
  let name = |i: RawImport| {
    let path = i.raw_path.filter(|_| i.kind == ImportKind::Bare);
    let last = path.as_deref().and_then(|p| p.rsplit('.').next());
    i.local_name.unwrap_or(last.unwrap_or("*").to_string())
  };
  imports.into_iter().map(name).collect()
}

/// The imports of one statement: `import a.b, c.{D => E, F => _, _}` has a
/// path to each comma, and `_` (`*` in Scala 3) stands for every name that the
/// same braces neither rename nor hide.
fn _scala_imports<'a, D: Doc>(stmt: &Node<'a, D>, out: &mut Vec<RawImport>) {
  let mut path: Vec<String> = Vec::new();
  // A wildcard, a rename or braces end the path, which is then no import.
  let mut closed = false;
  for c in stmt.children().skip(1).map(Some).chain([None]) {
    let Some(c) = c.filter(|c| c.kind() != ",") else {
      if !closed && !path.is_empty() {
        out.push(scala_import(stmt, ImportKind::Bare, &path.join("."), None));
      }
      path.clear();
      closed = false;
      continue;
    };
    let braces = c.kind() == "namespace_selectors";
    let parts = if braces {
      c.children().collect()
    } else {
      vec![c.clone()]
    };
    for part in parts.iter().filter(|p| p.is_named()) {
      let text = part.text().into_owned();
      let below = |name: &str| [path.as_slice(), &[name.to_string()]].concat().join(".");
      match part.kind().as_ref() {
        "comment" | "block_comment" => continue,
        "namespace_wildcard" => {
          if matches!(text.as_str(), "_" | "*") {
            out.push(scala_import(
              stmt,
              ImportKind::StarFrom,
              &path.join("."),
              None,
            ));
          }
        }
        "arrow_renamed_identifier" | "as_renamed_identifier" => {
          let named = |n: &Node<'a, D>| n.is_named() && !n.kind().ends_with("comment");
          let names: Vec<_> = part.children().filter(named).collect();
          if let [name, alias] = names.as_slice() {
            let alias = Some(alias.text().into_owned());
            out.push(scala_import(
              stmt,
              ImportKind::Bare,
              &below(&name.text()),
              alias,
            ));
          }
        }
        _ if braces => out.push(scala_import(stmt, ImportKind::Bare, &below(&text), None)),
        _ => {
          path.push(text);
          continue;
        }
      }
      closed = true;
    }
  }
}

// ---- Java ----

fn extract_java(src: &str) -> Vec<RawImport> {
  let Some(ast) = crate::parse::ast_grep(SupportLang::Java, src) else {
    return Vec::new();
  };
  ast
    .root()
    .children()
    .filter(|node| node.kind() == "import_declaration")
    .filter_map(|node| {
      let import = java_import(&node)?;
      Some(RawImport {
        spec: import.segments.join("/"),
        kind: if import.is_static {
          ImportKind::Static
        } else if import.on_demand {
          ImportKind::Glob
        } else {
          ImportKind::Bare
        },
        line: (node.start_pos().line() + 1) as u32,
        statement: node.text().into_owned(),
        local_name: None,
        raw_path: Some(import.segments.join(".")),
        namespace: false,
        exports: Vec::new(),
        require: false,
        scope: UseScope::default(),
      })
    })
    .collect()
}

pub(crate) fn java_import<D: Doc>(node: &Node<'_, D>) -> Option<crate::core::JavaImport> {
  let mut import = crate::core::JavaImport {
    segments: Vec::new(),
    is_static: false,
    on_demand: false,
  };
  for child in node.children() {
    match child.kind().as_ref() {
      "static" => import.is_static = true,
      "asterisk" | "*" => import.on_demand = true,
      "identifier" | "scoped_identifier" => java_import_segments(&child, &mut import.segments),
      _ => {}
    }
  }
  (!import.segments.is_empty()).then_some(import)
}

fn java_import_segments<D: Doc>(node: &Node<'_, D>, out: &mut Vec<String>) {
  if node.kind() == "identifier" {
    out.push(node.text().into_owned());
  } else {
    for child in node
      .children()
      .filter(|child| matches!(child.kind().as_ref(), "identifier" | "scoped_identifier"))
    {
      java_import_segments(&child, out);
    }
  }
}

// ---- Kotlin ----

fn extract_kotlin(src: &str) -> Vec<RawImport> {
  let lang = SupportLang::Kotlin;
  let Some(ast) = crate::parse::ast_grep(lang, src) else {
    return Vec::new();
  };
  kotlin_imports_from_tree(&ast.root())
}

fn kotlin_imports_from_tree<D: Doc>(root: &Node<'_, D>) -> Vec<RawImport> {
  let mut out = Vec::new();
  _walk_kotlin(root, &mut out);
  out
}

fn _walk_kotlin<'a, D: Doc>(node: &Node<'a, D>, out: &mut Vec<RawImport>) {
  for c in node.children() {
    if !c.is_named() {
      continue;
    }
    let kind = c.kind();
    let kind = kind.as_ref();
    if kind == "import_header" || kind == "import_directive" || kind == "import_list" {
      // Some Kotlin tree-sitter grammars name it differently;
      // handle either. The text form is `import x.y.Z [as W]`.
      if kind == "import_list" {
        _walk_kotlin(&c, out);
        continue;
      }
      // Read the children rather than slicing the node's text: the
      // grammar swallows a comment that follows the statement into
      // the `import_header`, so `import a.b.C` written above a KDoc
      // block used to yield the path `a.b.C\n\n/** … */` and resolve
      // to nothing.
      let line = (c.start_pos().line() + 1) as u32;
      let mut dotted = String::new();
      let mut alias = None;
      let mut is_glob = false;
      for part in c.children() {
        match part.kind().as_ref() {
          "identifier" => dotted = collapse_ws(&part.text()),
          "wildcard_import" => is_glob = true,
          "import_alias" => {
            alias = part
              .children()
              .find(|a| a.kind() == "type_identifier")
              .map(|a| collapse_ws(&a.text()))
          }
          _ => {}
        }
      }
      if dotted.is_empty() {
        continue;
      }
      out.push(RawImport {
        spec: dotted.replace('.', "/"),
        kind: if alias.is_some() {
          ImportKind::Alias
        } else if is_glob {
          ImportKind::Glob
        } else {
          ImportKind::Bare
        },
        line,
        statement: c.text().into_owned(),
        local_name: alias,
        raw_path: Some(dotted),
        namespace: false,
        exports: Vec::new(),
        require: false,
        scope: UseScope::default(),
      });
    }
  }
}

// ---- C# ----

fn extract_csharp(src: &str) -> Vec<RawImport> {
  let Some(ast) = crate::parse::ast_grep(SupportLang::CSharp, src) else {
    return Vec::new();
  };
  csharp_imports_from_tree(&ast.root())
}

fn csharp_imports_from_tree<D: Doc>(root: &Node<'_, D>) -> Vec<RawImport> {
  let mut out = Vec::new();
  _walk_csharp(root, &mut out);
  out
}

fn _walk_csharp<D: Doc>(node: &Node<'_, D>, out: &mut Vec<RawImport>) {
  for child in children_through_conditionals(node) {
    match child.kind().as_ref() {
      "using_directive" => out.extend(csharp_using(&child)),
      "namespace_declaration" | "file_scoped_namespace_declaration" | "declaration_list" => {
        _walk_csharp(&child, out);
      }
      _ => {}
    }
  }
}

fn csharp_using<D: Doc>(node: &Node<'_, D>) -> Option<RawImport> {
  let alias = node.field("name");
  let target = node
    .children()
    .filter(|child| {
      child.is_named()
        && !matches!(child.kind().as_ref(), "comment" | "ERROR")
        && alias
          .as_ref()
          .is_none_or(|alias| alias.range() != child.range())
    })
    .last()?;
  let mut dotted = String::new();
  crate::adapters::base::walk_preorder(&target, |part| {
    if part.kind() == "comment" {
      return false;
    }
    // `using Point = (int x, int y);` is shown as written.
    if part.kind() == "tuple_type" || part.children().next().is_none() {
      dotted.push_str(&part.text());
      return false;
    }
    true
  });
  let is_static = node.children().any(|child| child.kind() == "static");
  Some(RawImport {
    spec: dotted.replace('.', "/"),
    kind: if alias.is_some() {
      ImportKind::Alias
    } else if is_static {
      ImportKind::Static
    } else {
      ImportKind::Bare
    },
    line: (node.start_pos().line() + 1) as u32,
    statement: node.text().into_owned(),
    local_name: alias.map(|alias| alias.text().into_owned()),
    raw_path: Some(dotted),
    namespace: false,
    exports: Vec::new(),
    require: false,
    scope: UseScope::default(),
  })
}

// ---- Go ----

fn extract_go(src: &str) -> Vec<RawImport> {
  let lang = SupportLang::Go;
  let Some(ast) = crate::parse::ast_grep(lang, src) else {
    return Vec::new();
  };
  go_imports_from_tree(&ast.root())
}

fn go_imports_from_tree<D: Doc>(root: &Node<'_, D>) -> Vec<RawImport> {
  let mut out = Vec::new();
  for c in root.children() {
    if !c.is_named() {
      continue;
    }
    if c.kind() == "import_declaration" {
      // Either single `import "foo"` or grouped `import (...)`.
      for spec in c.children() {
        if !spec.is_named() {
          continue;
        }
        if spec.kind() == "import_spec" {
          consume_go_spec(&spec, &mut out);
        } else if spec.kind() == "import_spec_list" {
          for inner in spec.children() {
            if inner.is_named() && inner.kind() == "import_spec" {
              consume_go_spec(&inner, &mut out);
            }
          }
        }
      }
    }
  }
  out
}

fn consume_go_spec<'a, D: Doc>(node: &Node<'a, D>, out: &mut Vec<RawImport>) {
  let line = (node.start_pos().line() + 1) as u32;
  let stmt = node.text().into_owned();
  let path = node.field("path").map(|f| f.text().into_owned());
  let name = node.field("name").map(|f| f.text().into_owned());
  let Some(path) = path else { return };
  // An import path is a string literal, interpreted (`"…"`) or raw (`` `…` ``,
  // which `go build` accepts too), and the path is what lies between the
  // delimiters either way (#207).
  let stripped = path.trim_matches(|c| c == '"' || c == '`').to_string();
  out.push(RawImport {
    spec: stripped.clone(),
    kind: ImportKind::Bare,
    line,
    statement: stmt,
    local_name: name,
    raw_path: Some(stripped),
    namespace: false,
    exports: Vec::new(),
    require: false,
    scope: UseScope::default(),
  });
}

// ---- C / C++ ----

fn extract_c_family(src: &str, lang: SupportLang) -> Vec<RawImport> {
  let Some(ast) = crate::parse::ast_grep(lang, src) else {
    return Vec::new();
  };
  cpp_imports_from_tree(&ast.root())
}

fn cpp_imports_from_tree<D: Doc>(root: &Node<'_, D>) -> Vec<RawImport> {
  let mut out = Vec::new();
  _walk_cpp(root, &mut out);
  out
}

fn _walk_cpp<'a, D: Doc>(node: &Node<'a, D>, out: &mut Vec<RawImport>) {
  for c in node.children() {
    if !c.is_named() {
      continue;
    }
    let kind = c.kind();
    let kind = kind.as_ref();
    if kind == "preproc_include" {
      consume_cpp_include(&c, out);
    } else if matches!(
      kind,
      "namespace_definition"
        | "linkage_specification"
        | "translation_unit"
        | "preproc_ifdef"
        | "preproc_if"
        | "preproc_else"
        | "preproc_elif"
        | "preproc_elifdef"
    ) {
      // Headers commonly wrap includes in `#ifndef … #endif` guards or
      // `extern "C" { … }`; namespaces also occasionally hold them.
      _walk_cpp(&c, out);
    }
  }
}

fn consume_cpp_include<'a, D: Doc>(node: &Node<'a, D>, out: &mut Vec<RawImport>) {
  let line = (node.start_pos().line() + 1) as u32;
  let stmt = node.text().into_owned();
  for sub in node.children() {
    if !sub.is_named() {
      continue;
    }
    let k = sub.kind();
    let k = k.as_ref();
    if let Some(path) = cpp_quoted_include_path(&sub) {
      // `#include "local.h"` — local include, resolve relative.
      let spec = if path.starts_with("./") || path.starts_with("../") {
        path.clone()
      } else {
        format!("./{}", path)
      };
      out.push(RawImport {
        spec,
        kind: ImportKind::Bare,
        line,
        statement: stmt.clone(),
        local_name: None,
        raw_path: Some(path),
        namespace: false,
        exports: Vec::new(),
        require: false,
        scope: UseScope::default(),
      });
    } else if k == "system_lib_string" {
      // `#include <vector>` — system header. Emit so it shows up in
      // external listings; the resolver won't find it inside the project.
      let raw = sub.text().into_owned();
      let inner = raw
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .to_string();
      if inner.is_empty() {
        continue;
      }
      out.push(RawImport {
        spec: inner.clone(),
        kind: ImportKind::Bare,
        line,
        statement: stmt.clone(),
        local_name: None,
        raw_path: Some(format!("<{}>", inner)),
        namespace: false,
        exports: Vec::new(),
        require: false,
        scope: UseScope::default(),
      });
    }
  }
}

fn cpp_quoted_include_path<D: Doc>(node: &Node<'_, D>) -> Option<String> {
  if node.kind() != "string_literal" {
    return None;
  }
  let raw = node.text();
  let path = raw.trim().strip_prefix('"')?.strip_suffix('"')?;
  (!path.is_empty()).then(|| path.to_owned())
}

// ---- PHP ----

fn extract_php(src: &str) -> Vec<RawImport> {
  let lang = SupportLang::Php;
  let Some(ast) = crate::parse::ast_grep(lang, src) else {
    return Vec::new();
  };
  let root = ast.root();
  let mut out = Vec::new();
  _walk_php(&root, &mut out);
  out
}

/// Type imports apply from the directive to the end of its namespace block.
fn php_imports_from_tree<D: Doc>(
  root: &Node<'_, D>,
  source: &str,
) -> Vec<(std::ops::Range<usize>, RawImport)> {
  let source_end = source.len();
  let mut namespaces = root
    .children()
    .filter(|node| node.kind() == "namespace_definition")
    .map(|node| node.range().start)
    .peekable();
  let mut out = Vec::new();
  let mut recovered_until = 0usize;
  for node in root.children() {
    if node.kind() == "namespace_definition" {
      namespaces.next();
      if let Some(body) = node.field("body") {
        let end = body.range().end;
        let mut inner_until = 0usize;
        for directive in body.children() {
          if directive.range().start < inner_until {
            continue;
          }
          if directive.kind() == "ERROR" {
            if let Some(after) = recover_php_leading_backslash_group_use(
              source,
              directive.range().start,
              end,
              (directive.start_pos().line() + 1) as u32,
              &mut out,
            ) {
              inner_until = after;
              continue;
            }
          }
          scoped_php_use(&directive, end, &mut out);
        }
      }
    } else {
      if node.range().start < recovered_until {
        continue;
      }
      let end = namespaces.peek().copied().unwrap_or(source_end);
      if node.kind() == "ERROR" {
        if let Some(after) = recover_php_leading_backslash_group_use(
          source,
          node.range().start,
          end,
          (node.start_pos().line() + 1) as u32,
          &mut out,
        ) {
          recovered_until = after;
          continue;
        }
      }
      scoped_php_use(&node, end, &mut out);
    }
  }
  out
}

/// Recover `use \App\Api\{Base, Foo as Bar};` which tree-sitter-php 0.24 fails
/// to parse because `_namespace_use_group` omits `optional('\\')` before `namespace_name`.
fn recover_php_leading_backslash_group_use(
  source: &str,
  start: usize,
  end: usize,
  line: u32,
  out: &mut Vec<(std::ops::Range<usize>, RawImport)>,
) -> Option<usize> {
  let slice = source.get(start..end)?;
  let rest = slice.trim_start();
  let lead_ws = slice.len() - rest.len();
  if rest.len() < 4
    || !rest[..3].eq_ignore_ascii_case("use")
    || !rest.as_bytes()[3].is_ascii_whitespace()
  {
    return None;
  }
  let after_use = rest[3..].trim_start();
  // Skip `use function \...` and `use const \...`.
  for kw in ["function", "const"] {
    if after_use.len() > kw.len()
      && after_use[..kw.len()].eq_ignore_ascii_case(kw)
      && after_use.as_bytes()[kw.len()].is_ascii_whitespace()
    {
      return None;
    }
  }
  if !after_use.starts_with('\\') {
    return None;
  }
  let open = after_use.find('{')?;
  let prefix_raw = after_use[..open].trim();
  if prefix_raw.contains(';') {
    return None;
  }
  let close = after_use[open + 1..].find('}')? + open + 1;
  let body = &after_use[open + 1..close];
  let semi_rel = after_use[close + 1..].find(';')?;
  let stmt_end_in_after = close + 1 + semi_rel + 1;
  let after_use_offset = start + lead_ws + (rest.len() - after_use.len());
  let stmt_end = after_use_offset + stmt_end_in_after;
  let statement = source[start + lead_ws..stmt_end].to_owned();
  let prefix = prefix_raw.trim_matches('\\').trim();
  if prefix.is_empty() {
    return None;
  }
  let scope = stmt_end..end;
  for raw_item in body.split(',') {
    let item = raw_item.trim();
    if item.is_empty() {
      continue;
    }
    let mut skip_non_type = false;
    for kw in ["function", "const"] {
      if item.len() > kw.len()
        && item[..kw.len()].eq_ignore_ascii_case(kw)
        && item.as_bytes()[kw.len()].is_ascii_whitespace()
      {
        skip_non_type = true;
        break;
      }
    }
    if skip_non_type {
      continue;
    }
    let (name_part, alias) = split_php_as(item);
    let name_part = name_part.trim().trim_start_matches('\\');
    if name_part.is_empty() {
      continue;
    }
    let path = format!("{prefix}\\{name_part}");
    out.push((
      scope.clone(),
      RawImport {
        spec: path.replace('\\', "/"),
        kind: ImportKind::Use,
        line,
        statement: statement.clone(),
        local_name: alias.map(str::to_owned),
        raw_path: Some(path),
        namespace: false,
        exports: Vec::new(),
        require: false,
        scope: UseScope::default(),
      },
    ));
  }
  Some(stmt_end)
}

fn split_php_as(item: &str) -> (&str, Option<&str>) {
  let bytes = item.as_bytes();
  for i in 1..bytes.len().saturating_sub(3) {
    if bytes[i - 1].is_ascii_whitespace()
      && bytes[i..i + 2].eq_ignore_ascii_case(b"as")
      && bytes[i + 2].is_ascii_whitespace()
    {
      let alias = item[i + 2..].trim();
      if !alias.is_empty() {
        return (&item[..i], Some(alias));
      }
    }
  }
  (item, None)
}

fn scoped_php_use<'a, D: Doc>(
  node: &Node<'a, D>,
  end: usize,
  out: &mut Vec<(std::ops::Range<usize>, RawImport)>,
) {
  if node.kind() != "namespace_use_declaration" || node.field("type").is_some() {
    return;
  }
  let group = node.field("body");
  let clauses = group.as_ref().unwrap_or(node);
  let mut items = clauses
    .children()
    .filter(|c| c.kind() == "namespace_use_clause")
    .peekable();
  // In an ungrouped list, a leading `function` or `const` applies to every item.
  if group.is_none() && items.peek().is_some_and(|c| c.field("type").is_some()) {
    return;
  }
  let prefix = group.as_ref().and_then(|_| {
    node
      .children()
      .find(|c| {
        matches!(
          c.kind().as_ref(),
          "namespace_name" | "qualified_name" | "namespace_name_as_prefix"
        )
      })
      .map(|p| p.text().trim_matches('\\').to_owned())
      .filter(|p| !p.is_empty())
  });
  let scope = node.range().end..end;
  for clause in items.filter(|c| c.field("type").is_none()) {
    let Some(name) = clause
      .children()
      .find(|c| matches!(c.kind().as_ref(), "name" | "qualified_name"))
    else {
      continue;
    };
    let item = name.text().trim_start_matches('\\').to_owned();
    let path = match &prefix {
      Some(prefix) => format!("{}\\{}", prefix, item),
      None => item,
    };
    out.push((
      scope.clone(),
      RawImport {
        spec: path.replace('\\', "/"),
        kind: ImportKind::Use,
        line: (node.start_pos().line() + 1) as u32,
        statement: node.text().into_owned(),
        local_name: clause.field("alias").map(|a| a.text().into_owned()),
        raw_path: Some(path),
        namespace: false,
        exports: Vec::new(),
        require: false,
        scope: UseScope::default(),
      },
    ));
  }
}

fn _walk_php<'a, D: Doc>(node: &Node<'a, D>, out: &mut Vec<RawImport>) {
  // Imports can appear inside any nesting structure (class bodies, method
  // bodies, conditionals, expressions), so every named node is entered, on
  // the walk's own stack: recursing overflowed on a deeply nested
  // expression (#161). Matching is type-driven, so the cost is negligible.
  crate::adapters::base::walk_preorder(node, |c| {
    if !c.is_named() {
      return false;
    }
    let kind = c.kind();
    let kind = kind.as_ref();
    if kind == "namespace_use_declaration" {
      consume_php_use(c, out);
      return false;
    }
    if matches!(
      kind,
      "require_expression"
        | "require_once_expression"
        | "include_expression"
        | "include_once_expression"
    ) {
      consume_php_require(c, out);
      return false;
    }
    true
  });
}

fn consume_php_use<'a, D: Doc>(node: &Node<'a, D>, out: &mut Vec<RawImport>) {
  let line = (node.start_pos().line() + 1) as u32;
  let stmt = node.text().into_owned();
  // `use App\Core\Foo;`, `use App\Core\Foo as Bar;`,
  // `use App\Core\{Foo, Bar};` — walk children for clauses.
  for sub in node.children() {
    if !sub.is_named() {
      continue;
    }
    let k = sub.kind();
    let k = k.as_ref();
    if k == "namespace_use_clause" || k == "namespace_use_group_clause" {
      let text = sub.text().into_owned();
      let (path, alias) = match text.split_once(" as ") {
        Some((p, a)) => (p.trim().to_string(), Some(a.trim().to_string())),
        None => (text.trim().to_string(), None),
      };
      let path = path.trim_start_matches('\\').to_string();
      if path.is_empty() {
        continue;
      }
      out.push(RawImport {
        spec: path.replace('\\', "/"),
        kind: ImportKind::Use,
        line,
        statement: stmt.clone(),
        local_name: alias,
        raw_path: Some(path),
        namespace: false,
        exports: Vec::new(),
        require: false,
        scope: UseScope::default(),
      });
    } else if k == "namespace_use_group" {
      // `use App\Core\{Foo, Bar};` — find the prefix qualified_name and
      // each member clause inside the group.
      let mut prefix: Option<String> = None;
      for inner in sub.children() {
        if !inner.is_named() {
          continue;
        }
        let ik = inner.kind();
        let ik = ik.as_ref();
        if (ik == "qualified_name" || ik == "namespace_name") && prefix.is_none() {
          prefix = Some(
            inner
              .text()
              .into_owned()
              .trim_start_matches('\\')
              .to_string(),
          );
        } else if ik == "namespace_use_group_clause" || ik == "namespace_use_clause" {
          let text = inner.text().into_owned();
          let (item, alias) = match text.split_once(" as ") {
            Some((p, a)) => (p.trim().to_string(), Some(a.trim().to_string())),
            None => (text.trim().to_string(), None),
          };
          let item = item.trim_start_matches('\\').to_string();
          let full = match &prefix {
            Some(p) if !p.is_empty() => format!("{}\\{}", p, item),
            _ => item,
          };
          if full.is_empty() {
            continue;
          }
          out.push(RawImport {
            spec: full.replace('\\', "/"),
            kind: ImportKind::Use,
            line,
            statement: stmt.clone(),
            local_name: alias,
            raw_path: Some(full),
            namespace: false,
            exports: Vec::new(),
            require: false,
            scope: UseScope::default(),
          });
        }
      }
    }
  }
}

fn consume_php_require<'a, D: Doc>(node: &Node<'a, D>, out: &mut Vec<RawImport>) {
  let line = (node.start_pos().line() + 1) as u32;
  let stmt = node.text().into_owned();
  // The argument is a string child — but `require('foo.php')` wraps the
  // string in a `parenthesized_expression`, so we may need to descend one
  // level. We bail on anything that's not a literal (concatenation,
  // variable, etc.) since dynamic paths can't be resolved statically.
  for sub in node.children() {
    if !sub.is_named() {
      continue;
    }
    if let Some(path) = _php_extract_string_arg(&sub) {
      if path.is_empty() {
        continue;
      }
      // Skip dynamic paths: __DIR__ concatenation and `$var`
      // interpolation never produce a static target.
      if path.contains("__DIR__") || path.contains('$') {
        continue;
      }
      let spec = if path.starts_with("./") || path.starts_with("../") {
        path.clone()
      } else {
        format!("./{}", path)
      };
      out.push(RawImport {
        spec,
        kind: ImportKind::Bare,
        line,
        statement: stmt.clone(),
        local_name: None,
        raw_path: Some(path),
        namespace: false,
        exports: Vec::new(),
        require: false,
        scope: UseScope::default(),
      });
      break;
    }
  }
}

/// Pull the literal path out of a require/include argument, descending
/// through one level of `parenthesized_expression` if present. Returns
/// None for any non-literal form (concatenation, variable, function call).
fn _php_extract_string_arg<'a, D: Doc>(node: &Node<'a, D>) -> Option<String> {
  let k = node.kind();
  let k = k.as_ref();
  if k == "string" || k == "encapsed_string" {
    let raw = node.text().into_owned();
    return Some(raw.trim().trim_matches('\'').trim_matches('"').to_string());
  }
  if k == "parenthesized_expression" {
    for inner in node.children() {
      if !inner.is_named() {
        continue;
      }
      if let Some(s) = _php_extract_string_arg(&inner) {
        return Some(s);
      }
    }
  }
  None
}

// ---- Ruby ----

// ---- Elixir ----

/// `alias` / `import` / `require` / `use`, then every other module the file
/// names (`Foo.Bar.baz()` needs no directive). The spec is the module name.
fn extract_elixir(src: &str) -> Vec<RawImport> {
  elixir_directives(src, crate::adapters::elixir::scan_modules(src))
}

fn elixir_directives(src: &str, scan: crate::adapters::elixir::ModuleScan) -> Vec<RawImport> {
  let lines: Vec<&str> = src.lines().collect();
  scan
    .directives
    .into_iter()
    .map(|d| RawImport {
      kind: match d.keyword {
        "alias" => ImportKind::Alias,
        "use" => ImportKind::Use,
        "reference" => ImportKind::Reference,
        "impl" => ImportKind::Impl,
        _ => ImportKind::Bare,
      },
      line: d.line,
      statement: lines
        .get(d.line as usize - 1)
        .map(|l| l.trim().to_string())
        .unwrap_or_default(),
      local_name: d.renamed.then_some(d.local),
      raw_path: Some(d.module.clone()),
      spec: d.module,
      namespace: false,
      exports: Vec::new(),
      require: false,
      scope: UseScope::default(),
    })
    .collect()
}

fn extract_ruby(src: &str) -> Vec<RawImport> {
  let lang = SupportLang::Ruby;
  let Some(ast) = crate::parse::ast_grep(lang, src) else {
    return Vec::new();
  };
  ruby_imports_from_tree(&ast.root())
}

fn ruby_imports_from_tree<D: Doc>(root: &Node<'_, D>) -> Vec<RawImport> {
  let mut out = Vec::new();
  _walk_ruby(root, &mut out);
  out
}

fn _walk_ruby<'a, D: Doc>(node: &Node<'a, D>, out: &mut Vec<RawImport>) {
  // `require_relative` calls can appear inside any block (class body,
  // method body, if/unless, begin/rescue). Walk the full tree, on the walk's
  // own stack (#161) — `consume_ruby_call` filters out non-import calls
  // cheaply.
  crate::adapters::base::walk_preorder(node, |c| {
    if !c.is_named() {
      return false;
    }
    if c.kind().as_ref() == "call" {
      consume_ruby_call(c, out);
      return false;
    }
    true
  });
}

fn consume_ruby_call<'a, D: Doc>(node: &Node<'a, D>, out: &mut Vec<RawImport>) {
  // tree-sitter-ruby exposes `method` and `arguments` fields on `call`.
  let method = match node.field("method") {
    Some(m) => m.text().into_owned(),
    None => return,
  };
  if !matches!(
    method.as_str(),
    "require" | "require_relative" | "load" | "autoload"
  ) {
    return;
  }
  let args = match node.field("arguments") {
    Some(a) => a,
    None => return,
  };
  // Collect named argument children in order. `autoload(const, file)` puts
  // the path in the SECOND positional slot; the rest put it first. Picking
  // by position handles `autoload "Foo", "path"` (where the const name is a
  // String) — naive "first string wins" would grab "Foo".
  let positional: Vec<_> = args.children().filter(|a| a.is_named()).collect();
  let path_arg = if method == "autoload" {
    positional.get(1)
  } else {
    positional.first()
  };
  let Some(path_arg) = path_arg else { return };
  if path_arg.kind().as_ref() != "string" {
    // Non-literal argument (variable, method call, interpolated string) —
    // can't resolve statically.
    return;
  }
  let raw = path_arg.text().into_owned();
  let path = raw.trim().trim_matches('\'').trim_matches('"').to_string();
  if path.is_empty() {
    return;
  }
  let line = (node.start_pos().line() + 1) as u32;
  let stmt = node.text().into_owned();

  if method == "require_relative" {
    // Ruby convention is to omit the `.rb` extension; append it so the
    // resolver's `target.is_file()` check finds the actual file.
    let path_with_ext = if path.ends_with(".rb") {
      path.clone()
    } else {
      format!("{}.rb", path)
    };
    let spec = if path_with_ext.starts_with("./") || path_with_ext.starts_with("../") {
      path_with_ext.clone()
    } else {
      format!("./{}", path_with_ext)
    };
    out.push(RawImport {
      spec,
      kind: ImportKind::Bare,
      line,
      statement: stmt,
      local_name: None,
      raw_path: Some(path),
      namespace: false,
      exports: Vec::new(),
      require: false,
      scope: UseScope::default(),
    });
  } else {
    // `require 'gem'`, `load`, `autoload` — without a `./` these target
    // $LOAD_PATH or gems, which live outside the repo. They show up in the
    // external list with the original path.
    out.push(RawImport {
      spec: path.clone(),
      kind: ImportKind::Bare,
      line,
      statement: stmt,
      local_name: None,
      raw_path: Some(path),
      namespace: false,
      exports: Vec::new(),
      require: false,
      scope: UseScope::default(),
    });
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn strip_quotes_handles_lone_quote_without_panic() {
    // Regression: a single `"` or `'` satisfies both starts_with and
    // ends_with against itself; without a length guard the slice
    // `t[1..t.len()-1]` would compute `1..0` and panic at runtime.
    // Real Scala/TS sources can produce lone-quote tokens when an
    // import path is malformed or a tree-sitter pass skips a child.
    assert_eq!(strip_quotes("\""), "\"");
    assert_eq!(strip_quotes("'"), "'");
    // Whitespace-padded lone quotes still hit the same code path.
    assert_eq!(strip_quotes("  \"  "), "\"");
  }

  #[test]
  fn strip_quotes_strips_paired_quotes() {
    assert_eq!(strip_quotes("\"hello\""), "hello");
    assert_eq!(strip_quotes("'world'"), "world");
    assert_eq!(strip_quotes("  \"x\"  "), "x");
  }

  #[test]
  fn strip_quotes_leaves_unquoted_unchanged() {
    assert_eq!(strip_quotes("foo"), "foo");
    assert_eq!(strip_quotes(""), "");
    // Mismatched delimiters: only `"x'` doesn't qualify as paired.
    assert_eq!(strip_quotes("\"x'"), "\"x'");
  }
}
