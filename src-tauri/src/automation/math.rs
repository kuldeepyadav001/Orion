//! Arithmetic that respects operator precedence.
//!
//! # WHAT WAS WRONG
//!
//! The old evaluator found the *first* operator it could and multiplied
//! out the numbers either side of it. For "10 + 5 * 2" that was the `*`,
//! so it computed "5 * 2" and answered 10. For "100 - 20 - 5" it computed
//! "100 - 20" and answered 80.
//!
//! Both answers were wrong, and both were presented to the user with a
//! formula that made the wrong step look deliberate.
//!
//! # HOW IT WORKS NOW
//!
//! A proper recursive-descent parser: multiplication and division bind
//! tighter than addition and subtraction, subtraction is left-associative,
//! and parentheses are honoured. The result is reported with the
//! expression it came from, so the user can see the working.

/// Work out an arithmetic expression.
///
/// Returns the value, the formula, and the value as a string. Returns
/// `None` when the text is not an expression this can work out — a
/// sentence with words in it, an empty string, or a division by zero.
pub fn evaluate(text: &str) -> Option<(f64, String, String)> {
    let cleaned = clean(text)?;

    let tokens = tokenise(&cleaned)?;
    let mut parser = Parser { tokens, pos: 0 };
    let value = parser.expression()?;
    if parser.pos != parser.tokens.len() {
        // There was something left over, so this was not one expression.
        return None;
    }

    let result = if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        let rounded = (value * 100.0).round() / 100.0;
        format!("{rounded}")
    };

    let formula = format!("{cleaned} = {result}");
    Some((value, formula, result))
}

/// Work out an expression and answer in a sentence.
pub fn answer(text: &str) -> Option<String> {
    let (_, formula, result) = evaluate(text)?;
    Some(format!("{formula} — so the answer is {result}."))
}

/// The words that stand for an operator.
///
/// "45 times 128" is the same request as "45 * 128", and people write it
/// that way when they are speaking rather than typing.
const WORD_OPERATORS: &[(&str, &str)] = &[
    ("multiplied by", "*"),
    ("divided by", "/"),
    ("subtracted from", "-"),
    ("added to", "+"),
    ("times", "*"),
    ("plus", "+"),
    ("minus", "-"),
    ("modulo", "%"),
];

/// Find an arithmetic expression inside a phrase.
///
/// `evaluate` is strict: it takes a bare expression and nothing else.
/// This is the forgiving half, used when the sentence is a phrase with an
/// expression in it — "calculate 45 times 128", "45 times 128 please".
///
/// The whole phrase is tried first, and then each run of expression
/// characters in it, longest first. A phrase with no expression in it has
/// no answer.
pub fn extract(text: &str) -> Option<(f64, String, String)> {
    if let Some(result) = evaluate(text) {
        return Some(result);
    }

    let normalised = normalise_words(text);
    let mut runs: Vec<&str> = Vec::new();
    let mut start: Option<usize> = None;

    for (index, ch) in normalised.char_indices() {
        if is_expression_char(ch) {
            if start.is_none() {
                start = Some(index);
            }
        } else if ch.is_whitespace() {
            // A space *inside* a run keeps it together — "45 * 128" is one
            // expression. A space on its own does not start one.
            continue;
        } else if let Some(begin) = start.take() {
            runs.push(&normalised[begin..index]);
        }
    }
    if let Some(begin) = start {
        runs.push(&normalised[begin..]);
    }

    // The longest run first: "45 * 128" beats "* 128".
    runs.sort_by_key(|run| std::cmp::Reverse(run.len()));
    for run in runs {
        if let Some(result) = evaluate(run) {
            return Some(result);
        }
    }

    None
}

/// Replace the word operators with their symbols.
fn normalise_words(text: &str) -> String {
    let mut out = text.to_ascii_lowercase();
    for (word, symbol) in WORD_OPERATORS {
        out = out.replace(word, symbol);
    }
    out
}

/// True for a character that can be part of an expression.
fn is_expression_char(ch: char) -> bool {
    ch.is_ascii_digit() || matches!(ch, '.' | '+' | '-' | '*' | '/' | '%' | '(' | ')')
}

/// Turn a piece of text into a bare expression.
///
/// Returns `None` when the text contains anything that is not part of an
/// expression. That matters: "what is 2 + 2" is a *question*, and
/// quietly dropping the words and working out "2 + 2" would answer the
/// wrong thing — the same class of defect as answering a question by
/// opening an application.
fn clean(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '×' | 'x' | 'X' | '✕' => out.push('*'),
            '÷' => out.push('/'),
            '−' | '–' => out.push('-'),
            '，' | ',' => {}
            '+' | '-' | '*' | '/' | '%' | '(' | ')' | '.' => out.push(ch),
            c if c.is_ascii_digit() => out.push(c),
            c if c.is_whitespace() => out.push(' '),
            // Any other character means this is not an expression.
            _ => return None,
        }
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// One token of an expression.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Token {
    Number(f64),
    Operator(char),
    Open,
    Close,
}

/// Split an expression into tokens.
fn tokenise(text: &str) -> Option<Vec<Token>> {
    let mut tokens = Vec::new();
    let mut chars = text.chars().peekable();

    while let Some(&ch) = chars.peek() {
        if ch.is_ascii_digit() || ch == '.' {
            let mut number = String::new();
            while let Some(&next) = chars.peek() {
                if next.is_ascii_digit() || next == '.' {
                    number.push(next);
                    chars.next();
                } else {
                    break;
                }
            }
            let value = number.parse::<f64>().ok()?;
            if !value.is_finite() {
                return None;
            }
            tokens.push(Token::Number(value));
            continue;
        }

        match ch {
            '+' | '-' | '*' | '/' | '%' => {
                tokens.push(Token::Operator(ch));
                chars.next();
            }
            '(' => {
                tokens.push(Token::Open);
                chars.next();
            }
            ')' => {
                tokens.push(Token::Close);
                chars.next();
            }
            ' ' => {
                chars.next();
            }
            _ => return None,
        }
    }

    if tokens.is_empty() {
        None
    } else {
        Some(tokens)
    }
}

/// A recursive-descent parser for arithmetic.
struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    /// The next token, copied out.
    ///
    /// It is copied rather than borrowed so the parser can look ahead
    /// without holding a borrow across the call that consumes it.
    fn peek(&self) -> Option<Token> {
        self.tokens.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.pos).cloned();
        if token.is_some() {
            self.pos += 1;
        }
        token
    }

    /// `expression := term (('+' | '-') term)*`
    ///
    /// Addition and subtraction are left-associative, so "100 - 20 - 5"
    /// is 75 and not 80.
    fn expression(&mut self) -> Option<f64> {
        let mut left = self.term()?;
        while let Some(Token::Operator(op @ ('+' | '-'))) = self.peek() {
            self.next();
            let right = self.term()?;
            left = if op == '+' {
                left + right
            } else {
                left - right
            };
        }
        Some(left)
    }

    /// `term := factor (('*' | '/' | '%') factor)*`
    ///
    /// Multiplication and division bind tighter than addition, so
    /// "10 + 5 * 2" is 20 and not 10.
    fn term(&mut self) -> Option<f64> {
        let mut left = self.factor()?;
        while let Some(Token::Operator(op @ ('*' | '/' | '%'))) = self.peek() {
            self.next();
            let right = self.factor()?;
            left = match op {
                '*' => left * right,
                '/' => {
                    if right == 0.0 {
                        return None;
                    }
                    left / right
                }
                '%' => {
                    if right == 0.0 {
                        return None;
                    }
                    left % right
                }
                _ => unreachable!(),
            };
        }
        Some(left)
    }

    /// `factor := number | '(' expression ')'`
    fn factor(&mut self) -> Option<f64> {
        match self.next()? {
            Token::Number(value) => Some(value),
            Token::Open => {
                let value = self.expression()?;
                match self.next()? {
                    Token::Close => Some(value),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The three cases from the assessment. All three were wrong before.
    #[test]
    fn operator_precedence_is_respected() {
        let cases = [
            ("10 + 5 * 2", 20.0),
            ("2 * 3 + 4", 10.0),
            ("100 - 20 - 5", 75.0),
        ];
        for (expression, expected) in cases {
            let (value, formula, result) =
                evaluate(expression).unwrap_or_else(|| panic!("{expression} should be worked out"));
            assert!(
                (value - expected).abs() < f64::EPSILON,
                "{expression}: expected {expected}, got {value} (reported as '{formula}')"
            );
            assert!(!formula.is_empty());
            assert_eq!(result, format!("{expected}"));
        }
    }

    #[test]
    fn subtraction_is_left_associative() {
        assert_eq!(evaluate("100 - 20 - 5").unwrap().0, 75.0);
        assert_eq!(evaluate("10 - 3 - 2").unwrap().0, 5.0);
    }

    #[test]
    fn division_is_left_associative() {
        assert_eq!(evaluate("100 / 5 / 2").unwrap().0, 10.0);
    }

    #[test]
    fn parentheses_are_honoured() {
        assert_eq!(evaluate("(10 + 5) * 2").unwrap().0, 30.0);
        assert_eq!(evaluate("10 + (5 * 2)").unwrap().0, 20.0);
        assert_eq!(evaluate("2 * (3 + 4)").unwrap().0, 14.0);
    }

    #[test]
    fn a_multiplication_symbol_is_understood() {
        assert_eq!(evaluate("45 x 128").unwrap().0, 5760.0);
        assert_eq!(evaluate("45 * 128").unwrap().0, 5760.0);
        assert_eq!(evaluate("45 × 128").unwrap().0, 5760.0);
    }

    #[test]
    fn a_division_by_zero_is_not_worked_out() {
        assert!(evaluate("10 / 0").is_none());
        assert!(evaluate("10 % 0").is_none());
    }

    #[test]
    fn text_that_is_not_an_expression_is_not_worked_out() {
        assert!(evaluate("").is_none());
        assert!(evaluate("hello").is_none());
        assert!(evaluate("what is 2 + 2").is_none());
        assert!(evaluate("2 +").is_none());
        assert!(evaluate("(2 + 2").is_none());
    }

    /// A sentence that contains an expression is a question, and dropping
    /// the words to get at the expression would answer the wrong thing.
    #[test]
    fn a_sentence_containing_an_expression_is_not_worked_out() {
        assert!(evaluate("calculate 45 times 128").is_none());
        assert!(evaluate("what is 10 + 5 * 2").is_none());
        assert!(evaluate("how much is 10 + 5").is_none());
    }

    #[test]
    fn decimals_work() {
        assert_eq!(evaluate("2.5 * 4").unwrap().0, 10.0);
    }

    /// The expression is found inside a phrase.
    #[test]
    fn an_expression_is_found_inside_a_phrase() {
        let (value, _, _) = extract("calculate 45 times 128").unwrap();
        assert_eq!(value, 5760.0);

        let (value, _, _) = extract("what is 128 divided by 16").unwrap();
        assert_eq!(value, 8.0);

        let (value, _, _) = extract("45 plus 5").unwrap();
        assert_eq!(value, 50.0);
    }

    /// A phrase with no expression in it has no answer.
    #[test]
    fn a_phrase_with_no_expression_has_no_answer() {
        assert!(extract("write down the meeting notes").is_none());
        assert!(extract("open the file manager").is_none());
        assert!(extract("").is_none());
    }

    #[test]
    fn the_answer_names_the_working() {
        let answer = answer("10 + 5 * 2").unwrap();
        assert!(answer.contains("10 + 5 * 2"), "the answer was: {answer}");
        assert!(answer.contains("20"), "the answer was: {answer}");
    }
}
