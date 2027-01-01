//! Tokenizer and recursive-descent parser for Photon SQL lobby filters.

use super::{SqlError, V};

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Tok {
    Num(f64),
    Str(String),
    Word(String),
    Op(&'static str),
}

pub(super) fn tokens(s: &str) -> Result<Vec<Tok>, SqlError> {
    let b: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(&c) = b.get(i) {
        if c.is_whitespace() {
            i += 1;
        } else if c.is_ascii_digit()
            || (c == '.' && b.get(i + 1).is_some_and(|d| d.is_ascii_digit()))
        {
            let start = i;
            while b.get(i).is_some_and(|ch| ch.is_ascii_digit() || *ch == '.') {
                i += 1;
            }
            if b.get(i).is_some_and(|ch| matches!(ch, 'e' | 'E')) {
                let mut j = i + 1;
                if b.get(j).is_some_and(|ch| matches!(ch, '+' | '-')) {
                    j += 1;
                }
                if b.get(j).is_some_and(|ch| ch.is_ascii_digit()) {
                    while b.get(j).is_some_and(|ch| ch.is_ascii_digit()) {
                        j += 1;
                    }
                    i = j;
                }
            }
            let text: String = b.get(start..i).unwrap_or_default().iter().collect();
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
            while b.get(i).is_some_and(|&ch| {
                if quoted {
                    ch != close
                } else {
                    ch.is_alphanumeric() || ch == '_'
                }
            }) {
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
            out.push(Tok::Word(
                b.get(start..i).unwrap_or_default().iter().collect(),
            ));
            if quoted {
                i += 1;
            }
        } else {
            let op = match (c, b.get(i + 1)) {
                ('<', Some('=')) => Some("<="),
                ('>', Some('=')) => Some(">="),
                ('<', Some('>')) => Some("<>"),
                ('!', Some('=')) => Some("!="),
                ('=', Some('=')) => Some("=="),
                ('|', Some('|')) => Some("||"),
                _ => None,
            };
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
pub(super) enum Expr {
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
pub(super) const MAX_TOKENS: usize = 512;
#[cfg(test)]
pub(super) const MAX_NESTING: usize = 24;
#[cfg(not(test))]
const MAX_NESTING: usize = 24;

pub(super) struct P {
    pub(super) t: Vec<Tok>,
    pub(super) i: usize,
    /// How many brackets, NOTs and signs deep the parser is.
    pub(super) depth: usize,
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

    pub(super) fn peek(&self) -> Option<&Tok> {
        self.t.get(self.i)
    }
    pub(super) fn word(&self, w: &str) -> bool {
        matches!(self.peek(), Some(Tok::Word(x)) if x.eq_ignore_ascii_case(w))
    }
    pub(super) fn eat_word(&mut self, w: &str) -> bool {
        let yes = self.word(w);
        self.i += yes as usize;
        yes
    }
    pub(super) fn op(&self, o: &str) -> bool {
        matches!(self.peek(), Some(Tok::Op(x)) if *x == o)
    }
    pub(super) fn eat_op(&mut self, o: &str) -> bool {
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

    pub(super) fn or(&mut self) -> Result<Expr, SqlError> {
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
