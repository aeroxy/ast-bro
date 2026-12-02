//! A Go type keeps its own range when its methods join it (#206). Go
//! declares methods apart from their type, and the type's range ran on to
//! its last method, so `show`, `context` and `diff` took in everything
//! declared between them as part of the type.

mod common;

use common::{stderr, stdout, Repo};

fn ok(r: &Repo, args: &[&str]) -> String {
  let out = r.run(args);
  assert!(out.status.success(), "{args:?}: stderr: {}", stderr(&out));
  stdout(&out)
}

#[test]
fn a_type_spans_its_own_declaration_and_keeps_its_methods() {
  let r = Repo::new();
  r.write(
    "cart.go",
    "package shop\n\ntype Cart struct{ N int }\n\ntype Server struct{}\n\n\
     func Unrelated() {}\n\nfunc (c Cart) Total() int { return c.N }\n",
  );
  let map = ok(&r, &["map", "cart.go"]);
  assert!(map.contains("    type Cart struct  L3\n"), "{map}");
  // The method is still the type's member, at its own lines.
  let cart = map.split("type Cart struct").nth(1).unwrap_or_default();
  let cart = cart.split("\n\n").next().unwrap_or_default();
  assert!(cart.contains("func (c Cart) Total() int  L9"), "{map}");

  let show = ok(&r, &["show", "cart.go", "Cart"]);
  assert!(show.contains("Cart struct{ N int }"), "{show}");
  assert!(!show.contains("Server"), "{show}");
  assert!(!show.contains("Unrelated"), "{show}");
}

#[test]
fn an_edit_between_a_type_and_its_method_is_not_the_type_s() {
  let r = Repo::new();
  r.write(
    "cart.go",
    "package shop\n\ntype Cart struct{ N int }\n\nfunc Unrelated() int { return 1 }\n\n\
     func (c Cart) Total() int { return c.N }\n",
  );
  r.commit("base");
  r.write(
    "cart.go",
    "package shop\n\ntype Cart struct{ N int }\n\nfunc Unrelated() int { return 2 }\n\n\
     func (c Cart) Total() int { return c.N }\n",
  );
  let diff = ok(&r, &["diff"]);
  assert!(diff.contains("~ function shop.Unrelated"), "{diff}");
  assert!(!diff.contains("shop.Cart  L"), "{diff}");
}
