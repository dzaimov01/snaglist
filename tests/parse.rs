use snaglist::ast::*;
use snaglist::parse;

fn one(source: &str) -> Check {
    let suite = parse(source).unwrap_or_else(|e| panic!("should parse, got: {e}"));
    assert_eq!(suite.checks.len(), 1, "expected exactly one check");
    suite.checks.into_iter().next().unwrap()
}

fn error(source: &str) -> ParseError {
    match parse(source) {
        Ok(_) => panic!("should have been rejected:\n{source}"),
        Err(e) => e,
    }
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

#[test]
fn minimal_check_has_name_command_and_exit_expectation() {
    let check = one("check \"adds\"\n  run `./calc add 2 3`\n  expect exit 0\n");
    assert_eq!(check.name, "adds");
    assert_eq!(check.line, 1);
    assert_eq!(
        check.run,
        vec![
            Template::lit("./calc"),
            Template::lit("add"),
            Template::lit("2"),
            Template::lit("3")
        ]
    );
    assert_eq!(check.expects.len(), 1);
    assert_eq!(check.expects[0].kind, ExpectKind::Exit(0));
    assert!(!check.expects[0].negated);
    assert_eq!(check.expects[0].line, 3);
    assert_eq!(check.repeat, 1);
}

#[test]
fn quoted_command_words_keep_their_spaces() {
    let check = one("check \"q\"\n run `sh -c \"echo a  b\" 'c d'`\n expect exit 0\n");
    assert_eq!(
        check.run,
        vec![
            Template::lit("sh"),
            Template::lit("-c"),
            Template::lit("echo a  b"),
            Template::lit("c d")
        ]
    );
}

#[test]
fn placeholders_in_a_command_become_variables() {
    let check = one("check \"p\"\n given n: int 1..9\n run `./calc --n={n} {n}`\n expect exit 0\n");
    assert_eq!(
        check.run[1],
        Template(vec![
            Part::Lit("--n=".to_string()),
            Part::Var("n".to_string())
        ])
    );
    assert_eq!(check.run[2], var("n"));
}

#[test]
fn doubled_braces_are_literal_braces() {
    let check = one("check \"b\"\n run `echo`\n expect stdout is \"{{x}}\"\n");
    let (_, matcher, _) = text_expect(&check, 0);
    assert_eq!(matcher, &Matcher::Is(Template::lit("{x}")));
}

#[test]
fn givens_cover_numbers_text_hostile_text_and_choices() {
    let check = one(concat!(
        "check \"g\"\n",
        " given a: int -5..5\n",
        " given t: text 3..10\n",
        " given u: text\n",
        " given h: hostile text\n",
        " given m: one of \"add\", \"sub\"\n",
        " cases 40\n",
        " run `./calc {m} {a} {t} {u} {h}`\n",
        " expect no crash\n",
    ));
    let kinds: Vec<&GivenKind> = check.givens.iter().map(|g| &g.kind).collect();
    assert_eq!(kinds[0], &GivenKind::Int { min: -5, max: 5 });
    assert_eq!(
        kinds[1],
        &GivenKind::Text {
            min_len: 3,
            max_len: 10
        }
    );
    assert_eq!(
        kinds[2],
        &GivenKind::Text {
            min_len: 0,
            max_len: 40
        }
    );
    assert_eq!(kinds[3], &GivenKind::HostileText);
    assert_eq!(
        kinds[4],
        &GivenKind::OneOf(vec!["add".to_string(), "sub".to_string()])
    );
    assert_eq!(check.givens[0].name, "a");
    assert_eq!(check.cases, Some(40));
    assert_eq!(check.expects[0].kind, ExpectKind::NoCrash);
}

#[test]
fn text_expectations_cover_every_matcher() {
    let check = one(concat!(
        "check \"m\"\n",
        " repeat 3\n",
        " run `./app`\n",
        " expect stdout is \"5\"\n",
        " expect stderr is empty\n",
        " expect output contains \"ok\"\n",
        " expect stdout not contains \"Traceback\"\n",
        " expect stdout matches /^\\d+\\/\\d+$/\n",
        " expect stdout is same as `python3 ref.py 'x y'`\n",
        " expect stdout is stable\n",
        " expect stdout json \"items[0].id\" is 7\n",
        " expect stdout json \"name\" is \"ada\"\n",
        " expect stdout json \"ok\" is true\n",
        " expect file \"out.txt\" exists\n",
        " expect file \"out.txt\" contains \"done\"\n",
    ));
    assert_eq!(check.repeat, 3);
    assert_eq!(
        text_expect(&check, 0),
        (&Subject::Stdout, &Matcher::Is(Template::lit("5")), false)
    );
    assert_eq!(
        text_expect(&check, 1),
        (&Subject::Stderr, &Matcher::Empty, false)
    );
    assert_eq!(
        text_expect(&check, 2),
        (
            &Subject::Output,
            &Matcher::Contains(Template::lit("ok")),
            false
        )
    );
    assert_eq!(
        text_expect(&check, 3),
        (
            &Subject::Stdout,
            &Matcher::Contains(Template::lit("Traceback")),
            true
        )
    );
    assert_eq!(
        text_expect(&check, 4).1,
        &Matcher::Matches("^\\d+/\\d+$".to_string())
    );
    assert_eq!(
        text_expect(&check, 5).1,
        &Matcher::SameAs(vec![
            Template::lit("python3"),
            Template::lit("ref.py"),
            Template::lit("x y")
        ])
    );
    assert_eq!(text_expect(&check, 6).1, &Matcher::Stable);
    assert_eq!(
        text_expect(&check, 7).1,
        &Matcher::Json {
            path: "items[0].id".to_string(),
            value: JsonLit::Num(7.0)
        }
    );
    assert_eq!(
        text_expect(&check, 8).1,
        &Matcher::Json {
            path: "name".to_string(),
            value: JsonLit::Str(Template::lit("ada"))
        }
    );
    assert_eq!(
        text_expect(&check, 9).1,
        &Matcher::Json {
            path: "ok".to_string(),
            value: JsonLit::Bool(true)
        }
    );
    assert_eq!(
        text_expect(&check, 10),
        (
            &Subject::File(Template::lit("out.txt")),
            &Matcher::Exists,
            false
        )
    );
    assert_eq!(
        text_expect(&check, 11).1,
        &Matcher::Contains(Template::lit("done"))
    );
}

#[test]
fn exit_expectation_can_be_negated() {
    let check = one("check \"e\"\n run `false`\n expect exit not 0\n");
    assert_eq!(check.expects[0].kind, ExpectKind::Exit(0));
    assert!(check.expects[0].negated);
}

#[test]
fn is_not_reads_naturally_and_negates() {
    let check = one(concat!(
        "check \"n\"\n",
        " run `./app`\n",
        " expect stdout is not \"x\"\n",
        " expect stdout is not empty\n",
        " expect stdout json \"name\" is not \"bob\"\n",
    ));
    assert_eq!(
        text_expect(&check, 0),
        (&Subject::Stdout, &Matcher::Is(Template::lit("x")), true)
    );
    assert_eq!(
        text_expect(&check, 1),
        (&Subject::Stdout, &Matcher::Empty, true)
    );
    assert_eq!(
        text_expect(&check, 2),
        (
            &Subject::Stdout,
            &Matcher::Json {
                path: "name".to_string(),
                value: JsonLit::Str(Template::lit("bob"))
            },
            true
        )
    );
}

#[test]
fn saying_not_twice_is_rejected() {
    let e = error("check \"x\"\n run `./a`\n expect stdout not is not \"x\"\n");
    assert_eq!(e.line, 3);
    assert!(e.message.contains("only once"), "{}", e.message);
}

#[test]
fn budgets_carry_their_statistic_and_units() {
    let check = one(concat!(
        "check \"b\"\n",
        " run `./app`\n",
        " budget time under 200 ms\n",
        " budget time p95 under 1.5 s\n",
        " budget time median under 20 ms\n",
        " budget memory under 150 MB\n",
        " budget memory under 512 KB\n",
    ));
    let kinds: Vec<&BudgetKind> = check.budgets.iter().map(|b| &b.kind).collect();
    assert_eq!(
        kinds[0],
        &BudgetKind::Time {
            stat: Stat::Max,
            under_ms: 200.0
        }
    );
    assert_eq!(
        kinds[1],
        &BudgetKind::Time {
            stat: Stat::P95,
            under_ms: 1500.0
        }
    );
    assert_eq!(
        kinds[2],
        &BudgetKind::Time {
            stat: Stat::Median,
            under_ms: 20.0
        }
    );
    assert_eq!(
        kinds[3],
        &BudgetKind::Memory {
            under_bytes: 150 * 1024 * 1024
        }
    );
    assert_eq!(
        kinds[4],
        &BudgetKind::Memory {
            under_bytes: 512 * 1024
        }
    );
    assert_eq!(check.budgets[1].line, 4);
}

#[test]
fn settings_lines_are_recorded() {
    let check = one(concat!(
        "check \"s\"\n",
        " secret API_KEY\n",
        " env MODE = \"fast {API_KEY}\"\n",
        " pass env LANG\n",
        " in project\n",
        " stdin \"line one\\nline two\\n\"\n",
        " timeout 5 s\n",
        " repeat 50\n",
        " run `./app`\n",
        " expect exit 0\n",
    ));
    assert_eq!(check.secrets, vec!["API_KEY".to_string()]);
    assert_eq!(
        check.env,
        vec![(
            "MODE".to_string(),
            Template(vec![
                Part::Lit("fast ".to_string()),
                Part::Var("API_KEY".to_string())
            ])
        )]
    );
    assert_eq!(check.pass_env, vec!["LANG".to_string()]);
    assert!(check.in_project);
    assert_eq!(check.stdin, Some(Template::lit("line one\nline two\n")));
    assert_eq!(check.timeout_ms, Some(5000));
    assert_eq!(check.repeat, 50);
}

#[test]
fn suite_name_and_sealed_files_are_read() {
    let suite = parse(concat!(
        "suite \"calculator\"\n",
        "seal \"tools/ref.py\"\n",
        "\n",
        "check \"a\"\n run `./a`\n expect exit 0\n",
        "check \"b\"\n run `./b`\n expect exit 0\n",
    ))
    .unwrap();
    assert_eq!(suite.name.as_deref(), Some("calculator"));
    assert_eq!(suite.sealed_files, vec!["tools/ref.py".to_string()]);
    assert_eq!(suite.checks.len(), 2);
    // suite, seal, blank, then check "a" on line 4 with two lines under it.
    assert_eq!(suite.checks[0].line, 4);
    assert_eq!(suite.checks[1].line, 7);
}

#[test]
fn comments_and_blank_lines_are_ignored_but_hash_in_text_is_kept() {
    let check = one(concat!(
        "# a comment\n",
        "\n",
        "check \"c\"   # trailing comment\n",
        "  run `./app`\n",
        "  expect stdout contains \"#1\"  # another\n",
    ));
    assert_eq!(
        text_expect(&check, 0).1,
        &Matcher::Contains(Template::lit("#1"))
    );
}

#[test]
fn the_built_in_placeholders_root_and_work_are_allowed() {
    let check = one("check \"r\"\n run `python3 {root}/app.py {work}/out`\n expect exit 0\n");
    assert_eq!(check.run.len(), 3);
}

// ---- rejections ----

#[test]
fn unknown_line_is_rejected_with_its_position_and_a_suggestion() {
    let e = error("check \"x\"\n run `./a`\n expcet exit 0\n");
    assert_eq!(e.line, 3);
    assert_eq!(e.col, 2);
    assert!(e.message.contains("expcet"), "{}", e.message);
    assert!(
        e.message.contains("did you mean \"expect\""),
        "{}",
        e.message
    );
}

#[test]
fn check_without_a_run_line_is_rejected() {
    let e = error("check \"x\"\n expect exit 0\n");
    assert_eq!(e.line, 1);
    assert!(e.message.contains("no run line"), "{}", e.message);
}

#[test]
fn check_that_expects_nothing_is_rejected() {
    let e = error("check \"x\"\n run `./a`\n");
    assert_eq!(e.line, 1);
    assert!(e.message.contains("checks nothing"), "{}", e.message);
}

#[test]
fn unknown_placeholder_is_rejected() {
    let e = error("check \"x\"\n run `./a {nope}`\n expect exit 0\n");
    assert_eq!(e.line, 2);
    assert!(e.message.contains("{nope}"), "{}", e.message);
}

#[test]
fn cases_without_a_given_is_rejected() {
    let e = error("check \"x\"\n cases 10\n run `./a`\n expect exit 0\n");
    assert_eq!(e.line, 2);
    assert!(e.message.contains("given"), "{}", e.message);
}

#[test]
fn duplicate_check_names_are_rejected() {
    let e =
        error("check \"x\"\n run `./a`\n expect exit 0\ncheck \"x\"\n run `./a`\n expect exit 0\n");
    assert_eq!(e.line, 4);
    assert!(e.message.contains("already"), "{}", e.message);
}

#[test]
fn a_regex_that_does_not_compile_is_rejected() {
    let e = error("check \"x\"\n run `./a`\n expect stdout matches /(/\n");
    assert_eq!(e.line, 3);
    assert!(e.message.contains("regular expression"), "{}", e.message);
}

#[test]
fn a_check_line_outside_any_check_is_rejected() {
    let e = error("run `./a`\n");
    assert_eq!(e.line, 1);
    assert!(e.message.contains("inside a check"), "{}", e.message);
}

#[test]
fn an_unclosed_string_is_rejected() {
    let e = error("check \"x\n run `./a`\n expect exit 0\n");
    assert_eq!(e.line, 1);
    assert!(e.message.contains("never closed"), "{}", e.message);
}

#[test]
fn stable_needs_a_repeat() {
    let e = error("check \"x\"\n run `./a`\n expect stdout is stable\n");
    assert_eq!(e.line, 3);
    assert!(e.message.contains("repeat"), "{}", e.message);
}

#[test]
fn exists_only_applies_to_files() {
    let e = error("check \"x\"\n run `./a`\n expect stdout exists\n");
    assert_eq!(e.line, 3);
    assert!(e.message.contains("file"), "{}", e.message);
}

#[test]
fn a_backwards_number_range_is_rejected() {
    let e = error("check \"x\"\n given n: int 9..1\n run `./a {n}`\n expect exit 0\n");
    assert_eq!(e.line, 2);
    assert!(e.message.contains("9..1"), "{}", e.message);
}

#[test]
fn a_second_run_line_is_rejected() {
    let e = error("check \"x\"\n run `./a`\n run `./b`\n expect exit 0\n");
    assert_eq!(e.line, 3);
    assert!(e.message.contains("one run line"), "{}", e.message);
}

#[test]
fn an_empty_file_is_rejected() {
    let e = error("# nothing here\n");
    assert!(e.message.contains("no checks"), "{}", e.message);
}
