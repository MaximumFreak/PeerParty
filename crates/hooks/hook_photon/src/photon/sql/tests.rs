use super::eval::{MAX_LIKE, MAX_TEXT, like};
use super::lexer::{MAX_NESTING, MAX_TOKENS};
use super::*;

fn room<'a>(pairs: &'a [(&'a str, Value)]) -> impl Fn(&str) -> Option<Value> + 'a {
    move |n: &str| {
        pairs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(n))
            .map(|(_, v)| v.clone())
    }
}

#[test]
fn photons_documented_filters() {
    let r = [
        ("C0", Value::Int(400)),
        ("C1", Value::Str("Map2".into())),
        ("C2", Value::Byte(3)),
    ];
    let r = room(&r);
    for (f, want) in [
        ("C0 BETWEEN 345 AND 475", true),
        ("C1 = 'Map2'", true),
        ("C1 = \"Map2\"", true),
        ("C0 > 500 OR C1 = 'Map2'", true),
        ("C0 > 500 AND C1 = 'Map2'", false),
        ("NOT (C0 < 100)", true),
        ("C1 LIKE 'map%'", true),
        ("C1 NOT LIKE '%3'", true),
        ("C1 LIKE 'M_p2'", true),
        ("C2 IN (1, 2, 3)", true),
        ("C2 NOT IN (1, 2, 3)", false),
        ("C2 NOT IN (5, C5)", false),
        ("C2 IN (3, C5)", true),
        ("C2 NOT IN (3, C5)", false),
        ("C5 = 1", false),
        ("C5 IS NULL", true),
        ("C0 IS NOT NULL AND C0 % 2 = 0", true),
        ("ABS(C0 - 410) < 20", true),
        ("C0 <> 400", false),
        ("", true),
    ] {
        assert_eq!(Filter::parse(f).unwrap().matches(&r), want, "{f}");
    }
    assert!(Filter::parse("C0 = ").is_err());
    assert!(Filter::parse("C0 = 1 extra").is_err());
    assert!(Filter::parse("[C0 = 400").is_err());
    assert!(Filter::parse("`C0 = 400").is_err());
    assert!(Filter::parse("[] = 400").is_err());
    assert!(Filter::parse("[C0] = 400;").unwrap().matches(&r));

    // Semicolon-chained filters match earlier clauses before later fallbacks.
    let chained = Filter::parse("C0 = 500; C0 BETWEEN 350 AND 450 ORDER BY C0 = 400 DESC").unwrap();
    assert!(chained.matches(&r));
    assert!(chained.has_order());
    let exact = [("C0", Value::Int(500))];
    assert_eq!(chained.compare(&room(&exact), &r), Ordering::Less);
}

#[test]
fn order_by_sorts_rooms() {
    let f = Filter::parse("C0 > 0 ORDER BY ABS(C0 - 10), C1 DESC").unwrap();
    assert!(f.has_order());
    let a = [("C0", Value::Int(12)), ("C1", Value::Int(1))];
    let b = [("C0", Value::Int(9)), ("C1", Value::Int(1))];
    let c = [("C0", Value::Int(11)), ("C1", Value::Int(5))];
    assert_eq!(
        f.compare(&room(&b), &room(&a)),
        Ordering::Less,
        "closer to 10 first"
    );
    assert_eq!(
        f.compare(&room(&c), &room(&b)),
        Ordering::Less,
        "equal distance: C1 descending"
    );
    assert!(Filter::parse("ORDER BY C0").unwrap().matches(&room(&a)));
}

/// A filter comes from anyone who can connect; these used to end the game's process
/// (the parser and the evaluator call themselves) or its Photon thread (the sort).
#[test]
fn hostile_filters_are_refused_or_harmless() {
    // On a quarter of the stack the server's thread has, in a build whose frames are
    // several times a release build's: a limit set too high fails here, not in a game.
    std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(|| {
            for f in [
                format!("{}1{}", "(".repeat(5000), ")".repeat(5000)),
                format!("{} 1", "NOT ".repeat(20_000)),
                format!("{}1", "-".repeat(20_000)),
                format!("ABS({}1{})", "ABS(".repeat(5000), ")".repeat(5000)),
                format!("1{}", " OR 1".repeat(100_000)),
                "x".repeat(1 << 20),
            ] {
                assert!(
                    Filter::parse(&f).is_err(),
                    "{} bytes starting {:?}",
                    f.len(),
                    &f[..12]
                );
            }
            // The longest chain let through still evaluates, and drops, on this stack.
            let chain = format!("C0 = 1{}", " OR C0 = 2".repeat((MAX_TOKENS - 3) / 4));
            let r = [("C0", Value::Int(2))];
            assert!(Filter::parse(&chain).unwrap().matches(&room(&r)));
            let nest = format!(
                "{}C0 = 2{}",
                "(".repeat(MAX_NESTING - 1),
                ")".repeat(MAX_NESTING - 1)
            );
            assert!(Filter::parse(&nest).unwrap().matches(&room(&r)));
        })
        .unwrap()
        .join()
        .unwrap();
    // LIKE's cost is bounded: an oversized side just doesn't match.
    assert!(!like(
        &"a".repeat(200_000),
        &format!("%{}b", "a".repeat(100_000))
    ));
    assert!(like(&"a".repeat(MAX_LIKE), "a%a"));
}

#[test]
fn rooms_with_nan_properties_sort() {
    // As a float, and as text that arithmetic reads as a number.
    let vals = ["NaN", "1", "inf", "-inf", "nan", "0", "-0", "7", "x", ""];
    for by in ["ORDER BY C0", "ORDER BY C0 + 0", "ORDER BY C0 - C0 DESC"] {
        let f = Filter::parse(by).unwrap();
        for n in [16usize, 32, 64, 500] {
            let rooms: Vec<[(&str, Value); 1]> = (0..n)
                .map(|i| {
                    [(
                        "C0",
                        if i % 5 == 0 {
                            Value::Float(f32::NAN)
                        } else {
                            Value::Str(vals[(i * 7) % vals.len()].into())
                        },
                    )]
                })
                .collect();
            let mut order: Vec<usize> = (0..n).collect();
            order.sort_by(|a, b| f.compare(&room(&rooms[*a]), &room(&rooms[*b])));
            assert_eq!(order.len(), n);
        }
    }
    // Ordinary numbers compare as before: the two zeros are still equal.
    let r = [("C1", Value::Double(-0.0))];
    assert!(Filter::parse("C1 = 0").unwrap().matches(&room(&r)));
}

#[test]
fn like_wildcards() {
    assert!(like("abc", "a%"));
    assert!(like("abc", "%c"));
    assert!(like("abc", "%b%"));
    assert!(like("aXbXc", "a%b%c"));
    assert!(!like("abc", "a_"));
    assert!(like("ABC", "abc"));
    assert!(like("", "%"));
}

#[test]
fn sqlite_extensions_max_null_coalesce_is_bool_concat_scientific() {
    let r = [
        ("C0", Value::Int(10)),
        ("C1", Value::Str("Map".into())),
        ("C2", Value::Bool(true)),
        ("C3", Value::Bool(false)),
    ];
    let r = room(&r);
    for (f, want) in [
        // MAX with NULL returns NULL (SQLite scalar semantics).
        ("MAX(C0, C5) IS NULL", true),
        ("MAX(C0, 25) = 25", true),
        ("MIN(C0, C5) IS NULL", true),
        // COALESCE & IFNULL.
        ("COALESCE(C5, C6, 42) = 42", true),
        ("COALESCE(C0, 99) = 10", true),
        ("COALESCE(C5, C6) IS NULL", true),
        ("IFNULL(C5, 'fallback') = 'fallback'", true),
        ("IFNULL(C0, 99) = 10", true),
        // IS [NOT] TRUE / FALSE.
        ("C2 IS TRUE", true),
        ("C3 IS FALSE", true),
        ("C5 IS TRUE", false),
        ("C5 IS FALSE", false),
        ("C5 IS NOT TRUE", true),
        ("C5 IS NOT FALSE", true),
        ("C2 IS NOT FALSE", true),
        ("C3 IS NOT TRUE", true),
        // || string concatenation (NULL propagates).
        ("C1 || '_2' = 'Map_2'", true),
        ("C1 || C0 = 'Map10'", true),
        ("(C1 || C5) IS NULL", true),
        // Scientific notation numbers.
        ("1e3 = 1000", true),
        ("1.5e-2 = 0.015", true),
        ("2E+3 > 1999", true),
        (".5e2 = 50", true),
    ] {
        assert_eq!(Filter::parse(f).unwrap().matches(&r), want, "{f}");
    }
    assert!(Filter::parse("C0 IS MAYBE").is_err());
}

#[test]
fn concat_exceeding_max_text_returns_null() {
    let half = "a".repeat(MAX_TEXT / 2);
    let r = [("C0", Value::Str(half)), ("C1", Value::Str("b".into()))];
    let r = room(&r);
    assert!(Filter::parse("(C0 || C0) IS NOT NULL").unwrap().matches(&r));
    assert!(
        Filter::parse("(C0 || C0 || C1) IS NULL")
            .unwrap()
            .matches(&r)
    );
    assert!(
        Filter::parse("(C0 || C0 || C0) IS NULL")
            .unwrap()
            .matches(&r)
    );
}
