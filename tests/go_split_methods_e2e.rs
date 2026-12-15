//! A Go method can be declared in any file of its type's package. The
//! adapter, reading one file, attaches a method to its type only where the
//! file declares the type, so a method in another file (`server_ops.go`
//! beside `server.go`) was named as a package-level function, `Server.Stop`
//! was not found, and `s.listen()` stayed unresolved because pass C kept
//! only the caller's imports, which never hold its own package (#183).

mod common;

use common::{stderr, stdout, Repo};

fn ok(r: &Repo, args: &[&str]) -> String {
  let out = r.run(args);
  assert!(out.status.success(), "{args:?}: stderr: {}", stderr(&out));
  stdout(&out)
}

fn repo() -> Repo {
  let r = Repo::new();
  r.write("go.mod", "module example.com/srv\n\ngo 1.21\n");
  r.write(
    "server.go",
    "package srv\n\ntype Server struct{}\n\nfunc (s *Server) Start() { s.listen() }\n",
  );
  r.write(
    "server_ops.go",
    "package srv\n\nfunc (s *Server) listen() {}\n\nfunc (s *Server) Stop() {}\n\nfunc (s *Server) Ping() {}\n",
  );
  // The directory's external test package and another package declare a
  // `listen` too; neither is `s.listen()`'s.
  r.write(
    "server_test.go",
    "package srv_test\n\ntype Probe struct{}\n\nfunc (p *Probe) listen() {}\n\nfunc (p *Probe) Ping() {}\n",
  );
  r.write(
    "other/other.go",
    "package other\n\ntype Other struct{}\n\nfunc (o *Other) listen() {}\n",
  );
  // A test file of the package itself keeps test candidates, so only the
  // package name tells `srv_test`'s `Ping` apart from `srv`'s.
  r.write(
    "server_internal_test.go",
    "package srv\n\nfunc check(s *Server) { s.Ping() }\n",
  );
  r.write("box.go", "package srv\n\ntype Box[T any] struct{ v T }\n");
  r.write(
    "box_ops.go",
    "package srv\n\nfunc (b *Box[T]) Get() T { return b.v }\n",
  );
  r
}

#[test]
fn a_method_in_another_file_is_its_type_s() {
  let r = repo();
  let show = ok(&r, &["show", ".", "Server.Stop"]);
  assert!(show.contains("srv.Server.Stop (method)"), "{show}");
  let show = ok(&r, &["show", ".", "Box.Get"]);
  assert!(show.contains("srv.Box.Get (method)"), "{show}");
  // `map` outlines the file as written.
  let map = ok(&r, &["map", "server_ops.go"]);
  assert!(map.contains("func (s *Server) listen()"), "{map}");
}

#[test]
fn a_call_through_the_receiver_reaches_it_in_its_package() {
  let r = repo();
  let callees = ok(&r, &["callees", "Server.Start", "."]);
  assert!(
    callees.contains("server_ops.go::srv::Server::listen  (Inferred)"),
    "{callees}"
  );
  let callers = ok(&r, &["callers", "Server.listen", "."]);
  assert!(
    callers.contains("server.go::srv::Server::Start"),
    "{callers}"
  );
  let callees = ok(&r, &["callees", "check", "."]);
  assert!(
    callees.contains("server_ops.go::srv::Server::Ping  (Inferred)"),
    "{callees}"
  );
}

#[test]
fn context_of_the_type_holds_its_methods_from_every_file() {
  let r = repo();
  // Another directory's package of the same name has a `Server` of its own.
  r.write(
    "cmd/srv/main.go",
    "package srv\n\ntype Server struct{}\n\nfunc (s *Server) Drain() {}\n",
  );
  let context = ok(&r, &["context", "server.go::srv::Server", ".", "--json"]);
  let report: serde_json::Value = serde_json::from_str(&context).unwrap();
  let methods: Vec<&str> = report["report"]["entries"]
    .as_array()
    .unwrap()
    .iter()
    .filter(|e| e["label"].as_str().is_some_and(|l| l.starts_with("method")))
    .filter_map(|e| e["qn"].as_str())
    .collect();
  for method in [
    "server.go::srv::Server::Start",
    "server_ops.go::srv::Server::Stop",
    "server_ops.go::srv::Server::listen",
  ] {
    assert!(methods.contains(&method), "{method}: {methods:?}");
  }
  assert!(
    !methods
      .iter()
      .any(|m| m.contains("Probe") || m.contains("Other") || m.contains("Drain")),
    "{methods:?}"
  );
}

#[test]
fn an_import_qualified_call_keeps_the_answer_its_imports_give() {
  // The package's own names count only when the imports offer none:
  // `lib.X.Read()` stays `lib`'s, beside a `Read` of the caller's package.
  let r = Repo::new();
  r.write("go.mod", "module example.com/app\n\ngo 1.21\n");
  r.write(
    "app/app.go",
    "package app\n\nimport \"example.com/app/lib\"\n\nfunc use() { lib.X.Read() }\n",
  );
  r.write(
    "app/local.go",
    "package app\n\ntype Local struct{}\n\nfunc (l *Local) Read() string { return \"\" }\n",
  );
  r.write(
    "lib/lib.go",
    "package lib\n\ntype Reader struct{}\n\nfunc (r *Reader) Read() string { return \"\" }\n\nvar X = &Reader{}\n",
  );
  let callees = ok(&r, &["callees", "use", "."]);
  assert!(
    callees.contains("lib/lib.go::lib::Reader::Read  (Inferred)"),
    "{callees}"
  );
}

#[test]
fn a_type_named_like_its_package_takes_its_methods_from_other_files() {
  let r = Repo::new();
  r.write("go.mod", "module example.com/m\n\ngo 1.21\n");
  r.write("foo/a.go", "package foo\n\ntype foo struct{}\n");
  r.write("foo/b.go", "package foo\n\nfunc (f *foo) m() {}\n");
  let show = ok(&r, &["show", ".", "foo.m"]);
  assert!(show.contains("foo.foo.m (method)"), "{show}");
}

#[test]
fn a_comment_in_the_receiver_hides_no_method() {
  // Glued to the names around it, or a line comment in a receiver written
  // over several lines: the method is still its type's.
  let r = repo();
  r.write(
    "server_more.go",
    "package srv\n\nfunc (s/* receiver */*Server) Glued() {}\n\nfunc (\n\t// the server\n\ts *Server,\n) Lined() {}\n\nfunc/* note */(s *Server) Noted() {}\n",
  );
  for method in ["Server.Glued", "Server.Lined", "Server.Noted"] {
    let show = ok(&r, &["show", ".", method]);
    assert!(show.contains(&format!("srv.{method} (method)")), "{show}");
  }
}

#[test]
fn a_call_through_an_import_is_no_call_of_the_package_s_own_method() {
  // `http.Get()` names `net/http`, outside the project, `chi.NewRouter()`
  // the `chi` of a versioned path, and `y.Unmarshal()` an alias: none is the
  // caller's package's.
  let r = Repo::new();
  r.write("go.mod", "module example.com/app\n\ngo 1.21\n");
  r.write(
    "app/app.go",
    "package app\n\nimport (\n\t\"net/http\"\n\t\"github.com/go-chi/chi/v5\"\n\ty \"gopkg.in/yaml.v3\"\n)\n\nfunc use() { http.Get(\"x\"); chi.NewRouter(); y.Unmarshal(); (http.DefaultClient).Head(); ( http.DefaultClient ).Do() }\n",
  );
  r.write(
    "app/local.go",
    "package app\n\ntype Local struct{}\n\nfunc (l *Local) Get(u string) {}\n\nfunc (l *Local) NewRouter() {}\n\nfunc (l *Local) Unmarshal() {}\n\nfunc (l *Local) Head() {}\n\nfunc (l *Local) Do() {}\n",
  );
  let callees = ok(&r, &["callees", "use", "."]);
  for name in ["Get", "NewRouter", "Unmarshal", "Head", "Do"] {
    assert!(callees.contains(name), "{name}: {callees}");
  }
  assert!(!callees.contains("Local"), "{callees}");
}

#[test]
fn a_call_on_an_outside_type_s_value_takes_the_package_s_one_method() {
  // A known limit, pinned: the graph does not know a receiver's type, so
  // `conn.Close()` on a `net.Conn` reads as the package's one `Close`, as a
  // guess (`Inferred`). Within one file it always did.
  let r = Repo::new();
  r.write("go.mod", "module example.com/app\n\ngo 1.21\n");
  r.write(
    "app/app.go",
    "package app\n\nimport \"net\"\n\nfunc use(conn net.Conn) { conn.Close() }\n",
  );
  r.write(
    "app/file.go",
    "package app\n\ntype File struct{}\n\nfunc (f *File) Close() {}\n",
  );
  let callees = ok(&r, &["callees", "use", "."]);
  assert!(
    callees.contains("app/file.go::app::File::Close  (Inferred)"),
    "{callees}"
  );
}
