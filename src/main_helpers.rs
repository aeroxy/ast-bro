use std::path::Path;

use ast_grep_core::Language;
use ast_grep_language::SupportLang;

use crate::adapters::base::LanguageAdapter;
use crate::adapters::cpp::CppAdapter;
use crate::adapters::csharp::CSharpAdapter;
use crate::adapters::elixir::ElixirAdapter;
use crate::adapters::go::GoAdapter;
use crate::adapters::java::JavaAdapter;
use crate::adapters::kotlin::KotlinAdapter;
use crate::adapters::php::PhpAdapter;
use crate::adapters::python::PythonAdapter;
use crate::adapters::ruby::RubyAdapter;
use crate::adapters::rust::RustAdapter;
use crate::adapters::scala::ScalaAdapter;
use crate::adapters::typescript::TypeScriptAdapter;
use crate::core::{Declaration, ParseResult};

/// Cheap check: would `parse_file_for_hook` accept this path?
/// Lets the hook skip files we can't render without reading them.
/// For extensionless files, peeks at the shebang line before reading the
/// full content — so scripts (#!/usr/bin/env python3, etc.) are detected.
pub fn can_parse_for_hook(path: &Path) -> bool {
  let ext = path
    .extension()
    .and_then(|o| o.to_str())
    .unwrap_or("")
    .to_ascii_lowercase();
  if matches!(
    ext.as_str(),
    "sql" | "ddl" | "dml" | "md" | "markdown" | "mdx" | "mdown"
  ) {
    return true;
  }
  if let Some(lang) = SupportLang::from_path(path) {
    return is_supported_adapter(lang);
  }
  // Extensionless file — check shebang
  if path.extension().is_none() {
    return crate::file_filter::detect_language(path)
      .map(is_supported_adapter)
      .unwrap_or(false);
  }
  false
}

/// The tree-sitter language `parse_source` parses `path` with: its
/// extension, or for an extensionless file a shebang at the head of
/// `source`. `None` for a file no tree-sitter adapter handles, which
/// includes SQL and Markdown (those parse without `ast-grep`).
pub(crate) fn tree_language(path: &Path, source: &[u8]) -> Option<SupportLang> {
  SupportLang::from_path(path)
    .or_else(|| {
      if path.extension().is_none() {
        crate::file_filter::detect_language_from_head(&source[..source.len().min(256)])
      } else {
        None
      }
    })
    .filter(|&l| is_supported_adapter(l))
}

fn is_supported_adapter(lang: SupportLang) -> bool {
  matches!(
    lang,
    SupportLang::Rust
      | SupportLang::Python
      | SupportLang::TypeScript
      | SupportLang::Tsx
      | SupportLang::JavaScript
      | SupportLang::CSharp
      | SupportLang::Go
      | SupportLang::Java
      | SupportLang::Kotlin
      | SupportLang::Scala
      | SupportLang::Cpp
      | SupportLang::Ruby
      | SupportLang::Php
      | SupportLang::Elixir
  )
}

pub fn parse_file_for_hook(path: &Path) -> Option<ParseResult> {
  parse_file_for(path, ParseFor::Navigation)
}

/// Parse `source` the way the file at `path` would be parsed: `path` picks
/// the adapter (its extension, or for an extensionless file a shebang in
/// `source`) and names the result. The file need not exist, which is how
/// `diff`, `log` and `blame` parse a file as it was at a revision.
pub fn parse_source(path: &Path, source: String) -> Option<ParseResult> {
  parse_source_for(path, source, ParseFor::Navigation)
}

pub(crate) fn parse_map_file(path: &Path) -> Option<ParseResult> {
  parse_file_for(path, ParseFor::MapV1)
}

pub(crate) fn parse_hierarchy_file(path: &Path) -> Option<ParseResult> {
  parse_file_for(path, ParseFor::Hierarchy)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ParseFor {
  Navigation,
  MapV1,
  Hierarchy,
}

fn parse_file_for(path: &Path, purpose: ParseFor) -> Option<ParseResult> {
  let source = crate::file_filter::read_source(path).ok()?;
  parse_source_for(path, source, purpose)
}

fn parse_source_for(path: &Path, source: String, purpose: ParseFor) -> Option<ParseResult> {
  // Lowercase to match can_parse_for_hook, so uppercase extensions
  // (README.MD, schema.SQL) aren't accepted there yet rejected here.
  let ext = path
    .extension()
    .and_then(|e| e.to_str())
    .unwrap_or("")
    .to_ascii_lowercase();
  let ext = ext.as_str();

  // Handle SQL files (regex-based parsing). `parse_sql` takes `&str`
  // directly — UTF-8 was already validated by `read_to_string` above.
  if matches!(ext, "sql" | "ddl" | "dml") {
    let mut r = crate::adapters::sql::parse_sql(path, &source);
    crate::core::populate_markers(&mut r.declarations, r.language);
    crate::core::normalize_doc_line_endings(&mut r.declarations);
    return Some(r);
  }

  if matches!(ext, "md" | "markdown" | "mdx" | "mdown") {
    let mut r = crate::adapters::markdown::parse_markdown(path, source.as_bytes())?;
    crate::core::populate_markers(&mut r.declarations, r.language);
    crate::core::normalize_doc_line_endings(&mut r.declarations);
    return Some(r);
  }

  let lang = tree_language(path, source.as_bytes())?;
  // C++ is parsed with its export macros blanked (#184); the adapter reads
  // the file's own bytes, which keep every offset.
  let blanked = matches!(lang, SupportLang::Cpp)
    .then(|| crate::adapters::cpp::blank_export_macros(&source))
    .flatten();
  let Some(ast) = crate::parse::ast_grep(lang, blanked.as_deref().unwrap_or(&source)) else {
    crate::parse::note_gave_up(path);
    return None;
  };
  let root = ast.root();
  let mut result = match lang {
    SupportLang::Rust => RustAdapter.parse(path, source.as_bytes(), root),
    SupportLang::Python => PythonAdapter.parse(path, source.as_bytes(), root),
    SupportLang::TypeScript | SupportLang::Tsx | SupportLang::JavaScript => {
      TypeScriptAdapter.parse(path, source.as_bytes(), root)
    }
    SupportLang::CSharp => CSharpAdapter.parse(path, source.as_bytes(), root),
    SupportLang::Go => GoAdapter.parse(path, source.as_bytes(), root),
    SupportLang::Java => JavaAdapter.parse(path, source.as_bytes(), root),
    SupportLang::Kotlin => KotlinAdapter.parse(path, source.as_bytes(), root),
    SupportLang::Scala => ScalaAdapter.parse(path, source.as_bytes(), root),
    SupportLang::Cpp => CppAdapter.parse(path, source.as_bytes(), root),
    SupportLang::Ruby => RubyAdapter.parse(path, source.as_bytes(), root),
    SupportLang::Php => match purpose {
      ParseFor::MapV1 => PhpAdapter::MapV1,
      _ => PhpAdapter::Scoped,
    }
    .parse(path, source.as_bytes(), root),
    SupportLang::Elixir => ElixirAdapter.parse(path, source.as_bytes(), root),
    _ => return None,
  };
  // Another file can supply an export, a static member type, a global using, or a C++ member alias.
  if purpose == ParseFor::Hierarchy
    && (matches!(
      lang,
      SupportLang::Cpp
        | SupportLang::CSharp
        | SupportLang::Java
        | SupportLang::TypeScript
        | SupportLang::Tsx
        | SupportLang::JavaScript
    ) || has_base_reference(&result.declarations))
  {
    result.hierarchy_imports = crate::deps::extract::hierarchy_imports(lang, &ast.root(), &source);
  }
  // One central pass enriches every adapter's output with `native_kind`,
  // `modifiers`, and `deprecated` derived from the language's source
  // conventions. Adapters stay focused on tree traversal.
  crate::core::populate_markers(&mut result.declarations, result.language);
  crate::core::normalize_doc_line_endings(&mut result.declarations);
  Some(result)
}

fn has_base_reference(declarations: &[Declaration]) -> bool {
  declarations
    .iter()
    .any(|decl| !decl.bases.is_empty() || has_base_reference(&decl.children))
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::deps::extract::HierarchyImports;
  use crate::deps::resolver::build::Lang;

  #[test]
  fn hierarchy_captures_python_imports_from_an_explicit_shebang() {
    let source = "#!/usr/bin/env python3\nfrom dep import Base\nclass Child(Base): pass\n";
    let result = parse_source_for(Path::new("script"), source.to_string(), ParseFor::Hierarchy)
      .expect("shebang script should parse");
    let HierarchyImports::Plain { lang, bindings } = result.hierarchy_imports else {
      panic!(
        "expected Python bindings, got {:?}",
        result.hierarchy_imports
      );
    };
    assert_eq!(lang, Lang::Python);
    assert_eq!(bindings[0].spec, "dep/Base");
  }

  #[test]
  fn hierarchy_captures_a_csharp_global_using_file_with_no_declarations() {
    let result = parse_source_for(
      Path::new("GlobalUsings.cs"),
      "global using App.Billing;".to_string(),
      ParseFor::Hierarchy,
    )
    .unwrap();
    assert!(result.declarations.is_empty(), "{:?}", result.declarations);
    let HierarchyImports::CSharp {
      directives: bindings,
      ..
    } = result.hierarchy_imports
    else {
      panic!("expected C# bindings, got {:?}", result.hierarchy_imports);
    };
    assert!(bindings[0].global, "{bindings:?}");
    assert_eq!(bindings[0].raw.spec, "App/Billing");
  }
}
