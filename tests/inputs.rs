use snaglist::ast::GivenKind;
use snaglist::inputs::{Rng, fresh_seed, generate, hostile_texts, seed_for};

#[test]
fn between_stays_inside_its_bounds() {
    let mut rng = Rng::new(1);
    for _ in 0..2000 {
        let n = rng.between(-3, 4);
        assert!((-3..=4).contains(&n), "{n}");
    }
    assert_eq!(rng.between(9, 9), 9);
}

#[test]
fn between_reaches_both_ends() {
    let mut rng = Rng::new(2);
    let seen: Vec<i64> = (0..500).map(|_| rng.between(0, 3)).collect();
    for wanted in 0..=3 {
        assert!(seen.contains(&wanted), "never produced {wanted}");
    }
}

#[test]
fn between_copes_with_the_widest_possible_range() {
    let mut rng = Rng::new(3);
    let values: Vec<i64> = (0..200).map(|_| rng.between(i64::MIN, i64::MAX)).collect();
    assert!(values.iter().any(|v| *v < 0));
    assert!(values.iter().any(|v| *v > 0));
}

#[test]
fn the_same_seed_gives_the_same_numbers() {
    let mut a = Rng::new(42);
    let mut b = Rng::new(42);
    let mut c = Rng::new(43);
    let from_a: Vec<u64> = (0..20).map(|_| a.next_u64()).collect();
    let from_b: Vec<u64> = (0..20).map(|_| b.next_u64()).collect();
    let from_c: Vec<u64> = (0..20).map(|_| c.next_u64()).collect();
    assert_eq!(from_a, from_b);
    assert_ne!(from_a, from_c);
}

#[test]
fn fresh_seeds_differ() {
    assert_ne!(fresh_seed(), fresh_seed());
}

#[test]
fn each_check_gets_its_own_seed() {
    assert_eq!(seed_for(5, "adds"), seed_for(5, "adds"));
    assert_ne!(seed_for(5, "adds"), seed_for(5, "subtracts"));
    assert_ne!(seed_for(5, "adds"), seed_for(6, "adds"));
}

#[test]
fn numbers_start_at_the_edges_of_their_range() {
    let kind = GivenKind::Int { min: -7, max: 1000 };
    let mut rng = Rng::new(1);
    assert_eq!(generate(&kind, 0, &mut rng), "-7");
    assert_eq!(generate(&kind, 1, &mut rng), "1000");
    for case in 2..200 {
        let n: i64 = generate(&kind, case, &mut rng).parse().unwrap();
        assert!((-7..=1000).contains(&n), "{n}");
    }
}

#[test]
fn text_is_printable_and_inside_its_length_range() {
    let kind = GivenKind::Text {
        min_len: 2,
        max_len: 9,
    };
    let mut rng = Rng::new(1);
    assert_eq!(generate(&kind, 0, &mut rng).len(), 2);
    assert_eq!(generate(&kind, 1, &mut rng).len(), 9);
    for case in 2..300 {
        let text = generate(&kind, case, &mut rng);
        assert!((2..=9).contains(&text.len()), "{text:?}");
        assert!(text.bytes().all(|b| (0x20..=0x7e).contains(&b)), "{text:?}");
    }
}

#[test]
fn one_of_only_gives_the_listed_choices_and_gives_them_all() {
    let kind = GivenKind::OneOf(vec![
        "add".to_string(),
        "sub".to_string(),
        "mul".to_string(),
    ]);
    let mut rng = Rng::new(1);
    let seen: Vec<String> = (0..100)
        .map(|case| generate(&kind, case, &mut rng))
        .collect();
    for choice in ["add", "sub", "mul"] {
        assert!(seen.iter().any(|s| s == choice), "never produced {choice}");
    }
    assert!(
        seen.iter()
            .all(|s| ["add", "sub", "mul"].contains(&s.as_str()))
    );
}

#[test]
fn the_hostile_pack_covers_the_usual_attacks() {
    let pack = hostile_texts();
    assert!(pack.len() >= 20, "only {} entries", pack.len());
    assert!(pack.iter().any(|t| t.is_empty()), "no empty input");
    assert!(pack.iter().any(|t| t.contains("../")), "no path traversal");
    assert!(
        pack.iter().any(|t| t.contains("$(")),
        "no command substitution"
    );
    assert!(pack.iter().any(|t| t.contains("' OR ")), "no SQL injection");
    assert!(
        pack.iter().any(|t| t.contains("<script")),
        "no script injection"
    );
    assert!(
        pack.iter().any(|t| t.starts_with('-')),
        "no option injection"
    );
    assert!(
        pack.iter().any(|t| t.contains('\n')),
        "no embedded line break"
    );
    assert!(pack.iter().any(|t| t.len() >= 10_000), "no very long input");
    assert!(pack.iter().any(|t| !t.is_ascii()), "no non-ASCII input");
}

#[test]
fn hostile_texts_can_all_be_passed_as_an_argument() {
    // An argument can't contain a NUL byte; the program would never start.
    assert!(hostile_texts().iter().all(|t| !t.contains('\0')));
}

#[test]
fn hostile_text_walks_through_the_pack_in_order() {
    let pack = hostile_texts();
    let mut rng = Rng::new(1);
    assert_eq!(generate(&GivenKind::HostileText, 0, &mut rng), pack[0]);
    assert_eq!(generate(&GivenKind::HostileText, 3, &mut rng), pack[3]);
    assert_eq!(
        generate(&GivenKind::HostileText, pack.len(), &mut rng),
        pack[0]
    );
}
