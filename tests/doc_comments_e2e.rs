//! The doc comment right above a declaration is in `map`, as `docs` in its JSON and in
//! `diff` (#366).

mod common;

use common::{stderr, stdout, Repo};

fn ok(r: &Repo, args: &[&str]) -> String {
  let out = r.run(args);
  assert!(out.status.success(), "{args:?}: {}", stderr(&out));
  stdout(&out)
}

/// The name of a declaration, and its doc comments.
type Documented = (&'static str, &'static [&'static str]);

/// A file, and the declarations in it that have one.
const FILES: &[(&str, &str, &[Documented])] = &[
  (
    "Cart.kt",
    "\
/** The file's. */
import a.B
import a.C

/** Another one's. */

/** A cart. */
@Inject
class Cart {
    /** The total. */
    fun total() = 1
    /* none */
    val size = 1 /** The size. */
    val most = 1
    /**********/
    fun add() = 2
}
class Item(
    /** What it costs. */
    val price: Int,
    /* none */ val size: Int,
)
/** The colors. */
enum class Color {
    /** Like a rose. */
    RED,
}
",
    &[
      ("Cart", &["/** A cart. */"]),
      ("total", &["/** The total. */"]),
      ("price", &["/** What it costs. */"]),
      ("Color", &["/** The colors. */"]),
      ("RED", &["/** Like a rose. */"]),
    ],
  ),
  (
    "Cart.php",
    "\
<?php
/** The file's. */
namespace Shop;

/** Another one's. */

/**
 * A cart.
 */
#[Entity]
final class Cart {
  /** Most. */
  const MAX = 9, MIN = 1;
  /** @var int */
  private $size;
  // none
  public function add() {}
  /** The total. */
  /* and no more */
  public function total() { return 1; }
}
/*** banner ***/
function free() {}
",
    &[
      ("Cart", &["/**\n * A cart.\n */"]),
      ("MAX", &["/** Most. */"]),
      ("$size", &["/** @var int */"]),
      ("total", &["/** The total. */"]),
    ],
  ),
  (
    "cart.rb",
    "\
# frozen_string_literal: true
# A cart.
class Cart
  # The total,
  # with tax.
  # rubocop:disable Metrics
  def total
    1
  end

  # Apart.

  def add; end
  MAX = 9 # trailing
  # shareable_constant_value: literal
  MIN = 1
  # :nodoc:
  def skip; end
  # :name::first is how it is called.
  def call(name); end
  def most; end
  # The name.
  attr_reader :name
  # Hidden.
  private def hide; end
end
",
    &[
      ("Cart", &["# A cart."]),
      ("total", &["# The total,", "# with tax."]),
      ("call", &["# :name::first is how it is called."]),
      (":name", &["# The name."]),
      ("hide", &["# Hidden."]),
    ],
  ),
  (
    "cart.hpp",
    "\
/** A cart. */
template <class T>
class Cart {
 public:
  /// The total,
  /// with tax.
  int total() const;
  int size; ///< The size.
  int most;
  /*! Its name. */
  const char *name;
  /// Adds one.
  template <class U> void add(U u);
  /// Swaps two.
  friend void swap(Cart &a, Cart &b) {}
};

// none
int free(int n);
/// C has it.
extern \"C\" int api(int n);
/** All of these. */
extern \"C\" {
/// Adds.
int sum(int a, int b);
}
namespace geo {
/**
 * An area.
 */
API
int area(int r);
//////////////////
int side(int r);
/** What is set up. */
REGISTER(area);
int edge(int r);
/** What is set up. */ REGISTER(edge);
int corner(int r);
}
",
    &[
      ("Cart", &["/** A cart. */"]),
      ("total", &["/// The total,", "/// with tax."]),
      ("name", &["/*! Its name. */"]),
      ("add", &["/// Adds one."]),
      ("swap", &["/// Swaps two."]),
      ("api", &["/// C has it."]),
      ("sum", &["/// Adds."]),
      ("area", &["/**\n * An area.\n */"]),
    ],
  ),
];

fn docs_of(declarations: &serde_json::Value, out: &mut Vec<(String, Vec<String>)>) {
  for d in declarations.as_array().into_iter().flatten() {
    let docs = d["docs"].as_array().into_iter().flatten();
    let docs: Vec<_> = docs
      .filter_map(|t| t.as_str())
      .map(str::to_string)
      .collect();
    if !docs.is_empty() {
      out.push((d["name"].as_str().unwrap().to_string(), docs));
    }
    docs_of(&d["children"], out);
  }
}

#[test]
fn a_declaration_has_the_doc_comment_above_it() {
  let r = Repo::new();
  for (file, text, want) in FILES {
    r.write(file, text);
    let json: serde_json::Value = serde_json::from_str(&ok(&r, &["map", file, "--json"])).unwrap();
    let mut found = Vec::new();
    docs_of(&json["files"][0]["declarations"], &mut found);
    let want: Vec<_> = (want.iter())
      .map(|(name, docs)| {
        (
          name.to_string(),
          docs.iter().map(|t| t.to_string()).collect(),
        )
      })
      .collect();
    assert_eq!(found, want, "{file}");
    let map = ok(&r, &["map", file]);
    assert!(map.contains(want[1].1[0].as_str()), "{map}");
  }
}

#[test]
fn a_changed_doc_comment_is_its_declarations() {
  let r = Repo::new();
  for (file, text, _) in FILES {
    r.write(file, text);
  }
  r.commit("one");
  for (file, text, _) in FILES {
    r.write(file, &text.replace("he total", "he sum"));
  }
  let diff = ok(&r, &["diff"]);
  for file in FILES.iter().map(|(file, ..)| file) {
    let of_file = diff.split(file).nth(1).unwrap_or_default();
    let row = of_file.lines().nth(1).unwrap_or_default();
    assert!(
      row.contains("Cart.total") && row.ends_with("docs"),
      "{file}: {diff}"
    );
  }
}

/// What the parser does not see stands between them: the C++ part of a C file, and a mark at
/// the start of the file.
#[test]
fn a_doc_comment_is_right_above() {
  let r = Repo::new();
  let part = "#ifdef __cplusplus\nnamespace geo { int only(void); }\n#endif\n";
  r.write(
    "geo.c",
    &format!("/** The C++ part. */\n{part}int area(int r);\n"),
  );
  r.write("cart.hpp", "\u{feff}/** A cart. */\nclass Cart {};\n");
  for (file, want) in [("geo.c", None), ("cart.hpp", Some("/** A cart. */"))] {
    let json: serde_json::Value = serde_json::from_str(&ok(&r, &["map", file, "--json"])).unwrap();
    let mut found = Vec::new();
    docs_of(&json["files"][0]["declarations"], &mut found);
    let found = found.first().map(|(_, docs)| docs.join("\n"));
    assert_eq!(found.as_deref(), want, "{file}");
  }
}

/// An attribute below the doc comment of several PHP constants is theirs.
#[test]
fn an_attribute_above_several_constants_changes_them() {
  let r = Repo::new();
  let text = "<?php\nclass Cart {\n  /** Most. */\n  #[Old]\n  const MAX = 9, MIN = 1;\n}\n";
  r.write("Cart.php", text);
  r.commit("one");
  r.write("Cart.php", &text.replace("Old", "New"));
  let diff = ok(&r, &["diff"]);
  for name in ["Cart.MAX", "Cart.MIN"] {
    let row = diff.lines().find(|l| l.contains(name));
    assert!(row.is_some_and(|row| row.ends_with("attrs")), "{diff}");
  }
}
