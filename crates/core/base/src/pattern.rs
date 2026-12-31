//! The few regular expressions `mainexe` matches file and folder names against, without
//! a regex crate (it was a megabyte and a half of the exe for these four patterns). The
//! rules stay written as the Game Bar importer writes them; this reads the part of the
//! syntax they use: literals, `.`, `\d`, `\.`-style escapes, `[...]` sets, `(a|b)`
//! groups (`(?P<name>...)` too), `?` and `*`, `^` and `$`. ASCII letters match either
//! case, like `(?i)`.

use std::fmt;

/// Maximum parenthesis nesting depth accepted by [`Pattern::try_new`].
const MAX_DEPTH: usize = 64;
/// Maximum backtracking steps allowed per [`Pattern::match_at`] call.
const MAX_STEPS: usize = 100_000;

/// One parsed pattern.
#[derive(Debug)]
pub struct Pattern(Node);

#[derive(Debug)]
enum Node {
    Seq(Vec<Node>),
    Alt(Vec<Node>),
    /// The node, at most once (`?`) or any number of times (`*`), as many as fit first.
    Repeat(Box<Node>, bool),
    Byte(u8),
    Any,
    Digit,
    Set(Vec<(u8, u8)>),
    Start,
    End,
}

/// Error returned by [`Pattern::try_new`] when a pattern uses invalid or unsupported syntax.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatternError {
    /// Encountered an unmatched closing parenthesis at byte offset `at`.
    UnexpectedCloseParen {
        /// Byte offset of the unexpected `)`.
        at: usize,
    },
    /// Reached end of input before closing a `(...)` group.
    UnclosedGroup,
    /// Reached end of input before closing a `(?P<name>...)` header.
    UnclosedNamedGroup,
    /// Reached end of input before closing a `[...]` character class.
    UnclosedCharClass,
    /// Input ended with a dangling backslash escape.
    TrailingEscape,
    /// A quantifier appeared with no preceding atom to repeat.
    NothingToRepeat {
        /// The unexpected quantifier character.
        found: char,
    },
    /// A regex quantifier outside the supported `?`/`*` subset was used.
    UnsupportedRepeat {
        /// The unsupported quantifier character.
        found: char,
    },
    /// Parenthesis nesting exceeded the maximum depth (64).
    TooDeep,
}

impl fmt::Display for PatternError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedCloseParen { at } => write!(f, "unexpected ')' at byte {at}"),
            Self::UnclosedGroup => f.write_str("unclosed group"),
            Self::UnclosedNamedGroup => f.write_str("unclosed named group"),
            Self::UnclosedCharClass => f.write_str("unclosed character class"),
            Self::TrailingEscape => f.write_str("trailing escape '\\'"),
            Self::NothingToRepeat { found } => write!(f, "nothing to repeat before '{found}'"),
            Self::UnsupportedRepeat { found } => write!(f, "unsupported repeat '{found}'"),
            Self::TooDeep => write!(f, "pattern nesting exceeds maximum depth of {MAX_DEPTH}"),
        }
    }
}

impl std::error::Error for PatternError {}

impl Pattern {
    /// Parses `src` into a [`Pattern`]; a leading `(?i)` is allowed (case is always ignored).
    pub fn try_new(src: &str) -> Result<Pattern, PatternError> {
        let src = src.strip_prefix("(?i)").unwrap_or(src).as_bytes();
        let mut at = 0;
        let node = alt(src, &mut at, 0)?;
        if at != src.len() {
            return Err(PatternError::UnexpectedCloseParen { at });
        }
        Ok(Pattern(node))
    }

    /// `src` parsed; a leading `(?i)` is allowed (case is always ignored). Panics on
    /// syntax outside the subset above: the patterns are constants in this program.
    pub fn new(src: &str) -> Pattern {
        #[expect(
            clippy::expect_used,
            reason = "Pattern::new is for compile-time constant patterns"
        )]
        Self::try_new(src).expect("invalid static pattern")
    }

    /// Where a match starting at `from` ends, if one does (the first the pattern's
    /// order finds, like a backtracking regex).
    pub fn match_at(&self, s: &str, from: usize) -> Option<usize> {
        let mut end = None;
        let mut steps = MAX_STEPS;
        go(&self.0, s.as_bytes(), from, &mut steps, &mut |e, _| {
            end = Some(e);
            true
        });
        end
    }

    /// Whether it matches anywhere in `s`.
    pub fn is_match(&self, s: &str) -> bool {
        self.find(s, 0).is_some()
    }

    /// The leftmost match at or after `from`: `(start, end)` byte offsets.
    ///
    /// Iterates UTF-8 character boundaries (plus `s.len()`) and ensures `end` is also a
    /// valid UTF-8 character boundary so returned offsets are safe to slice `s`.
    pub fn find(&self, s: &str, from: usize) -> Option<(usize, usize)> {
        if from > s.len() {
            return None;
        }
        s.char_indices()
            .map(|(i, _)| i)
            .chain(std::iter::once(s.len()))
            .filter(|&i| i >= from)
            .find_map(|i| {
                let e = self.match_at(s, i)?;
                s.is_char_boundary(e).then_some((i, e))
            })
    }
}

fn alt(p: &[u8], at: &mut usize, depth: usize) -> Result<Node, PatternError> {
    if depth > MAX_DEPTH {
        return Err(PatternError::TooDeep);
    }
    let first = seq(p, at, depth)?;
    if p.get(*at) != Some(&b'|') {
        return Ok(first);
    }
    let mut options = vec![first];
    while p.get(*at) == Some(&b'|') {
        *at += 1;
        options.push(seq(p, at, depth)?);
    }
    Ok(Node::Alt(options))
}

fn seq(p: &[u8], at: &mut usize, depth: usize) -> Result<Node, PatternError> {
    if depth > MAX_DEPTH {
        return Err(PatternError::TooDeep);
    }
    let mut items = Vec::new();
    while let Some(&c) = p.get(*at) {
        let atom = match c {
            b'|' | b')' => break,
            b'(' => {
                *at += 1;
                // A named group is matched like any other.
                if p.get(*at..).is_some_and(|rest| rest.starts_with(b"?P<")) {
                    let close = p
                        .get(*at..)
                        .and_then(|rest| rest.iter().position(|&b| b == b'>'))
                        .ok_or(PatternError::UnclosedNamedGroup)?;
                    *at += close + 1;
                }
                let inner = alt(p, at, depth + 1)?;
                if p.get(*at) != Some(&b')') {
                    return Err(PatternError::UnclosedGroup);
                }
                *at += 1;
                inner
            }
            b'[' => {
                *at += 1;
                let mut ranges = Vec::new();
                loop {
                    let &lo = p.get(*at).ok_or(PatternError::UnclosedCharClass)?;
                    if lo == b']' {
                        *at += 1;
                        break;
                    }
                    if p.get(*at + 1) == Some(&b'-') {
                        let &hi = p.get(*at + 2).ok_or(PatternError::UnclosedCharClass)?;
                        if hi != b']' {
                            ranges.push((lo, hi));
                            *at += 3;
                            continue;
                        }
                    }
                    ranges.push((lo, lo));
                    *at += 1;
                }
                Node::Set(ranges)
            }
            b'\\' => {
                let &escaped = p.get(*at + 1).ok_or(PatternError::TrailingEscape)?;
                *at += 2;
                match escaped {
                    b'd' => Node::Digit,
                    b => Node::Byte(b),
                }
            }
            b'.' => {
                *at += 1;
                Node::Any
            }
            b'^' => {
                *at += 1;
                Node::Start
            }
            b'$' => {
                *at += 1;
                Node::End
            }
            b if matches!(b, b'*' | b'?' | b'+' | b'{') => {
                return Err(PatternError::NothingToRepeat { found: b as char });
            }
            b => {
                *at += 1;
                Node::Byte(b)
            }
        };
        items.push(match p.get(*at) {
            Some(b'?') => {
                *at += 1;
                Node::Repeat(Box::new(atom), false)
            }
            Some(b'*') => {
                *at += 1;
                Node::Repeat(Box::new(atom), true)
            }
            Some(&b @ (b'+' | b'{')) => {
                return Err(PatternError::UnsupportedRepeat { found: b as char });
            }
            _ => atom,
        });
    }
    Ok(Node::Seq(items))
}

/// Matches `n` at `i`, calling `k` with each place it could end (most first) until `k`
/// says that one will do or the backtracking budget in `steps` is exhausted.
fn go(
    n: &Node,
    s: &[u8],
    i: usize,
    steps: &mut usize,
    k: &mut dyn FnMut(usize, &mut usize) -> bool,
) -> bool {
    if *steps == 0 {
        return false;
    }
    *steps -= 1;
    let one = |ok: bool| ok.then_some(i + 1);
    let next = match n {
        Node::Seq(items) => return seq_go(items, s, i, steps, k),
        Node::Alt(options) => return options.iter().any(|o| go(o, s, i, steps, k)),
        Node::Repeat(inner, many) => return repeat(inner, *many, s, i, steps, k),
        Node::Start => return i == 0 && k(i, steps),
        Node::End => return i == s.len() && k(i, steps),
        Node::Byte(b) => {
            let Some(&c) = s.get(i) else { return false };
            one(c.eq_ignore_ascii_case(b))
        }
        Node::Any => {
            let Some(&c) = s.get(i) else { return false };
            one(c != b'\n')
        }
        Node::Digit => {
            let Some(&c) = s.get(i) else { return false };
            one(c.is_ascii_digit())
        }
        Node::Set(ranges) => {
            let Some(&c) = s.get(i) else { return false };
            one(ranges.iter().any(|&(lo, hi)| {
                (lo..=hi).contains(&c)
                    || (lo..=hi).contains(&c.to_ascii_lowercase())
                    || (lo..=hi).contains(&c.to_ascii_uppercase())
            }))
        }
    };
    next.is_some_and(|e| k(e, steps))
}

fn seq_go(
    items: &[Node],
    s: &[u8],
    i: usize,
    steps: &mut usize,
    k: &mut dyn FnMut(usize, &mut usize) -> bool,
) -> bool {
    match items.split_first() {
        None => k(i, steps),
        Some((first, rest)) => go(first, s, i, steps, &mut |e, steps| {
            seq_go(rest, s, e, steps, k)
        }),
    }
}

fn repeat(
    inner: &Node,
    many: bool,
    s: &[u8],
    i: usize,
    steps: &mut usize,
    k: &mut dyn FnMut(usize, &mut usize) -> bool,
) -> bool {
    // Once more first (greedy), never on an empty step (it would loop).
    let more = go(inner, s, i, steps, &mut |e, steps| {
        e > i
            && if many {
                repeat(inner, true, s, e, steps, k)
            } else {
                k(e, steps)
            }
    });
    more || (*steps > 0 && k(i, steps))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_quantifiers_fail_closed_within_step_budget() {
        let pat = Pattern::try_new("(a*)*b").unwrap();
        assert!(pat.is_match("aaab"));
        assert!(!pat.is_match(&"a".repeat(64)));
    }

    #[test]
    fn try_new_rejects_malformed_and_unsupported_syntax() {
        assert_eq!(
            Pattern::try_new("abc)").unwrap_err(),
            PatternError::UnexpectedCloseParen { at: 3 }
        );
        assert_eq!(
            Pattern::try_new("(abc").unwrap_err(),
            PatternError::UnclosedGroup
        );
        assert_eq!(
            Pattern::try_new("(?P<nameabc)").unwrap_err(),
            PatternError::UnclosedNamedGroup
        );
        assert_eq!(
            Pattern::try_new("[abc").unwrap_err(),
            PatternError::UnclosedCharClass
        );
        assert_eq!(
            Pattern::try_new("[a-").unwrap_err(),
            PatternError::UnclosedCharClass
        );
        assert_eq!(
            Pattern::try_new(r"abc\").unwrap_err(),
            PatternError::TrailingEscape
        );
        assert_eq!(
            Pattern::try_new("*abc").unwrap_err(),
            PatternError::NothingToRepeat { found: '*' }
        );
        assert_eq!(
            Pattern::try_new("a+").unwrap_err(),
            PatternError::UnsupportedRepeat { found: '+' }
        );
        assert_eq!(
            Pattern::try_new("a{2}").unwrap_err(),
            PatternError::UnsupportedRepeat { found: '{' }
        );
    }

    #[test]
    fn try_new_rejects_deeply_nested_groups_without_overflowing_stack() {
        let depth = MAX_DEPTH + 100;
        let mut src = "(".repeat(depth);
        src.push('a');
        src.push_str(&")".repeat(depth));
        let handle = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || Pattern::try_new(&src))
            .unwrap();
        assert_eq!(handle.join().unwrap().unwrap_err(), PatternError::TooDeep);
    }

    #[test]
    fn find_returns_utf8_char_boundaries() {
        let pat = Pattern::new("é");
        assert_eq!(pat.find("aé", 0), Some((1, 3)));
        assert_eq!(pat.find("aé", 2), None);
        assert_eq!(pat.find("aé", 99), None);
        let any = Pattern::new(".");
        assert_eq!(any.find("éx", 0), Some((2, 3)));
        let empty = Pattern::new("a?");
        assert_eq!(empty.find("é", 2), Some((2, 2)));
        let both = Pattern::new("a.*b");
        let s = "xxaébyy";
        let (start, end) = both.find(s, 0).unwrap();
        assert_eq!(s.get(start..end), Some("aéb"));
    }
}
