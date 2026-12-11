//! Evaluates calculator expressions such as `sqrt(2)^2` and `2pi + 1`.

use std::f64::consts::{E, PI, TAU};

// Limit input length and recursion depth to prevent stack overflow on pasted input.
const MAX_LEN: usize = 256;
const MAX_DEPTH: usize = 64;

/// Rejects plain numbers and invalid expressions so app names such as
/// "7-Zip" do not produce calculator results.
pub fn evaluate(input: &str) -> Option<f64> {
    evaluate_grouped(input, grouping_mark)
}

/// The mark Windows' regional settings group digits with, such as `,` in
/// English (US) or `.` in German. Read for each expression so a change in
/// Settings applies at once.
fn grouping_mark() -> char {
    use windows::Win32::Globalization::{GetLocaleInfoEx, LOCALE_STHOUSAND};
    let mut buffer = [0u16; 8];
    let len = unsafe { GetLocaleInfoEx(windows::core::PCWSTR::null(), LOCALE_STHOUSAND, Some(&mut buffer)) };
    let text = buffer.get(..(len.max(1) - 1) as usize).unwrap_or_default();
    char::decode_utf16(text.iter().copied())
        .next()
        .and_then(Result::ok)
        .unwrap_or(',')
}

/// `group` is asked for the grouping mark only once the input looks like
/// math, so a keystroke in an ordinary search asks Windows nothing.
fn evaluate_grouped(input: &str, group: impl FnOnce() -> char) -> Option<f64> {
    let s = input.trim();
    if s.len() > MAX_LEN {
        return None;
    }
    let has_operator = s.chars().any(|c| "+-*/%^()×÷".contains(c));
    let has_digit = s.chars().any(|c| c.is_ascii_digit());
    let allowed = s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c.is_whitespace() || "+-*/%^().,×÷".contains(c));
    if !has_operator || !has_digit || !allowed {
        return None;
    }

    let chars = s
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| match c {
            '×' => '*',
            '÷' => '/',
            c => c,
        })
        .collect();
    let mut parser = Parser {
        chars,
        pos: 0,
        depth: 0,
        group: group(),
    };
    let value = parser.expr()?;
    (parser.pos == parser.chars.len() && value.is_finite()).then_some(value)
}

/// Rounds floating-point artifacts such as `0.30000000000000004` for display
/// and copying. Integers with an absolute value below 1e15 have no decimal point.
pub fn format(value: f64) -> String {
    if value == 0.0 {
        return "0".into();
    }
    if value.fract() == 0.0 && value.abs() < 1e15 {
        return format!("{}", value as i64);
    }
    if value.abs() >= 1e15 || value.abs() < 1e-9 {
        return format!("{value:e}");
    }
    let s = format!("{value:.12}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
    depth: usize,
    /// Windows' digit-grouping mark.
    group: char,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    /// Counts recursive calls to stop parsing at `MAX_DEPTH`.
    fn nested(&mut self, f: impl FnOnce(&mut Self) -> Option<f64>) -> Option<f64> {
        if self.depth >= MAX_DEPTH {
            return None;
        }
        self.depth += 1;
        let value = f(self);
        self.depth -= 1;
        value
    }

    fn expr(&mut self) -> Option<f64> {
        self.nested(Self::sum)
    }

    fn sum(&mut self) -> Option<f64> {
        let mut value = self.term()?;
        loop {
            if self.eat('+') {
                value += self.term()?;
            } else if self.eat('-') {
                value -= self.term()?;
            } else {
                return Some(value);
            }
        }
    }

    fn term(&mut self) -> Option<f64> {
        let mut value = self.unary()?;
        loop {
            match self.peek() {
                Some('*') => {
                    self.pos += 1;
                    value *= self.unary()?;
                }
                Some('/') => {
                    self.pos += 1;
                    value /= self.unary()?;
                }
                Some('%') => {
                    self.pos += 1;
                    value %= self.unary()?;
                }
                // Implicit multiplication: `2pi`, `3(4 + 1)`.
                Some(c) if c == '(' || c.is_ascii_alphabetic() => value *= self.power()?,
                _ => return Some(value),
            }
        }
    }

    fn unary(&mut self) -> Option<f64> {
        self.nested(|p| {
            if p.eat('-') {
                Some(-p.unary()?)
            } else if p.eat('+') {
                p.unary()
            } else {
                p.power()
            }
        })
    }

    fn power(&mut self) -> Option<f64> {
        let base = self.primary()?;
        if self.eat('^') {
            Some(base.powf(self.unary()?))
        } else {
            Some(base)
        }
    }

    fn primary(&mut self) -> Option<f64> {
        let c = self.peek()?;
        if c == '(' {
            self.pos += 1;
            let value = self.expr()?;
            // Accept a missing final `)` so results appear while the user types.
            if !self.eat(')') && self.peek().is_some() {
                return None;
            }
            return Some(value);
        }
        if c.is_ascii_digit() || c == '.' || c == ',' {
            let start = self.pos;
            while matches!(self.peek(), Some(c) if c.is_ascii_digit() || c == '.' || c == ',') {
                self.pos += 1;
            }
            let text: String = self.chars[start..self.pos].iter().collect();
            return number(&text, self.group);
        }
        if c.is_ascii_alphabetic() {
            let start = self.pos;
            while matches!(self.peek(), Some(c) if c.is_ascii_alphanumeric()) {
                self.pos += 1;
            }
            let name: String = self.chars[start..self.pos].iter().collect();
            return match name.to_ascii_lowercase().as_str() {
                "pi" => Some(PI),
                "e" => Some(E),
                "tau" => Some(TAU),
                func => {
                    if !self.eat('(') {
                        return None;
                    }
                    let arg = self.expr()?;
                    if !self.eat(')') && self.peek().is_some() {
                        return None;
                    }
                    apply(func, arg)
                }
            };
        }
        None
    }
}

/// Skips Windows' digit-grouping mark and reads the other mark as the
/// decimal point: `2,5` is 25 where `,` groups digits and 2.5 where `.` does.
fn number(text: &str, group: char) -> Option<f64> {
    let number: String = text
        .chars()
        .filter(|&c| c != group)
        .map(|c| if c.is_ascii_digit() { c } else { '.' })
        .collect();
    number.parse().ok()
}

fn apply(func: &str, x: f64) -> Option<f64> {
    Some(match func {
        "sqrt" => x.sqrt(),
        "cbrt" => x.cbrt(),
        "abs" => x.abs(),
        "sin" => x.sin(),
        "cos" => x.cos(),
        "tan" => x.tan(),
        "asin" => x.asin(),
        "acos" => x.acos(),
        "atan" => x.atan(),
        "ln" => x.ln(),
        "log" => x.log10(),
        "log2" => x.log2(),
        "exp" => x.exp(),
        "floor" => x.floor(),
        "ceil" => x.ceil(),
        "round" => x.round(),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As in English (US), where `,` groups digits.
    fn calc(s: &str) -> Option<String> {
        evaluate_grouped(s, || ',').map(format)
    }

    #[test]
    fn evaluates_arithmetic() {
        assert_eq!(calc("1 + 2 * 3").as_deref(), Some("7"));
        assert_eq!(calc("(1 + 2) * 3").as_deref(), Some("9"));
        assert_eq!(calc("10 / 4").as_deref(), Some("2.5"));
        assert_eq!(calc("10 % 3").as_deref(), Some("1"));
        assert_eq!(calc("0.1 + 0.2").as_deref(), Some("0.3"));
        assert_eq!(calc("2 ^ 3 ^ 2").as_deref(), Some("512"));
        assert_eq!(calc("-2 ^ 2").as_deref(), Some("-4"));
        assert_eq!(calc("3 × 4 ÷ 2").as_deref(), Some("6"));
    }

    #[test]
    fn reads_numbers_with_windows_grouping_mark() {
        // `,` groups digits, as in English (US).
        assert_eq!(calc("2,200 + 2").as_deref(), Some("2202"));
        assert_eq!(calc("2,2 + 2").as_deref(), Some("24"));
        assert_eq!(calc("1,234.5 + 1").as_deref(), Some("1235.5"));
        assert_eq!(calc("2.5 * 2").as_deref(), Some("5"));
        assert_eq!(calc("1.5.2 + 1"), None);
        // `.` groups digits, as in German: `,` is the decimal mark.
        let german = |s| evaluate_grouped(s, || '.').map(format);
        assert_eq!(german("2,5 * 2").as_deref(), Some("5"));
        assert_eq!(german("1.234,5 + 1").as_deref(), Some("1235.5"));
        assert_eq!(german("2.200 + 2").as_deref(), Some("2202"));
        // A space groups digits, as in French: both marks are decimal.
        let french = |s| evaluate_grouped(s, || '\u{202F}').map(format);
        assert_eq!(french("2,5 * 2").as_deref(), Some("5"));
        assert_eq!(french("2.5 * 2").as_deref(), Some("5"));
    }

    #[test]
    fn evaluates_functions_constants_and_incomplete_parentheses() {
        assert_eq!(calc("sqrt(16) + 1").as_deref(), Some("5"));
        assert_eq!(calc("2pi + 1").as_deref(), Some("7.28318530718"));
        assert_eq!(calc("3(4 + 1)").as_deref(), Some("15"));
        assert_eq!(calc("(1 + 2").as_deref(), Some("3"));
    }

    #[test]
    fn rejects_non_math() {
        assert_eq!(calc("42"), None);
        assert_eq!(calc("7-zip"), None);
        assert_eq!(calc("c++"), None);
        assert_eq!(calc("notepad"), None);
        assert_eq!(calc("1 / 0"), None);
        assert_eq!(calc("Windows 11 - settings"), None);
        // Text that can't be math is turned away before the grouping mark is read.
        for text in ["notepad", "42", "", "7zip"] {
            assert_eq!(
                evaluate_grouped(text, || panic!("read the grouping mark for {text:?}")),
                None
            );
        }
    }

    #[test]
    fn rejects_excessive_input_length_and_nesting() {
        assert_eq!(calc(&format!("{}1", "-".repeat(200))), None);
        assert_eq!(calc(&format!("{}1{}", "(".repeat(100), ")".repeat(100))), None);
        assert_eq!(calc(&format!("{}1", "-".repeat(10_000))), None);
        assert_eq!(
            calc(&format!("{}1{}", "(".repeat(20), ")".repeat(20))).as_deref(),
            Some("1")
        );
    }
}
