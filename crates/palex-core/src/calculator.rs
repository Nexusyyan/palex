//! Safe recursive-descent inline arithmetic evaluator for the command palette.

use serde::{Deserialize, Serialize};

const MAX_EXPRESSION_BYTES: usize = 256;
const MAX_RECURSION_DEPTH: usize = 64;
const MAX_EXACT_INT_F64: f64 = 9_007_199_254_740_992.0; // 2^53

/// Result of evaluating an inline arithmetic query.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CalcResult {
    pub expression: String,
    pub value: f64,
    pub formatted: String,
}

/// Evaluates `input` when it looks like a valid mathematical expression.
///
/// Supports `+`, `-`, `*`, `/`, `%`, right-associative `^` (power), parentheses,
/// unary `+` / `-`, and decimal numbers. Plain single numbers such as `"2024"`
/// or `"-42"` intentionally return `None` so regular launcher searches are not
/// hijacked; expressions must include at least one binary operator, parentheses,
/// or an explicit leading `=`.
pub fn evaluate_expression(input: &str) -> Option<CalcResult> {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_EXPRESSION_BYTES {
        return None;
    }

    let (explicit_eq, expr_src) = match trimmed.strip_prefix('=') {
        Some(rest) => (true, rest.trim()),
        None => (false, trimmed),
    };
    if expr_src.is_empty() {
        return None;
    }

    let tokens = tokenize(expr_src)?;
    if tokens.is_empty() {
        return None;
    }

    let mut parser = Parser::new(&tokens);
    let value = parser.parse_expr(0)?;
    if parser.pos != tokens.len() {
        return None;
    }
    if !explicit_eq && !parser.has_binary_op && !parser.has_parens {
        return None;
    }
    if !value.is_finite() {
        return None;
    }

    let normalized = if value == 0.0 { 0.0 } else { value };
    let formatted = format_number(normalized);

    Some(CalcResult {
        expression: expr_src.to_string(),
        value: normalized,
        formatted,
    })
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Token {
    Number(f64),
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Caret,
    LParen,
    RParen,
}

fn tokenize(input: &str) -> Option<Vec<Token>> {
    let bytes = input.as_bytes();
    let mut i = 0;
    let mut tokens = Vec::with_capacity(16);

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        match b {
            b'+' => {
                tokens.push(Token::Plus);
                i += 1;
            }
            b'-' => {
                tokens.push(Token::Minus);
                i += 1;
            }
            b'*' => {
                tokens.push(Token::Star);
                i += 1;
            }
            b'/' => {
                tokens.push(Token::Slash);
                i += 1;
            }
            b'%' => {
                tokens.push(Token::Percent);
                i += 1;
            }
            b'^' => {
                tokens.push(Token::Caret);
                i += 1;
            }
            b'(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            b')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            b'0'..=b'9' | b'.' => {
                let start = i;
                let mut seen_dot = false;
                let mut seen_digit = false;
                while i < bytes.len() {
                    match bytes[i] {
                        b'0'..=b'9' => {
                            seen_digit = true;
                            i += 1;
                        }
                        b'.' if !seen_dot => {
                            seen_dot = true;
                            i += 1;
                        }
                        b'.' => return None,
                        _ => break,
                    }
                }
                if !seen_digit {
                    return None;
                }
                let slice = &input[start..i];
                let num: f64 = slice.parse().ok()?;
                if !num.is_finite() {
                    return None;
                }
                tokens.push(Token::Number(num));
            }
            _ => return None,
        }
    }

    Some(tokens)
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    has_binary_op: bool,
    has_parens: bool,
}

impl<'a> Parser<'a> {
    fn new(tokens: &'a [Token]) -> Self {
        Self {
            tokens,
            pos: 0,
            has_binary_op: false,
            has_parens: false,
        }
    }

    fn peek(&self) -> Option<Token> {
        self.tokens.get(self.pos).copied()
    }

    fn advance(&mut self) -> Option<Token> {
        let tok = self.peek()?;
        self.pos += 1;
        Some(tok)
    }

    fn parse_expr(&mut self, depth: usize) -> Option<f64> {
        if depth > MAX_RECURSION_DEPTH {
            return None;
        }
        let mut lhs = self.parse_term(depth + 1)?;
        while let Some(tok) = self.peek() {
            match tok {
                Token::Plus => {
                    self.advance();
                    self.has_binary_op = true;
                    let rhs = self.parse_term(depth + 1)?;
                    lhs += rhs;
                }
                Token::Minus => {
                    self.advance();
                    self.has_binary_op = true;
                    let rhs = self.parse_term(depth + 1)?;
                    lhs -= rhs;
                }
                _ => break,
            }
            if !lhs.is_finite() {
                return None;
            }
        }
        Some(lhs)
    }

    fn parse_term(&mut self, depth: usize) -> Option<f64> {
        if depth > MAX_RECURSION_DEPTH {
            return None;
        }
        let mut lhs = self.parse_unary(depth + 1)?;
        while let Some(tok) = self.peek() {
            match tok {
                Token::Star => {
                    self.advance();
                    self.has_binary_op = true;
                    let rhs = self.parse_unary(depth + 1)?;
                    lhs *= rhs;
                }
                Token::Slash => {
                    self.advance();
                    self.has_binary_op = true;
                    let rhs = self.parse_unary(depth + 1)?;
                    if rhs == 0.0 {
                        return None;
                    }
                    lhs /= rhs;
                }
                Token::Percent => {
                    self.advance();
                    self.has_binary_op = true;
                    let rhs = self.parse_unary(depth + 1)?;
                    if rhs == 0.0 {
                        return None;
                    }
                    lhs %= rhs;
                }
                _ => break,
            }
            if !lhs.is_finite() {
                return None;
            }
        }
        Some(lhs)
    }

    fn parse_unary(&mut self, depth: usize) -> Option<f64> {
        if depth > MAX_RECURSION_DEPTH {
            return None;
        }
        match self.peek() {
            Some(Token::Plus) => {
                self.advance();
                self.parse_unary(depth + 1)
            }
            Some(Token::Minus) => {
                self.advance();
                let val = self.parse_unary(depth + 1)?;
                Some(-val)
            }
            _ => self.parse_power(depth + 1),
        }
    }

    fn parse_power(&mut self, depth: usize) -> Option<f64> {
        if depth > MAX_RECURSION_DEPTH {
            return None;
        }
        let base = self.parse_primary(depth + 1)?;
        if matches!(self.peek(), Some(Token::Caret)) {
            self.advance();
            self.has_binary_op = true;
            let exponent = self.parse_unary(depth + 1)?;
            let res = base.powf(exponent);
            if !res.is_finite() {
                return None;
            }
            return Some(res);
        }
        Some(base)
    }

    fn parse_primary(&mut self, depth: usize) -> Option<f64> {
        if depth > MAX_RECURSION_DEPTH {
            return None;
        }
        match self.advance()? {
            Token::Number(n) => Some(n),
            Token::LParen => {
                self.has_parens = true;
                let inner = self.parse_expr(depth + 1)?;
                if !matches!(self.advance(), Some(Token::RParen)) {
                    return None;
                }
                Some(inner)
            }
            _ => None,
        }
    }
}

/// Formats a finite `f64` cleanly for UI display, stripping floating-point noise
/// and trailing `.0` for exact integers.
pub fn format_number(value: f64) -> String {
    let val = if value == 0.0 { 0.0 } else { value };
    let abs = val.abs();

    if abs == 0.0 {
        return "0".to_string();
    }

    if abs <= MAX_EXACT_INT_F64 && val.fract() == 0.0 {
        return format!("{}", val as i64);
    }

    if (1e-9..1e12).contains(&abs) {
        let mut s = format!("{val:.10}");
        if s.contains('.') {
            while s.ends_with('0') {
                s.pop();
            }
            if s.ends_with('.') {
                s.pop();
            }
        }
        if s == "-0" {
            return "0".to_string();
        }
        return s;
    }

    format!("{val:e}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eval_str(expr: &str) -> Option<String> {
        evaluate_expression(expr).map(|r| r.formatted)
    }

    #[test]
    fn evaluates_precedence_parentheses_and_power() {
        assert_eq!(eval_str("1 + 2 * 3"), Some("7".to_string()));
        assert_eq!(eval_str("(1 + 2) * 3"), Some("9".to_string()));
        assert_eq!(eval_str("10 / 2"), Some("5".to_string()));
        assert_eq!(eval_str("10 / 4"), Some("2.5".to_string()));
        assert_eq!(eval_str("10 % 3"), Some("1".to_string()));
        assert_eq!(eval_str("2 ^ 10"), Some("1024".to_string()));
        assert_eq!(eval_str("2 ^ 3 ^ 2"), Some("512".to_string()));
        assert_eq!(eval_str("-2 ^ 2"), Some("-4".to_string()));
        assert_eq!(eval_str("(-2) ^ 2"), Some("4".to_string()));
        assert_eq!(eval_str("2 ^ -3"), Some("0.125".to_string()));
        assert_eq!(eval_str("0.1 + 0.2"), Some("0.3".to_string()));
        assert_eq!(eval_str(".5 + .5"), Some("1".to_string()));
        assert_eq!(eval_str("= 42"), Some("42".to_string()));
        assert_eq!(eval_str("(42)"), Some("42".to_string()));
        assert_eq!(eval_str("-5 + 5"), Some("0".to_string()));
        assert_eq!(eval_str("5 * -3"), Some("-15".to_string()));
    }

    #[test]
    fn ignores_plain_numbers_and_invalid_or_non_finite_inputs() {
        assert_eq!(eval_str("2024"), None);
        assert_eq!(eval_str("-2024"), None);
        assert_eq!(eval_str("3.14"), None);
        assert_eq!(eval_str(""), None);
        assert_eq!(eval_str("   "), None);
        assert_eq!(eval_str("1 / 0"), None);
        assert_eq!(eval_str("10 % 0"), None);
        assert_eq!(eval_str("(-1) ^ 0.5"), None);
        assert_eq!(eval_str("10 ^ 400"), None);
        assert_eq!(eval_str("((1 + 2)"), None);
        assert_eq!(eval_str("1 + 2)"), None);
        assert_eq!(eval_str("1 +"), None);
        assert_eq!(eval_str("1..2 + 3"), None);
        assert_eq!(eval_str("safari + 1"), None);
        assert_eq!(eval_str("1 + 2 3"), None);

        // Deeply nested parentheses must reject cleanly without stack overflow.
        let deep = format!("{}1{}", "(".repeat(100), ")".repeat(100));
        assert_eq!(eval_str(&deep), None);
    }
}
