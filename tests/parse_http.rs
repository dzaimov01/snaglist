//! The lines of the language that describe a service and a request to it.

use snaglist::ast::*;
use snaglist::parse;

const SERVE: &str = "serve `./api --port {port}`\n";

/// Parses one check written under a serve line.
fn one(body: &str) -> Check {
    let source = format!("{SERVE}check \"c\"\n{body}");
    let suite = parse(&source).unwrap_or_else(|e| panic!("should parse, got: {e}\n{source}"));
    assert_eq!(suite.checks.len(), 1, "expected exactly one check");
    suite.checks.into_iter().next().unwrap()
}

fn error(source: &str) -> ParseError {
    match parse(source) {
        Ok(_) => panic!("should have been rejected:\n{source}"),
        Err(e) => e,
    }
}

/// The error for one check written under a serve line.
fn error_in(body: &str) -> ParseError {
    error(&format!("{SERVE}check \"c\"\n{body}"))
}

fn var(name: &str) -> Template {
    Template(vec![Part::Var(name.to_string())])
}

fn text_expect(check: &Check, index: usize) -> (&Subject, &Matcher, bool) {
    match &check.expects[index].kind {
        ExpectKind::Text { subject, matcher } => (subject, matcher, check.expects[index].negated),
        other => panic!("expected a text expectation, got {other:?}"),
    }
}

// ---- serve

#[test]
fn a_serve_line_says_how_to_start_the_service() {
    let suite = parse(
        "suite \"shop\"\nserve `python3 {root}/app.py {port}`\n\ncheck \"up\"\n  request GET \"/health\"\n  expect status 200\n",
    )
    .unwrap();
    let serve = suite.serve.clone().expect("the suite has a serve line");
    assert_eq!(serve.line, 2);
    assert_eq!(
        serve.command,
        vec![
            Template::lit("python3"),
            Template(vec![
                Part::Var("root".to_string()),
                Part::Lit("/app.py".to_string())
            ]),
            var("port"),
        ]
    );
    assert_eq!(serve.ready_within_ms, None);
    // A check that makes a request carries the service it needs.
    assert_eq!(suite.checks[0].service, Some(serve));
}

#[test]
fn a_serve_line_can_allow_a_slow_start() {
    let suite = parse(
        "serve `java -jar app.jar` ready within 45 s\ncheck \"up\"\n request GET \"/\"\n expect status 200\n",
    )
    .unwrap();
    assert_eq!(suite.serve.unwrap().ready_within_ms, Some(45_000));
}

#[test]
fn a_check_that_runs_a_command_does_not_get_the_service() {
    let suite = parse(&format!(
        "{SERVE}check \"cli\"\n run `echo hi`\n expect exit 0\n"
    ))
    .unwrap();
    assert_eq!(suite.checks[0].service, None);
    assert_eq!(suite.checks[0].request, None);
}

#[test]
fn the_serve_line_goes_before_the_first_check() {
    let e = error("check \"a\"\n run `true`\n expect exit 0\nserve `./api`\n");
    assert_eq!(e.line, 4);
    assert!(
        e.message.contains("before the first check"),
        "{}",
        e.message
    );
}

#[test]
fn a_second_serve_line_is_rejected() {
    let e =
        error("serve `./a`\nserve `./b`\ncheck \"a\"\n request GET \"/\"\n expect status 200\n");
    assert_eq!(e.line, 2);
    assert!(e.message.contains("one serve line"), "{}", e.message);
}

#[test]
fn a_serve_line_only_knows_root_work_and_port() {
    let e = error("serve `./api {name}`\ncheck \"a\"\n request GET \"/\"\n expect status 200\n");
    assert_eq!(e.line, 1);
    assert!(e.message.contains("{name}"), "{}", e.message);
    assert!(e.message.contains("{port}"), "{}", e.message);
}

#[test]
fn port_only_has_a_value_on_the_serve_line() {
    let e = error_in(" request GET \"/x\"\n header \"X-Port\" = \"{port}\"\n expect status 200\n");
    assert_eq!(e.line, 4);
    assert!(e.message.contains("serve line"), "{}", e.message);

    let e = error_in(" given port: int 1..2\n request GET \"/x\"\n expect status 200\n");
    assert!(e.message.contains("built in"), "{}", e.message);
}

// ---- request

#[test]
fn a_request_has_a_method_and_a_path() {
    let check = one("  request GET \"/quote?price=2500&percent=20\"\n  expect status 200\n");
    let request = check.request.expect("the check has a request");
    assert_eq!(request.line, 3);
    assert_eq!(request.method, "GET");
    assert_eq!(request.path, Template::lit("/quote?price=2500&percent=20"));
    assert!(request.headers.is_empty());
    assert_eq!(request.body, None);
    assert!(check.run.is_empty());
}

#[test]
fn placeholders_in_a_path_are_kept_apart_from_its_text() {
    let check = one(
        "  given code: text 1..8\n  request GET \"/vouchers/{code}/balance\"\n  expect status 200\n",
    );
    assert_eq!(
        check.request.unwrap().path,
        Template(vec![
            Part::Lit("/vouchers/".to_string()),
            Part::Var("code".to_string()),
            Part::Lit("/balance".to_string()),
        ])
    );
}

#[test]
fn every_common_method_is_known_in_either_case() {
    for method in ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] {
        let check = one(&format!("  request {method} \"/x\"\n  expect status 200\n"));
        assert_eq!(check.request.unwrap().method, method);
    }
    let check = one("  request post \"/x\"\n  expect status 200\n");
    assert_eq!(check.request.unwrap().method, "POST");
}

#[test]
fn an_unknown_method_is_rejected() {
    let e = error_in("  request FETCH \"/x\"\n  expect status 200\n");
    assert_eq!((e.line, e.col), (3, 11));
    assert!(e.message.contains("FETCH"), "{}", e.message);
    assert!(e.message.contains("GET"), "{}", e.message);
}

#[test]
fn headers_and_a_json_body_are_read() {
    let check = one(concat!(
        "  given price: int 0..10\n",
        "  given name: text\n",
        "  secret KEY\n",
        "  request POST \"/quote\"\n",
        "  header \"X-Shop-Key\" = \"{KEY}\"\n",
        "  header \"Accept\" = \"application/json\"\n",
        "  json price = {price}, note = \"for {name}\", gift = true, code = null, rate = 2.5, \"user-id\" = -3\n",
        "  expect status 200\n",
    ));
    let request = check.request.unwrap();
    assert_eq!(
        request.headers,
        vec![
            ("X-Shop-Key".to_string(), var("KEY")),
            ("Accept".to_string(), Template::lit("application/json")),
        ]
    );
    assert_eq!(
        request.body,
        Some(Body::Json(vec![
            ("price".to_string(), Field::Given("price".to_string())),
            (
                "note".to_string(),
                Field::Text(Template(vec![
                    Part::Lit("for ".to_string()),
                    Part::Var("name".to_string())
                ]))
            ),
            ("gift".to_string(), Field::Bool(true)),
            ("code".to_string(), Field::Null),
            ("rate".to_string(), Field::Number("2.5".to_string())),
            ("user-id".to_string(), Field::Number("-3".to_string())),
        ]))
    );
}

#[test]
fn a_raw_body_is_read() {
    let check = one(
        "  given x: text\n  request PUT \"/notes/1\"\n  body \"hello {x}\"\n  expect status 200\n",
    );
    assert_eq!(
        check.request.unwrap().body,
        Some(Body::Text(Template(vec![
            Part::Lit("hello ".to_string()),
            Part::Var("x".to_string())
        ])))
    );
}

#[test]
fn request_lines_can_come_in_any_order() {
    let check =
        one("  expect status 200\n  header \"Accept\" = \"text/plain\"\n  request GET \"/x\"\n");
    let request = check.request.unwrap();
    assert_eq!(request.line, 5);
    assert_eq!(request.headers.len(), 1);
}

// ---- what can be expected of an answer

#[test]
fn status_can_be_a_code_or_a_class_and_can_be_negated() {
    let check = one(concat!(
        "  request GET \"/x\"\n",
        "  expect status 201\n",
        "  expect status not 500\n",
        "  expect status 2xx\n",
        "  expect status not 5xx\n",
    ));
    let kinds: Vec<(&ExpectKind, bool)> =
        check.expects.iter().map(|e| (&e.kind, e.negated)).collect();
    assert_eq!(
        kinds,
        vec![
            (&ExpectKind::Status(StatusIs::Code(201)), false),
            (&ExpectKind::Status(StatusIs::Code(500)), true),
            (&ExpectKind::Status(StatusIs::Class(2)), false),
            (&ExpectKind::Status(StatusIs::Class(5)), true),
        ]
    );
}

#[test]
fn a_status_that_cannot_exist_is_rejected() {
    let e = error_in("  request GET \"/x\"\n  expect status 99\n");
    assert_eq!((e.line, e.col), (4, 17));
    assert!(e.message.contains("100"), "{}", e.message);

    let e = error_in("  request GET \"/x\"\n  expect status 7xx\n");
    assert!(e.message.contains("1xx"), "{}", e.message);
}

#[test]
fn body_and_header_take_the_text_matchers() {
    let check = one(concat!(
        "  request GET \"/x\"\n",
        "  repeat 3\n",
        "  expect body contains \"total\"\n",
        "  expect body is not empty\n",
        "  expect body is stable\n",
        "  expect body matches /^\\{/\n",
        "  expect header \"Content-Type\" contains \"json\"\n",
        "  expect header \"X-Debug\" not exists\n",
        "  expect body is same as `./ref`\n",
    ));
    assert_eq!(
        text_expect(&check, 0),
        (
            &Subject::Body,
            &Matcher::Contains(Template::lit("total")),
            false
        )
    );
    assert_eq!(
        text_expect(&check, 1),
        (&Subject::Body, &Matcher::Empty, true)
    );
    assert_eq!(
        text_expect(&check, 2),
        (&Subject::Body, &Matcher::Stable, false)
    );
    assert_eq!(
        text_expect(&check, 3),
        (&Subject::Body, &Matcher::Matches("^\\{".to_string()), false)
    );
    assert_eq!(
        text_expect(&check, 4),
        (
            &Subject::Header("Content-Type".to_string()),
            &Matcher::Contains(Template::lit("json")),
            false
        )
    );
    assert_eq!(
        text_expect(&check, 5),
        (
            &Subject::Header("X-Debug".to_string()),
            &Matcher::Exists,
            true
        )
    );
    assert_eq!(
        text_expect(&check, 6),
        (
            &Subject::Body,
            &Matcher::SameAs(vec![Template::lit("./ref")]),
            false
        )
    );
}

#[test]
fn a_json_value_can_be_compared_with_a_generated_input() {
    let check = one(concat!(
        "  given price: int 0..10\n",
        "  given name: text\n",
        "  request GET \"/x\"\n",
        "  expect body json \"price\" is {price}\n",
        "  expect body json \"name\" is \"{name}\"\n",
        "  expect body json \"total\" is not 0\n",
    ));
    assert_eq!(
        text_expect(&check, 0),
        (
            &Subject::Body,
            &Matcher::Json {
                path: "price".to_string(),
                value: JsonLit::Given("price".to_string())
            },
            false
        )
    );
    assert_eq!(
        text_expect(&check, 1),
        (
            &Subject::Body,
            &Matcher::Json {
                path: "name".to_string(),
                value: JsonLit::Str(var("name"))
            },
            false
        )
    );
    assert_eq!(
        text_expect(&check, 2),
        (
            &Subject::Body,
            &Matcher::Json {
                path: "total".to_string(),
                value: JsonLit::Num(0.0)
            },
            true
        )
    );
}

#[test]
fn a_json_value_takes_the_other_matchers_too() {
    let check = one(concat!(
        "  request GET \"/x\"\n",
        "  expect body json \"total\" is same as `./ref 1 2`\n",
        "  expect body json \"id\" exists\n",
        "  expect body json \"debug\" not exists\n",
        "  expect body json \"note\" contains \"gift\"\n",
        "  expect body json \"code\" matches /^[A-Z]+$/\n",
    ));
    let at = |path: &str, then: Matcher| Matcher::JsonAt {
        path: path.to_string(),
        then: Box::new(then),
    };
    assert_eq!(
        text_expect(&check, 0),
        (
            &Subject::Body,
            &at(
                "total",
                Matcher::SameAs(vec![
                    Template::lit("./ref"),
                    Template::lit("1"),
                    Template::lit("2")
                ])
            ),
            false
        )
    );
    assert_eq!(
        text_expect(&check, 1),
        (&Subject::Body, &at("id", Matcher::Exists), false)
    );
    assert_eq!(
        text_expect(&check, 2),
        (&Subject::Body, &at("debug", Matcher::Exists), true)
    );
    assert_eq!(
        text_expect(&check, 3),
        (
            &Subject::Body,
            &at("note", Matcher::Contains(Template::lit("gift"))),
            false
        )
    );
    assert_eq!(
        text_expect(&check, 4),
        (
            &Subject::Body,
            &at("code", Matcher::Matches("^[A-Z]+$".to_string())),
            false
        )
    );
}

#[test]
fn a_json_value_in_a_programs_output_takes_the_other_matchers_too() {
    let suite = parse("check \"c\"\n run `./app`\n expect stdout json \"id\" exists\n").unwrap();
    assert_eq!(
        text_expect(&suite.checks[0], 0),
        (
            &Subject::Stdout,
            &Matcher::JsonAt {
                path: "id".to_string(),
                then: Box::new(Matcher::Exists)
            },
            false
        )
    );
}

#[test]
fn the_other_lines_of_a_check_still_apply() {
    let check = one(concat!(
        "  secret API_KEY\n",
        "  env MODE = \"test\"\n",
        "  pass env LANG\n",
        "  in project\n",
        "  timeout 3 s\n",
        "  given junk: hostile text\n",
        "  request GET \"/q?x={junk}\"\n",
        "  expect no crash\n",
        "  budget time p95 under 200 ms\n",
        "  budget memory under 64 MB\n",
    ));
    assert_eq!(check.secrets, vec!["API_KEY".to_string()]);
    assert_eq!(check.env.len(), 1);
    assert!(check.in_project);
    assert_eq!(check.timeout_ms, Some(3000));
    assert_eq!(check.budgets.len(), 2);
    assert_eq!(check.expects[0].kind, ExpectKind::NoCrash);
}

// ---- mistakes

#[test]
fn a_request_needs_a_serve_line() {
    let e = error("check \"c\"\n request GET \"/x\"\n expect status 200\n");
    assert_eq!((e.line, e.col), (2, 2));
    assert!(e.message.contains("serve"), "{}", e.message);
}

#[test]
fn a_request_goes_to_a_path_on_the_service_and_nowhere_else() {
    let e = error_in("  request GET \"http://example.com/x\"\n  expect status 200\n");
    assert_eq!((e.line, e.col), (3, 15));
    assert!(e.message.contains("starts with /"), "{}", e.message);

    let e = error_in("  request GET \"x\"\n  expect status 200\n");
    assert!(e.message.contains("starts with /"), "{}", e.message);

    let e = error_in("  given p: text\n  request GET \"{p}\"\n  expect status 200\n");
    assert!(e.message.contains("starts with /"), "{}", e.message);
}

#[test]
fn a_path_cannot_hold_a_space_or_a_line_break() {
    let e = error_in("  request GET \"/a b\"\n  expect status 200\n");
    assert!(e.message.contains("%20"), "{}", e.message);
    let e = error_in("  request GET \"/a\\nb\"\n  expect status 200\n");
    assert!(e.message.contains("line break"), "{}", e.message);
}

#[test]
fn a_check_runs_a_command_or_makes_a_request_not_both() {
    let e = error_in("  run `./app`\n  request GET \"/x\"\n  expect status 200\n");
    assert_eq!(e.line, 4);
    assert!(e.message.contains("run"), "{}", e.message);

    let e = error_in("  request GET \"/x\"\n  run `./app`\n  expect status 200\n");
    assert_eq!(e.line, 4);
    assert!(e.message.contains("request"), "{}", e.message);
}

#[test]
fn a_second_request_line_is_rejected() {
    let e = error_in("  request GET \"/x\"\n  request GET \"/y\"\n  expect status 200\n");
    assert_eq!(e.line, 4);
    assert!(e.message.contains("one request"), "{}", e.message);
}

#[test]
fn a_check_with_neither_run_nor_request_is_rejected() {
    let e = error_in("  expect status 200\n");
    assert!(e.message.contains("run"), "{}", e.message);
    assert!(e.message.contains("request"), "{}", e.message);
}

#[test]
fn lines_about_a_program_do_not_fit_a_request() {
    for (line, word) in [
        ("stdin \"x\"", "stdin"),
        ("expect exit 0", "exit"),
        ("expect stdout contains \"x\"", "stdout"),
        ("expect stderr is empty", "stderr"),
        ("expect output contains \"x\"", "output"),
        ("expect file \"out.txt\" exists", "file"),
    ] {
        let e = error_in(&format!(
            "  request GET \"/x\"\n  {line}\n  expect status 200\n"
        ));
        assert_eq!(e.line, 4, "{line}");
        assert!(e.message.contains(word), "{line}: {}", e.message);
        assert!(e.message.contains("request"), "{line}: {}", e.message);
    }
}

#[test]
fn lines_about_a_request_do_not_fit_a_program() {
    for (line, word) in [
        ("header \"Accept\" = \"x\"", "header"),
        ("json a = 1", "json"),
        ("body \"x\"", "body"),
        ("expect status 200", "status"),
        ("expect body contains \"x\"", "body"),
        ("expect header \"X\" exists", "header"),
    ] {
        let e = error(&format!(
            "check \"c\"\n  run `./app`\n  {line}\n  expect exit 0\n"
        ));
        assert_eq!(e.line, 3, "{line}");
        assert!(e.message.contains(word), "{line}: {}", e.message);
        assert!(e.message.contains("request"), "{line}: {}", e.message);
    }
}

#[test]
fn a_request_has_at_most_one_body() {
    let e = error_in("  request POST \"/x\"\n  json a = 1\n  body \"x\"\n  expect status 200\n");
    assert_eq!(e.line, 5);
    assert!(e.message.contains("one body"), "{}", e.message);
}

#[test]
fn a_json_line_names_each_field_once() {
    let e = error_in("  request POST \"/x\"\n  json a = 1, a = 2\n  expect status 200\n");
    assert_eq!((e.line, e.col), (4, 15));
    assert!(e.message.contains("\"a\""), "{}", e.message);
}

#[test]
fn a_header_snaglist_sets_itself_is_rejected() {
    for name in [
        "Content-Length",
        "content-length",
        "Transfer-Encoding",
        "Connection",
    ] {
        let e = error_in(&format!(
            "  request GET \"/x\"\n  header \"{name}\" = \"1\"\n  expect status 200\n"
        ));
        assert_eq!((e.line, e.col), (4, 10), "{name}");
        assert!(e.message.contains("sets"), "{name}: {}", e.message);
    }
}

#[test]
fn a_header_cannot_break_out_of_its_line() {
    let e = error_in(
        "  request GET \"/x\"\n  header \"X-A\" = \"a\\r\\nX-B: b\"\n  expect status 200\n",
    );
    assert_eq!(e.line, 4);
    assert!(e.message.contains("line break"), "{}", e.message);

    let e = error_in("  request GET \"/x\"\n  header \"X A\" = \"a\"\n  expect status 200\n");
    assert!(e.message.contains("name"), "{}", e.message);
}

#[test]
fn exists_applies_to_a_file_a_header_or_a_json_value() {
    let e = error_in("  request GET \"/x\"\n  expect body exists\n");
    assert_eq!(e.line, 4);
    assert!(e.message.contains("exists"), "{}", e.message);
}

#[test]
fn an_undefined_placeholder_in_a_json_line_is_rejected() {
    let e = error_in("  request POST \"/x\"\n  json price = {price}\n  expect status 200\n");
    assert_eq!((e.line, e.col), (4, 16));
    assert!(e.message.contains("{price}"), "{}", e.message);
}

#[test]
fn a_misspelt_request_line_gets_a_suggestion() {
    let e = error_in("  reqest GET \"/x\"\n  expect status 200\n");
    assert!(
        e.message.contains("did you mean \"request\""),
        "{}",
        e.message
    );
}
