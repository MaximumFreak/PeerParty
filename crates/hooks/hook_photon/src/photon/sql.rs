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

use super::value::Value;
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

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(f64),
    Str(String),
    Word(String),
    Op(&'static str),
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

fn tokens(s: &str) -> Result<Vec<Tok>, SqlError> {
    let b: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_whitespace() {
            i += 1;
        } else if c.is_ascii_digit()
            || (c == '.' && b.get(i + 1).is_some_and(|d| d.is_ascii_digit()))
        {
            let start = i;
            while i < b.len() && (b[i].is_ascii_digit() || b[i] == '.') {
                i += 1;
            }
            if i < b.len() && matches!(b[i], 'e' | 'E') {
                let mut j = i + 1;
                if j < b.len() && matches!(b[j], '+' | '-') {
                    j += 1;
                }
                if j < b.len() && b[j].is_ascii_digit() {
                    while j < b.len() && b[j].is_ascii_digit() {
                        j += 1;
                    }
                    i = j;
                }
            }
            let text: String = b[start..i].iter().collect();
            out.push(Tok::Num(
                text.parse().map_err(|_| SqlError::BadNumber(text))?,
            ));
        } else if c == '\'' || c == '"' {
            let mut text = String::new();
            i += 1;
            loop {
                match b.get(i) {
                    None => return Err(SqlError::UnterminatedString),
                    Some(&q) if q == c && b.get(i + 1) == Some(&c) => {
                        text.push(c);
                        i += 2;
                    }
                    Some(&q) if q == c => {
                        i += 1;
                        break;
                    }
                    Some(&ch) => {
                        text.push(ch);
                        i += 1;
                    }
                }
            }
            // SQLite reads a double-quoted word as a column name when one exists; Photon's
            // examples use both quotes for text, so they're text here.
            out.push(Tok::Str(text));
        } else if c.is_alphanumeric() || c == '_' || c == '[' || c == '`' {
            let quoted = matches!(c, '[' | '`');
            let close = if c == '[' { ']' } else { '`' };
            if quoted {
                i += 1;
            }
            let start = i;
            while i < b.len()
                && if quoted {
                    b[i] != close
                } else {
                    b[i].is_alphanumeric() || b[i] == '_'
                }
            {
                i += 1;
            }
            if quoted {
                if b.get(i) != Some(&close) {
                    return Err(SqlError::UnterminatedIdentifier);
                }
                if i == start {
                    return Err(SqlError::EmptyIdentifier);
                }
            }
            out.push(Tok::Word(b[start..i].iter().collect()));
            if quoted {
                i += 1;
            }
        } else {
            let two: String = b[i..(i + 2).min(b.len())].iter().collect();
            let op = ["<=", ">=", "<>", "!=", "==", "||"]
                .into_iter()
                .find(|o| *o == two);
            if let Some(op) = op {
                out.push(Tok::Op(op));
                i += 2;
            } else {
                let op = ["(", ")", ",", ";", "=", "<", ">", "+", "-", "*", "/", "%"]
                    .into_iter()
                    .find(|o| o.starts_with(c))
                    .ok_or(SqlError::UnexpectedChar(c))?;
                out.push(Tok::Op(op));
                i += 1;
            }
        }
    }
    Ok(out)
}

#[derive(Clone, Debug)]
enum Expr {
    Lit(V),
    Col(String),
    Not(Box<Expr>),
    Neg(Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Cmp(&'static str, Box<Expr>, Box<Expr>),
    Arith(&'static str, Box<Expr>, Box<Expr>),
    Concat(Box<Expr>, Box<Expr>),
    Like(Box<Expr>, Box<Expr>, bool),
    In(Box<Expr>, Vec<Expr>, bool),
    Between(Box<Expr>, Box<Expr>, Box<Expr>, bool),
    IsNull(Box<Expr>, bool),
    IsBool(Box<Expr>, bool, bool),
    Call(String, Vec<Expr>),
}

/// A filter comes from whoever connects, and is parsed and evaluated by functions that
/// call themselves: past these it is refused, well short of what the stack holds. Real
/// filters are a handful of comparisons.
const MAX_TOKENS: usize = 512;
const MAX_NESTING: usize = 24;
/// LIKE compares at most this many characters a side (its cost is one times the other).
const MAX_LIKE: usize = 1024;
/// Concatenation (`||`) refuses results longer than this to prevent quadratic allocations.
const MAX_TEXT: usize = 4096;

struct P {
    t: Vec<Tok>,
    i: usize,
    /// How many brackets, NOTs and signs deep the parser is.
    depth: usize,
}

impl P {
    fn deeper(&mut self) -> Result<(), SqlError> {
        self.depth += 1;
        if self.depth > MAX_NESTING {
            Err(SqlError::TooDeep)
        } else {
            Ok(())
        }
    }

    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.i)
    }
    fn word(&self, w: &str) -> bool {
        matches!(self.peek(), Some(Tok::Word(x)) if x.eq_ignore_ascii_case(w))
    }
    fn eat_word(&mut self, w: &str) -> bool {
        let yes = self.word(w);
        self.i += yes as usize;
        yes
    }
    fn op(&self, o: &str) -> bool {
        matches!(self.peek(), Some(Tok::Op(x)) if *x == o)
    }
    fn eat_op(&mut self, o: &str) -> bool {
        let yes = self.op(o);
        self.i += yes as usize;
        yes
    }
    fn expect_op(&mut self, o: &'static str) -> Result<(), SqlError> {
        if self.eat_op(o) {
            Ok(())
        } else {
            Err(SqlError::ExpectedOp(o))
        }
    }

    fn or(&mut self) -> Result<Expr, SqlError> {
        self.deeper()?;
        let mut e = self.and()?;
        while self.eat_word("OR") {
            e = Expr::Or(Box::new(e), Box::new(self.and()?));
        }
        self.depth -= 1;
        Ok(e)
    }
    fn and(&mut self) -> Result<Expr, SqlError> {
        let mut e = self.not()?;
        while self.eat_word("AND") {
            e = Expr::And(Box::new(e), Box::new(self.not()?));
        }
        Ok(e)
    }
    fn not(&mut self) -> Result<Expr, SqlError> {
        if self.eat_word("NOT") {
            self.deeper()?;
            let e = self.not()?;
            self.depth -= 1;
            return Ok(Expr::Not(Box::new(e)));
        }
        self.cmp()
    }
    fn cmp(&mut self) -> Result<Expr, SqlError> {
        let left = self.add()?;
        for o in ["=", "==", "!=", "<>", "<", "<=", ">", ">="] {
            if self.eat_op(o) {
                let o = match o {
                    "==" => "=",
                    "<>" => "!=",
                    o => o,
                };
                return Ok(Expr::Cmp(o, Box::new(left), Box::new(self.add()?)));
            }
        }
        if self.eat_word("IS") {
            let negated = self.eat_word("NOT");
            if self.eat_word("NULL") {
                return Ok(Expr::IsNull(Box::new(left), negated));
            }
            if self.eat_word("TRUE") {
                return Ok(Expr::IsBool(Box::new(left), true, negated));
            }
            if self.eat_word("FALSE") {
                return Ok(Expr::IsBool(Box::new(left), false, negated));
            }
            return Err(SqlError::ExpectedIsOperand);
        }
        let negated = self.eat_word("NOT");
        if self.eat_word("LIKE") {
            return Ok(Expr::Like(Box::new(left), Box::new(self.add()?), negated));
        }
        if self.eat_word("IN") {
            self.expect_op("(")?;
            let mut items = Vec::new();
            if !self.op(")") {
                loop {
                    items.push(self.add()?);
                    if !self.eat_op(",") {
                        break;
                    }
                }
            }
            self.expect_op(")")?;
            return Ok(Expr::In(Box::new(left), items, negated));
        }
        if self.eat_word("BETWEEN") {
            let lo = self.add()?;
            if !self.eat_word("AND") {
                return Err(SqlError::ExpectedAndInBetween);
            }
            let hi = self.add()?;
            return Ok(Expr::Between(
                Box::new(left),
                Box::new(lo),
                Box::new(hi),
                negated,
            ));
        }
        if negated {
            return Err(SqlError::ExpectedNotOperand);
        }
        Ok(left)
    }
    fn add(&mut self) -> Result<Expr, SqlError> {
        let mut e = self.mul()?;
        loop {
            let o = if self.eat_op("+") {
                "+"
            } else if self.eat_op("-") {
                "-"
            } else {
                break;
            };
            e = Expr::Arith(o, Box::new(e), Box::new(self.mul()?));
        }
        Ok(e)
    }
    fn mul(&mut self) -> Result<Expr, SqlError> {
        let mut e = self.concat()?;
        loop {
            let o = if self.eat_op("*") {
                "*"
            } else if self.eat_op("/") {
                "/"
            } else if self.eat_op("%") {
                "%"
            } else {
                break;
            };
            e = Expr::Arith(o, Box::new(e), Box::new(self.concat()?));
        }
        Ok(e)
    }
    fn concat(&mut self) -> Result<Expr, SqlError> {
        let mut e = self.unary()?;
        while self.eat_op("||") {
            e = Expr::Concat(Box::new(e), Box::new(self.unary()?));
        }
        Ok(e)
    }
    fn unary(&mut self) -> Result<Expr, SqlError> {
        let minus = self.op("-");
        if minus || self.op("+") {
            self.i += 1;
            self.deeper()?;
            let e = self.unary()?;
            self.depth -= 1;
            return Ok(if minus { Expr::Neg(Box::new(e)) } else { e });
        }
        self.primary()
    }
    fn primary(&mut self) -> Result<Expr, SqlError> {
        let t = self.peek().cloned().ok_or(SqlError::UnexpectedEnd)?;
        self.i += 1;
        match t {
            Tok::Num(n) => Ok(Expr::Lit(V::Num(n))),
            Tok::Str(s) => Ok(Expr::Lit(V::Text(s))),
            Tok::Op("(") => {
                let e = self.or()?;
                self.expect_op(")")?;
                Ok(e)
            }
            Tok::Word(w) if w.eq_ignore_ascii_case("NULL") => Ok(Expr::Lit(V::Null)),
            Tok::Word(w) if w.eq_ignore_ascii_case("TRUE") => Ok(Expr::Lit(V::Num(1.0))),
            Tok::Word(w) if w.eq_ignore_ascii_case("FALSE") => Ok(Expr::Lit(V::Num(0.0))),
            Tok::Word(w) if self.op("(") => {
                self.i += 1;
                let mut args = Vec::new();
                if !self.op(")") {
                    loop {
                        args.push(self.or()?);
                        if !self.eat_op(",") {
                            break;
                        }
                    }
                }
                self.expect_op(")")?;
                Ok(Expr::Call(w.to_ascii_uppercase(), args))
            }
            Tok::Word(w) => Ok(Expr::Col(w)),
            Tok::Op(o) => Err(SqlError::UnexpectedOp(o)),
        }
    }
}

fn like(text: &str, pattern: &str) -> bool {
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
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '_' || p[pi] == t[ti]) {
            ti += 1;
            pi += 1;
        } else if pi < p.len() && p[pi] == '%' {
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
    p[pi..].iter().all(|c| *c == '%')
}

fn eval(e: &Expr, col: &dyn Fn(&str) -> V) -> V {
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
            (a, p) => bool_v(Some(like(&text(&a), &text(&p)) != *negated)),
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
                    .cloned()
                    .min_by(|a, b| a.order(b))
                    .unwrap_or(V::Null),
                ("MAX", v) if v.len() > 1 => {
                    if v.contains(&V::Null) {
                        V::Null
                    } else {
                        v.iter()
                            .cloned()
                            .max_by(|a, b| a.order(b))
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

fn text(v: &V) -> String {
    match v {
        V::Null => String::new(),
        V::Num(n) if n.fract() == 0.0 && n.abs() < 1e15 => format!("{}", *n as i64),
        V::Num(n) => n.to_string(),
        V::Text(t) => t.clone(),
    }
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

#[cfg(test)]
mod tests {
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
        let chained =
            Filter::parse("C0 = 500; C0 BETWEEN 350 AND 450 ORDER BY C0 = 400 DESC").unwrap();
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
}
