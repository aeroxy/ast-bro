//! Elixir member walk.
//!
//! tree-sitter-elixir has no declaration node kinds (`defmodule`, `def` and
//! `test "…" do` are all `call`s), so this walk recognises members by macro
//! name, through the adapter's [`definition`], and fills the same
//! [`SplitPlan`] as the generic walk. Modules are opened, `def` clauses are
//! callable members (adjacent clauses one outline entry, each a split point),
//! and any other `do`-block macro is a callable member, or a wrapper opened
//! in place when its blocks hold definitions.
use super::*;
use crate::adapters::elixir::{
  definition, exunit_block, module_forms, wrapped_bodies, Definition, ExUnitBlock,
};
use ast_grep_core::{Doc, Node};

/// What one form in a body is to the member walk.
enum Form {
  /// A module-like definition or an ExUnit `describe`: a member whose body
  /// is walked, under its name, in module `fqn` (a `describe`'s is its
  /// module's).
  Module {
    name: String,
    fqn: Option<String>,
    signature: String,
  },
  /// A function clause: a callable member, folded with its neighbours.
  Clause {
    key: (String, String, usize),
    name: String,
    signature: String,
  },
  /// A `do`-block macro call: a callable member with no name of its own.
  Block {
    signature: String,
  },
  /// A `do`-block macro call holding definitions: walked through.
  Wrapper,
  Other,
}

fn form_of<D: Doc>(node: &Node<'_, D>, source: &str, scope: &str) -> Form {
  match definition(node, scope) {
    Some(Definition::Module {
      name,
      fqn,
      signature,
    }) => {
      return Form::Module {
        name,
        fqn: Some(fqn),
        signature,
      }
    }
    Some(Definition::Function {
      keyword,
      name,
      arity,
      signature,
    }) => {
      return Form::Clause {
        key: (keyword, name.clone(), arity),
        name,
        signature,
      }
    }
    None => {}
  }
  // As in the adapter, a `test` / `setup` is one member whatever its body
  // defines, and a `describe` groups the tests in it. The signature is the
  // adapter's too, which ends before a `do:` body as well as a `do` block.
  match exunit_block(node) {
    Some(ExUnitBlock::Describe { name, signature }) => {
      return Form::Module {
        name,
        fqn: None,
        signature: one_line_signature(&signature),
      }
    }
    Some(ExUnitBlock::Leaf { signature }) => {
      return Form::Block {
        signature: one_line_signature(&signature),
      }
    }
    None => {}
  }
  let Some(target) = node.field("target").filter(|_| node.kind() == "call") else {
    return Form::Other;
  };
  // A remote call (`MyDsl.section "x" do … end`) is a block member like a
  // bare one, but only a bare one is opened, as in the adapter, which also
  // reads a quoted `def` as data that defines nothing here.
  let bare = target.kind() == "identifier";
  if !bare && target.kind() != "dot" {
    return Form::Other;
  }
  if bare && target.text() != "quote" && !wrapped_bodies(node).is_empty() {
    return Form::Wrapper;
  }
  if do_block(node).is_none() {
    Form::Other
  } else {
    Form::Block {
      signature: signature_of(node, source),
    }
  }
}

fn do_block<'a, D: Doc>(node: &Node<'a, D>) -> Option<Node<'a, D>> {
  node.children().find(|c| c.kind() == "do_block")
}

/// A `@doc` / `@spec` / … attribute, which does not end a run of clauses.
fn is_attribute<D: Doc>(node: &Node<'_, D>) -> bool {
  node.kind() == "unary_operator" && node.field("operator").is_some_and(|o| o.text() == "@")
}

/// The Elixir counterpart of the generic `collect_split_points`.
pub(super) fn collect_split_points<D: Doc>(
  node: &Node<'_, D>,
  source: &str,
  plan: &mut SplitPlan,
  trail: &mut Vec<String>,
  d: Descent,
) {
  walk(node.children().collect(), source, plan, trail, "", d);
}

/// The member walk of the forms of a body in module `scope` (`""` at the
/// top), whose full name `__MODULE__` stands for.
fn walk<D: Doc>(
  forms: Vec<Node<'_, D>>,
  source: &str,
  plan: &mut SplitPlan,
  trail: &mut Vec<String>,
  scope: &str,
  d: Descent,
) {
  let source_len = source.len();
  // The function the previous clause belongs to, and its outline entry.
  let mut last: Option<((String, String, usize), usize)> = None;
  for child in forms {
    if !child.is_named() {
      continue;
    }
    let range = child.range();
    let too_big = range.end.saturating_sub(range.start) > MAX_CHARS;
    let form = form_of(&child, source, scope);
    if !matches!(form, Form::Clause { .. }) && child.kind() != "comment" && !is_attribute(&child) {
      last = None;
    }

    let member = match form {
      Form::Module {
        name,
        fqn,
        signature,
      } => {
        let breadcrumb = join_trail(trail, Some(&name));
        plan.members.push(MemberSpan {
          start: range.start,
          end: range.end,
          breadcrumb,
          signature,
        });
        // A module's body may be a `do:` value; a `describe`'s is read only
        // from its `do` block, as in `map`.
        let forms = match &fqn {
          Some(_) => module_forms(&child),
          None => do_block(&child)
            .map(|b| b.children().collect())
            .unwrap_or_default(),
        };
        if !forms.is_empty() && !d.exhausted() {
          trail.push(name);
          let next = d.into_child(range.end.saturating_sub(range.start));
          walk(
            forms,
            source,
            plan,
            trail,
            fqn.as_deref().unwrap_or(scope),
            next,
          );
          trail.pop();
        }
        true
      }
      Form::Clause {
        key,
        name,
        signature,
      } => {
        let breadcrumb = join_trail(trail, Some(&name));
        match &last {
          Some((k, idx)) if *k == key => plan.members[*idx].end = range.end,
          _ => {
            plan.members.push(MemberSpan {
              start: range.start,
              end: range.end,
              breadcrumb: breadcrumb.clone(),
              signature,
            });
            last = Some((key, plan.members.len() - 1));
          }
        }
        if too_big {
          deep_region(&child, source_len, breadcrumb, plan);
        }
        true
      }
      Form::Block { signature } => {
        let breadcrumb = join_trail(trail, None);
        plan.members.push(MemberSpan {
          start: range.start,
          end: range.end,
          breadcrumb: breadcrumb.clone(),
          signature,
        });
        if too_big {
          deep_region(&child, source_len, breadcrumb, plan);
        }
        true
      }
      Form::Wrapper => {
        if !d.exhausted() {
          let next = d.into_child(range.end.saturating_sub(range.start));
          for block in wrapped_bodies(&child) {
            walk(block.children().collect(), source, plan, trail, scope, next);
          }
        }
        false
      }
      Form::Other => false,
    };

    // As in the generic walk: every named child splits at the file root,
    // only members below it.
    if d.ast > 0 && !member {
      continue;
    }
    if range.end > *plan.member_points.last().unwrap() && range.end <= source_len {
      plan.member_points.push(range.end);
    }
  }
}

/// Record an oversized callable's statement boundaries for `Part` chunks.
fn deep_region<D: Doc>(
  node: &Node<'_, D>,
  source_len: usize,
  breadcrumb: String,
  plan: &mut SplitPlan,
) {
  let range = node.range();
  let mut points = vec![range.start];
  collect_body_points(node, source_len, &mut points);
  if points.last() != Some(&range.end) && range.end <= source_len {
    points.push(range.end);
  }
  if points.len() > 2 {
    plan.deep.push(DeepRegion {
      start: range.start,
      end: range.end,
      breadcrumb,
      points,
    });
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn members(src: &str) -> Vec<(String, String)> {
    build_split_plan(src, SupportLang::Elixir)
      .expect("parsed")
      .members
      .into_iter()
      .map(|m| (m.breadcrumb, m.signature))
      .collect()
  }

  #[rustfmt::skip]
    #[test]
    fn every_definition_form_keeps_its_signature() {
        let cases = [
            ("defmodule Db do\n  defp connect(host, port), do: {host, port}\nend\n",
             "defp connect(host, port)"),
            ("defimpl String.Chars, for: Db do\n  def to_string(_), do: \"db\"\nend\n",
             "defimpl String.Chars, for: Db"),
            ("defmodule DbTest do\n  test \"connects\", %{db: db} do\n    assert db\n  end\nend\n",
             "test \"connects\", %{db: db}"),
            ("defmodule K do\n  defn softmax(t), do: Nx.exp(t) / Nx.sum(Nx.exp(t))\nend\n",
             "defn softmax(t)"),
        ];
        for (src, want) in cases {
            let sigs: Vec<String> = members(src).into_iter().map(|(_, s)| s).collect();
            assert!(sigs.iter().any(|s| s == want), "want {want:?}, got {sigs:?}");
        }
    }

  #[test]
  fn clauses_of_one_function_are_one_outline_entry() {
    let src = "defmodule A do\n  @doc \"f\"\n  def f(0), do: 1\n  @spec f(integer) :: integer\n  def f(n), do: n\n  def f(a, b), do: a + b\n  defp f(x, y, z), do: x\nend\n";
    let got = members(src);
    assert_eq!(
      got,
      vec![
        ("A".to_string(), "defmodule A".to_string()),
        ("A > f".to_string(), "def f(0)".to_string()),
        ("A > f".to_string(), "def f(a, b)".to_string()),
        ("A > f".to_string(), "defp f(x, y, z)".to_string()),
      ]
    );
    let plan = build_split_plan(src, SupportLang::Elixir).expect("parsed");
    // The folded entry spans both clauses of f/1.
    let f1 = &plan.members[1];
    assert_eq!(
      &src[f1.start..f1.end],
      "def f(0), do: 1\n  @spec f(integer) :: integer\n  def f(n), do: n"
    );
  }

  #[test]
  fn a_typed_head_names_its_function() {
    // `deftyped` is a user macro whose head carries a return type.
    let src =
      "defmodule K do\n  deftyped f(0) :: integer, do: 1\n  deftyped f(n) :: integer, do: n\nend\n";
    let crumbs: Vec<String> = members(src).into_iter().map(|(b, _)| b).collect();
    assert_eq!(crumbs, vec!["K", "K > f"]);
  }

  #[test]
  fn another_form_between_clauses_ends_the_run() {
    let src = "defmodule A do\n  def f(0), do: 1\n  @x 1\n  def f(n), do: n\nend\n";
    // `@x 1` is an attribute, which annotates; it does not end the run.
    assert_eq!(members(src).len(), 2);
    let src = "defmodule A do\n  def f(0), do: 1\n  plug :x\n  def f(n), do: n\nend\n";
    assert_eq!(members(src).len(), 3);
  }

  #[test]
  fn nested_modules_carry_their_parents_in_the_breadcrumb() {
    let src = "defmodule A do\n  defmodule B.C do\n    def g, do: 1\n  end\nend\n";
    let crumbs: Vec<String> = members(src).into_iter().map(|(b, _)| b).collect();
    assert_eq!(crumbs, vec!["A", "A > B.C", "A > B.C > g"]);
  }

  #[test]
  fn a_wrapper_holding_definitions_is_opened_not_listed() {
    let src = "defmodule A do\n  if true do\n    def g, do: 1\n  else\n    def h, do: 2\n  end\n  test \"t\" do\n    if x do\n      :ok\n    end\n  end\nend\n";
    let sigs: Vec<String> = members(src).into_iter().map(|(_, s)| s).collect();
    assert_eq!(sigs, vec!["defmodule A", "def g", "def h", "test \"t\""]);
  }

  #[test]
  fn a_test_that_defines_a_module_is_one_member() {
    // As in `map`: the test is listed, the module in its body is not.
    let src = "defmodule ATest do\n  use ExUnit.Case\n\n  test \"defines a module\" do\n    defmodule Inner do\n      def f, do: 1\n    end\n  end\n\n  setup do\n    defmodule S do\n    end\n  end\nend\n";
    let sigs: Vec<String> = members(src).into_iter().map(|(_, s)| s).collect();
    assert_eq!(
      sigs,
      vec!["defmodule ATest", "test \"defines a module\"", "setup"]
    );
  }

  #[test]
  fn a_keyword_bodied_test_keeps_only_its_header() {
    // As in `map`: the signature ends before `do:`, not at 200 characters
    // into the body.
    let src = "defmodule T do\n  setup do: :ok\n  test \"works\", %{a: a}, do: assert(secret == a)\n  describe \"g\", do: test(\"t\", do: :ok)\n  test \"wrapped\", %{\n    b: b\n  } do\n  end\nend\n";
    let sigs: Vec<String> = members(src).into_iter().map(|(_, s)| s).collect();
    assert_eq!(
      sigs,
      vec![
        "defmodule T",
        "setup",
        "test \"works\", %{a: a}",
        "describe \"g\"",
        // A wrapped header is still one line.
        "test \"wrapped\", %{ b: b }"
      ]
    );
    // A long label is capped like every other outline signature.
    let label = "x".repeat(300);
    let src = format!("defmodule T do\n  test \"{label}\" do\n  end\nend\n");
    let sig = members(&src).pop().unwrap().1;
    assert!(sig.ends_with('…'), "{sig}");
    assert_eq!(sig.chars().count(), MAX_SIGNATURE_CHARS + 1, "{sig}");
  }

  #[test]
  fn a_describe_is_opened_and_named_on_the_trail() {
    // phoenix_live_view's `async_test.exs` writes its tests in a `for`.
    let src = "defmodule T do\n  describe \"x\" do\n    for n <- [1] do\n      test \"t#{n}\" do\n        :ok\n      end\n    end\n  end\nend\n";
    assert_eq!(
      members(src),
      vec![
        ("T".to_string(), "defmodule T".to_string()),
        ("T > describe x".to_string(), "describe \"x\"".to_string()),
        ("T > describe x".to_string(), "test \"t#{n}\"".to_string()),
      ]
    );
    // Plug's `query_test.exs`: one test name in two groups.
    let src = "defmodule Q do\n  describe \"decode\" do\n    test \"nested lists\" do\n    end\n  end\n  describe \"encode\" do\n    test \"nested lists\" do\n    end\n  end\nend\n";
    let crumbs: Vec<String> = members(src).into_iter().map(|(b, _)| b).collect();
    assert_eq!(
      crumbs,
      vec![
        "Q",
        "Q > describe decode",
        "Q > describe decode",
        "Q > describe encode",
        "Q > describe encode"
      ]
    );
  }

  #[test]
  fn a_describe_label_is_written_as_is_on_the_trail() {
    // `: :` keeps a label out of a qn's `::` joins; a breadcrumb is no qn.
    let src =
      "defmodule T do\n  describe \"A::B handling\" do\n    test \"t\" do\n    end\n  end\nend\n";
    let crumbs: Vec<String> = members(src).into_iter().map(|(b, _)| b).collect();
    assert_eq!(crumbs[1], "T > describe A::B handling");
  }

  #[test]
  fn a_public_and_a_private_function_are_two_entries() {
    let src = "defmodule A do\n  def f(0), do: 1\n  defp f(n), do: n\nend\n";
    assert_eq!(members(src).len(), 3);
  }

  #[test]
  fn a_comment_between_clauses_does_not_end_the_run() {
    let src = "defmodule A do\n  def f(0), do: 1\n  # the rest\n  def f(n), do: n\nend\n";
    assert_eq!(members(src).len(), 2);
  }

  #[test]
  fn a_module_splits_only_at_its_members() {
    let src = "defmodule A do\n  use B\n  @x 1\n  def f, do: 1\n  plug :p\nend\n";
    let plan = build_split_plan(src, SupportLang::Elixir).expect("parsed");
    let at = |s: &str| src.find(s).unwrap() + s.len();
    // Inside the module only `def f` splits; then the module's end and the file's.
    assert_eq!(
      plan.member_points,
      vec![0, at("def f, do: 1"), src.len() - 1, src.len()]
    );
  }

  #[test]
  fn deeply_nested_modules_stop_at_the_depth_limit() {
    let depth = 80;
    let src = format!(
      "{}{}",
      "defmodule M do\n".repeat(depth),
      "end\n".repeat(depth)
    );
    let n = members(&src).len();
    assert!(n < depth, "{n} members for {depth} modules");
  }

  #[test]
  fn a_remote_do_block_call_is_a_member() {
    // As a bare `section "y" do … end` is. It is not opened, as `map` does
    // not open it.
    let src = "defmodule A do\n  MyDsl.section \"x\" do\n    :ok\n  end\n  Kernel.if true do\n    def f, do: 1\n  end\nend\n";
    let sigs: Vec<String> = members(src).into_iter().map(|(_, s)| s).collect();
    assert_eq!(
      sigs,
      vec!["defmodule A", "MyDsl.section \"x\"", "Kernel.if true"]
    );
  }

  #[test]
  fn a_keyword_bodied_module_is_opened() {
    let src = "defmodule M, do: (def run(), do: :ok; def stop, do: :ok)\ndefmodule N, do: def(go(x), do: x)\n";
    assert_eq!(
      members(src),
      vec![
        ("M".to_string(), "defmodule M".to_string()),
        ("M > run".to_string(), "def run()".to_string()),
        ("M > stop".to_string(), "def stop".to_string()),
        ("N".to_string(), "defmodule N".to_string()),
        ("N > go".to_string(), "def go(x)".to_string()),
      ]
    );
  }

  #[test]
  fn a_wrapper_in_a_wrapper_is_opened() {
    let src = "defmodule A do\n  if a do\n    if b do\n      def g, do: 1\n    end\n  end\nend\n";
    let sigs: Vec<String> = members(src).into_iter().map(|(_, s)| s).collect();
    assert_eq!(sigs, vec!["defmodule A", "def g"]);
  }

  #[test]
  fn a_quoted_definition_is_not_a_member() {
    // A quoted `def` is data: it defines nothing in `A`.
    let src = "defmodule A do\n  quote do\n    def g, do: 1\n  end\nend\n";
    let sigs: Vec<String> = members(src).into_iter().map(|(_, s)| s).collect();
    assert_eq!(sigs, vec!["defmodule A", "quote"]);
    // Nor does it make the block around it a wrapper: the `if` is listed,
    // not opened.
    let src =
      "defmodule A do\n  if a() do\n    quote do\n      def g, do: 1\n    end\n  end\nend\n";
    let sigs: Vec<String> = members(src).into_iter().map(|(_, s)| s).collect();
    assert_eq!(sigs, vec!["defmodule A", "if a()"]);
  }

  #[test]
  fn an_implementation_is_named_by_its_type() {
    let crumbs = |src: &str| -> Vec<String> { members(src).into_iter().map(|(b, _)| b).collect() };
    let src = "defimpl String.Chars, for: Db do\n  def to_string(_), do: \"db\"\nend\n";
    assert_eq!(
      crumbs(src),
      vec!["String.Chars.Db", "String.Chars.Db > to_string"]
    );
    let src = "defimpl P, for: [A, B] do\n  def f(_), do: 1\nend\n";
    assert_eq!(crumbs(src), vec!["P.A", "P.A > f"]);
    let src = "defmodule A do\n  defimpl P do\n    def f(_), do: 1\n  end\nend\n";
    assert_eq!(crumbs(src), vec!["A", "A > P.A", "A > P.A > f"]);
    // `__MODULE__` names the enclosing module, nested ones included, as in
    // `map`.
    let src = "defmodule Foo.Bar do\n  defmodule Baz do\n    defimpl Inspect, for: __MODULE__ do\n    end\n  end\n  defimpl P, for: [__MODULE__.Sub] do\n  end\nend\n";
    assert_eq!(
      crumbs(src),
      vec![
        "Foo.Bar",
        "Foo.Bar > Baz",
        "Foo.Bar > Baz > Inspect.Foo.Bar.Baz",
        "Foo.Bar > P.Foo.Bar.Sub"
      ]
    );
    // Outside a module it stays as written, as in `map`.
    let src = "defimpl P, for: __MODULE__ do\nend\n";
    assert_eq!(crumbs(src), vec!["P.__MODULE__"]);
  }
}
