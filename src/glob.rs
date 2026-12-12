//! Exact Python `fnmatch.fnmatchcase`-compatible glob matching.

/// Token compiled from a `fnmatchcase` pattern.
#[derive(Clone, Debug)]
enum Token {
    /// Matches zero or more arbitrary characters (`*`).
    AnySequence,
    /// Matches any single character (`?`).
    AnyChar,
    /// Matches a literal character.
    Literal(char),
    /// Matches a character class (`[seq]` or `[!seq]`).
    Class {
        negated: bool,
        singles: Vec<char>,
        ranges: Vec<(char, char)>,
    },
}

/// Matches `text` against `pattern` using exact Python `fnmatchcase` rules.
///
/// Supports `*`, `?`, `[seq]`, and `[!seq]` with case-sensitive comparison.
/// Path separators (`/`, `\`) are treated as ordinary characters. An
/// unclosed `[` is matched as a literal `[`. Runs in `O(|pattern| * |text|)`
/// worst-case time without exponential backtracking.
#[must_use]
pub fn fnmatchcase(text: &str, pattern: &str) -> bool {
    let tokens = compile_pattern(pattern);
    let chars: Vec<char> = text.chars().collect();
    let text_len = chars.len();
    let mut prev = vec![false; text_len + 1];
    let mut curr = vec![false; text_len + 1];
    prev[0] = true;

    for token in &tokens {
        curr.fill(false);
        match token {
            Token::AnySequence => {
                let mut seen = false;
                for i in 0..=text_len {
                    if prev[i] {
                        seen = true;
                    }
                    curr[i] = seen;
                }
            },
            Token::AnyChar => {
                for i in 0..text_len {
                    if prev[i] {
                        curr[i + 1] = true;
                    }
                }
            },
            Token::Literal(expected) => {
                for i in 0..text_len {
                    if prev[i] && chars[i] == *expected {
                        curr[i + 1] = true;
                    }
                }
            },
            Token::Class {
                negated,
                singles,
                ranges,
            } => {
                for i in 0..text_len {
                    if prev[i]
                        && class_matches(chars[i], *negated, singles, ranges)
                    {
                        curr[i + 1] = true;
                    }
                }
            },
        }
        std::mem::swap(&mut prev, &mut curr);
    }

    prev[text_len]
}

fn compile_pattern(pattern: &str) -> Vec<Token> {
    let chars: Vec<char> = pattern.chars().collect();
    let len = chars.len();
    let mut tokens = Vec::with_capacity(len);
    let mut idx = 0;

    while idx < len {
        match chars[idx] {
            '*' => {
                if !matches!(tokens.last(), Some(Token::AnySequence)) {
                    tokens.push(Token::AnySequence);
                }
                idx += 1;
            },
            '?' => {
                tokens.push(Token::AnyChar);
                idx += 1;
            },
            '[' => {
                if let Some((token, next_idx)) = parse_class(&chars, idx) {
                    tokens.push(token);
                    idx = next_idx;
                } else {
                    tokens.push(Token::Literal('['));
                    idx += 1;
                }
            },
            literal => {
                tokens.push(Token::Literal(literal));
                idx += 1;
            },
        }
    }

    tokens
}

fn parse_class(chars: &[char], open_idx: usize) -> Option<(Token, usize)> {
    let len = chars.len();
    let mut j = open_idx + 1;
    let negated = if j < len && chars[j] == '!' {
        j += 1;
        true
    } else {
        false
    };
    let content_start = j;
    if j < len && chars[j] == ']' {
        j += 1;
    }
    while j < len && chars[j] != ']' {
        j += 1;
    }
    if j >= len {
        return None;
    }

    let body = &chars[content_start..j];
    let mut singles = Vec::new();
    let mut ranges = Vec::new();
    let mut k = 0;
    while k < body.len() {
        if k + 2 < body.len() && body[k + 1] == '-' {
            let start = body[k];
            let end = body[k + 2];
            if start <= end {
                ranges.push((start, end));
            }
            k += 3;
        } else {
            singles.push(body[k]);
            k += 1;
        }
    }

    Some((
        Token::Class {
            negated,
            singles,
            ranges,
        },
        j + 1,
    ))
}

fn class_matches(
    ch: char,
    negated: bool,
    singles: &[char],
    ranges: &[(char, char)],
) -> bool {
    let matched = singles.contains(&ch)
        || ranges.iter().any(|&(start, end)| ch >= start && ch <= end);
    if negated { !matched } else { matched }
}
