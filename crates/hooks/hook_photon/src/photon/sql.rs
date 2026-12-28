//! SQL lobby filters (`LobbyType.SqlLobby`): the WHERE clause (and optional ORDER BY) a
//! client sends with JoinRandomGame or GetGameList, over the room properties a game
//! lists in the lobby (`C0` .. `C9` by Photon's convention, any name works here).
//!
//! Photon evaluates these with SQLite; this is the part of SQLite's expression language
//! such filters use: numbers and quoted strings, `NULL`, `AND` / `OR` / `NOT`,
//! comparisons (`=`, `==`, `!=`, `<>`, `<`, `<=`, `>`, `>=`), `[NOT] LIKE` (`%`, `_`,
//! ASCII case ignored), `[NOT] IN (...)`, `[NOT] BETWEEN .. AND ..`, `IS [NOT] NULL`,
//! arithmetic, `ABS`, `MIN`, `MAX`, `LOWER`, `UPPER`, `LENGTH`. As in SQLite a missing
//! property is NULL, a comparison with NULL isn't true, numbers sort before text, and
//! text compares byte by byte.

mod eval;
mod lexer;
#[cfg(test)]
mod tests;

use super::value::Value;
use eval::eval;
use lexer::{Expr, MAX_TOKENS, P, tokens};
use std::cmp::Ordering;

#[derive(Clone, Debug, PartialEq)]
pub enum V {
    Null,
    Num(f64),
    Text(String),
}

impl V {
    fn of(v: &Value) -> V {
        match v {
            Value::Str(s) => V::Text(s.clone()),
            Value::Bool(b) => V::Num(*b as u8 as f64),
            Value::Float(f) => V::Num(*f as f64),
            Value::Double(d) => V::Num(*d),
            Value::Null => V::Null,
            other => other.as_i64().map_or(V::Null, |n| V::Num(n as f64)),
        }
    }

    fn truth(&self) -> Option<bool> {
        match self {
            V::Null => None,
            V::Num(n) => Some(*n != 0.0),
            V::Text(t) => Some(t.trim().parse::<f64>().is_ok_and(|n| n != 0.0)),
        }
    }

    fn num(&self) -> Option<f64> {
        match self {
            V::Num(n) => Some(*n),
            V::Text(t) => t.trim().parse().ok(),
            V::Null => None,
        }
    }

    /// SQLite's ordering: NULL, then numbers, then text.
    fn order(&self, other: &V) -> Ordering {
        match (self, other) {
            (V::Null, V::Null) => Ordering::Equal,
            (V::Null, _) => Ordering::Less,
            (_, V::Null) => Ordering::Greater,
            // NaN (a property reading "NaN", or a float that is one) has a place too:
            // calling it equal to everything isn't an order, and a sort handed one panics.
            (V::Num(a), V::Num(b)) => a.partial_cmp(b).unwrap_or_else(|| a.total_cmp(b)),
            (V::Num(_), V::Text(_)) => Ordering::Less,
            (V::Text(_), V::Num(_)) => Ordering::Greater,
            (V::Text(a), V::Text(b)) => a.as_bytes().cmp(b.as_bytes()),
        }
    }
}

fn bool_v(b: Option<bool>) -> V {
    b.map_or(V::Null, |b| V::Num(b as u8 as f64))
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SqlError {
    #[error("bad number {0}")]
    BadNumber(String),
    #[error("unterminated string")]
    UnterminatedString,
    #[error("unterminated identifier")]
    UnterminatedIdentifier,
    #[error("empty identifier")]
    EmptyIdentifier,
    #[error("unexpected '{0}'")]
    UnexpectedChar(char),
    #[error("filter nested too deep")]
    TooDeep,
    #[error("expected '{0}'")]
    ExpectedOp(&'static str),
    #[error("expected NULL, TRUE or FALSE after IS")]
    ExpectedIsOperand,
    #[error("expected AND in BETWEEN")]
    ExpectedAndInBetween,
    #[error("expected LIKE, IN or BETWEEN after NOT")]
    ExpectedNotOperand,
    #[error("unexpected end")]
    UnexpectedEnd,
    #[error("unexpected '{0}'")]
    UnexpectedOp(&'static str),
    #[error("filter too long")]
    TooLong,
    #[error("expected BY after ORDER")]
    ExpectedByAfterOrder,
    #[error("unexpected {0}")]
    UnexpectedToken(String),
}

struct Clause {
    filter: Option<Expr>,
    order: Vec<(Expr, bool)>,
}

/// A parsed filter: one or more semicolon-chained WHERE / ORDER BY clauses.
pub struct Filter {
    clauses: Vec<Clause>,
}

impl Filter {
    pub fn parse(text: &str) -> Result<Filter, SqlError> {
        // A chain of ANDs or ORs is a tree as deep as it is long, which the token limit
        // bounds; brackets, NOTs and signs have their own.
        if text.len() > MAX_TOKENS * 16 {
            return Err(SqlError::TooLong);
        }
        let toks = tokens(text)?;
        if toks.len() > MAX_TOKENS {
            return Err(SqlError::TooLong);
        }
        let mut p = P {
            t: toks,
            i: 0,
            depth: 0,
        };
        let mut clauses = Vec::new();
        loop {
            while p.eat_op(";") {}
            if p.peek().is_none() {
                if clauses.is_empty() {
                    clauses.push(Clause {
                        filter: None,
                        order: Vec::new(),
                    });
                }
                break;
            }
            let filter = if p.op(";") || p.word("ORDER") {
                None
            } else {
                Some(p.or()?)
            };
            let mut order = Vec::new();
            if p.eat_word("ORDER") {
                if !p.eat_word("BY") {
                    return Err(SqlError::ExpectedByAfterOrder);
                }
                loop {
                    let e = p.or()?;
                    let desc = if p.eat_word("DESC") {
                        true
                    } else {
                        p.eat_word("ASC");
                        false
                    };
                    order.push((e, desc));
                    if !p.eat_op(",") {
                        break;
                    }
                }
            }
            clauses.push(Clause { filter, order });
            if !p.eat_op(";") {
                break;
            }
        }
        if let Some(t) = p.peek() {
            return Err(SqlError::UnexpectedToken(format!("{t:?}")));
        }
        Ok(Filter { clauses })
    }

    fn first_match(&self, prop: &dyn Fn(&str) -> Option<Value>) -> Option<usize> {
        let col = |n: &str| prop(n).map_or(V::Null, |v| V::of(&v));
        self.clauses.iter().position(|c| {
            c.filter
                .as_ref()
                .is_none_or(|f| eval(f, &col).truth() == Some(true))
        })
    }

    /// Whether a room with these properties passes (`prop` finds one by name).
    pub fn matches(&self, prop: &dyn Fn(&str) -> Option<Value>) -> bool {
        self.first_match(prop).is_some()
    }

    pub fn has_order(&self) -> bool {
        self.clauses.len() > 1 || self.clauses.iter().any(|c| !c.order.is_empty())
    }

    /// Compares two rooms by the first matching chained clause and its ORDER BY terms.
    pub fn compare(
        &self,
        a: &dyn Fn(&str) -> Option<Value>,
        b: &dyn Fn(&str) -> Option<Value>,
    ) -> Ordering {
        let (ma, mb) = (self.first_match(a), self.first_match(b));
        match (ma, mb) {
            (Some(ia), Some(ib)) if ia != ib => return ia.cmp(&ib),
            (Some(_), None) => return Ordering::Less,
            (None, Some(_)) => return Ordering::Greater,
            _ => {}
        }
        let idx = ma.unwrap_or(0);
        let ca = |n: &str| a(n).map_or(V::Null, |v| V::of(&v));
        let cb = |n: &str| b(n).map_or(V::Null, |v| V::of(&v));
        if let Some(clause) = self.clauses.get(idx) {
            for (e, desc) in &clause.order {
                let o = eval(e, &ca).order(&eval(e, &cb));
                let o = if *desc { o.reverse() } else { o };
                if o != Ordering::Equal {
                    return o;
                }
            }
        }
        Ordering::Equal
    }
}
