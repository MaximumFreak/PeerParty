//! Expression evaluation and bounded SQL LIKE matching for Photon SQL lobby filters.

use std::cmp::Ordering;

use super::lexer::Expr;
use super::{V, bool_v};

/// LIKE compares at most this many characters a side (its cost is one times the other).
pub(super) const MAX_LIKE: usize = 1024;
/// Concatenation (`||`) refuses results longer than this to prevent quadratic allocations.
pub(super) const MAX_TEXT: usize = 4096;

pub(super) fn like(text: &str, pattern: &str) -> bool {
    let t: Vec<char> = text
        .chars()
        .take(MAX_LIKE + 1)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let p: Vec<char> = pattern
        .chars()
        .take(MAX_LIKE + 1)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if t.len() > MAX_LIKE || p.len() > MAX_LIKE {
        return false;
    }
    // Iterative wildcard match with backtracking on the last '%'.
    let (mut ti, mut pi, mut star, mut mark) = (0, 0, None, 0);
    while let Some(&tc) = t.get(ti) {
        let pc = p.get(pi).copied();
        if pc == Some('_') || pc == Some(tc) {
            ti += 1;
            pi += 1;
        } else if pc == Some('%') {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    p.get(pi..)
        .is_some_and(|rest| rest.iter().all(|c| *c == '%'))
}

pub(super) fn eval(e: &Expr, col: &dyn Fn(&str) -> V) -> V {
    match e {
        Expr::Lit(v) => v.clone(),
        Expr::Col(name) => col(name),
        Expr::Not(x) => bool_v(eval(x, col).truth().map(|b| !b)),
        Expr::Neg(x) => eval(x, col).num().map_or(V::Null, |n| V::Num(-n)),
        // Three-valued logic, as SQL's.
        Expr::And(a, b) => match (eval(a, col).truth(), eval(b, col).truth()) {
            (Some(false), _) | (_, Some(false)) => V::Num(0.0),
            (Some(true), Some(true)) => V::Num(1.0),
            _ => V::Null,
        },
        Expr::Or(a, b) => match (eval(a, col).truth(), eval(b, col).truth()) {
            (Some(true), _) | (_, Some(true)) => V::Num(1.0),
            (Some(false), Some(false)) => V::Num(0.0),
            _ => V::Null,
        },
        Expr::Cmp(o, a, b) => {
            let (a, b) = (eval(a, col), eval(b, col));
            if a == V::Null || b == V::Null {
                return V::Null;
            }
            let ord = a.order(&b);
            bool_v(Some(match *o {
                "=" => ord == Ordering::Equal,
                "!=" => ord != Ordering::Equal,
                "<" => ord == Ordering::Less,
                "<=" => ord != Ordering::Greater,
                ">" => ord == Ordering::Greater,
                _ => ord != Ordering::Less,
            }))
        }
        Expr::Arith(o, a, b) => match (eval(a, col).num(), eval(b, col).num()) {
            (Some(x), Some(y)) => match *o {
                "+" => V::Num(x + y),
                "-" => V::Num(x - y),
                "*" => V::Num(x * y),
                "/" if y != 0.0 => V::Num(x / y),
                "%" if y != 0.0 => V::Num(x % y),
                _ => V::Null,
            },
            _ => V::Null,
        },
        Expr::Concat(a, b) => match (eval(a, col), eval(b, col)) {
            (V::Null, _) | (_, V::Null) => V::Null,
            (a, b) => {
                let (sa, sb) = (text(&a), text(&b));
                if sa.len().saturating_add(sb.len()) > MAX_TEXT {
                    V::Null
                } else {
                    V::Text(format!("{sa}{sb}"))
                }
            }
        },
        Expr::Like(a, p, negated) => match (eval(a, col), eval(p, col)) {
            (V::Null, _) | (_, V::Null) => V::Null,
            (a, p) => bool_v(Some(like(text(&a).as_ref(), text(&p).as_ref()) != *negated)),
        },
        Expr::In(a, items, negated) => {
            let a = eval(a, col);
            if a == V::Null {
                return V::Null;
            }
            // As in SQLite: no match with a NULL in the list is NULL, not false, so
            // `3 NOT IN (5, NULL)` passes no room.
            let mut null = false;
            for i in items {
                match eval(i, col) {
                    V::Null => null = true,
                    v if a.order(&v) == Ordering::Equal => return bool_v(Some(!*negated)),
                    _ => {}
                }
            }
            if null {
                V::Null
            } else {
                bool_v(Some(*negated))
            }
        }
        Expr::Between(a, lo, hi, negated) => {
            let (a, lo, hi) = (eval(a, col), eval(lo, col), eval(hi, col));
            if a == V::Null || lo == V::Null || hi == V::Null {
                return V::Null;
            }
            let inside = a.order(&lo) != Ordering::Less && a.order(&hi) != Ordering::Greater;
            bool_v(Some(inside != *negated))
        }
        Expr::IsNull(a, negated) => bool_v(Some((eval(a, col) == V::Null) != *negated)),
        Expr::IsBool(a, want, negated) => {
            let is_match = eval(a, col).truth() == Some(*want);
            bool_v(Some(is_match != *negated))
        }
        Expr::Call(f, args) => {
            let vals: Vec<V> = args.iter().map(|a| eval(a, col)).collect();
            match (f.as_str(), vals.as_slice()) {
                ("ABS", [x]) => x.num().map_or(V::Null, |n| V::Num(n.abs())),
                ("LOWER", [x]) => {
                    if *x == V::Null {
                        V::Null
                    } else {
                        V::Text(text(x).to_ascii_lowercase())
                    }
                }
                ("UPPER", [x]) => {
                    if *x == V::Null {
                        V::Null
                    } else {
                        V::Text(text(x).to_ascii_uppercase())
                    }
                }
                ("LENGTH", [x]) => {
                    if *x == V::Null {
                        V::Null
                    } else {
                        V::Num(text(x).chars().count() as f64)
                    }
                }
                ("MIN", v) if v.len() > 1 => v
                    .iter()
                    .min_by(|a, b| a.order(b))
                    .cloned()
                    .unwrap_or(V::Null),
                ("MAX", v) if v.len() > 1 => {
                    if v.contains(&V::Null) {
                        V::Null
                    } else {
                        v.iter()
                            .max_by(|a, b| a.order(b))
                            .cloned()
                            .unwrap_or(V::Null)
                    }
                }
                ("COALESCE", v) if !v.is_empty() => v
                    .iter()
                    .find(|x| **x != V::Null)
                    .cloned()
                    .unwrap_or(V::Null),
                ("IFNULL", [a, b]) => {
                    if *a != V::Null {
                        a.clone()
                    } else {
                        b.clone()
                    }
                }
                _ => V::Null,
            }
        }
    }
}

fn text(v: &V) -> std::borrow::Cow<'_, str> {
    match v {
        V::Null => std::borrow::Cow::Borrowed(""),
        V::Num(n) if n.fract() == 0.0 && n.abs() < 1e15 => {
            std::borrow::Cow::Owned(format!("{}", *n as i64))
        }
        V::Num(n) => std::borrow::Cow::Owned(n.to_string()),
        V::Text(t) => std::borrow::Cow::Borrowed(t.as_str()),
    }
}
