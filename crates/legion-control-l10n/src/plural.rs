//! The `Plural-Forms:` header of a PO file: a C expression that turns a number into the index of
//! its form. It is evaluated when the app is built; the app only looks the result up.

/// How many numbers [`Plurals::table`] covers. The rules look at a number itself only while it is
/// small, and at its last two digits from then on.
pub const TABLE: usize = 200;

#[derive(Debug, PartialEq, Eq)]
pub struct Plurals {
    /// The number of forms.
    pub count: usize,
    expression: Vec<u8>,
}

impl Plurals {
    /// `nplurals=2; plural=(n != 1);`
    pub fn parse(header: &str) -> Result<Self, String> {
        let bad = || format!("bad Plural-Forms: {header}");
        let field = |name: &str| {
            header.split(';').find_map(|part| {
                let (key, value) = part.split_once('=')?;
                (key.trim() == name).then(|| value.trim())
            })
        };
        let count = field("nplurals")
            .and_then(|n| n.parse().ok())
            .ok_or_else(bad)?;
        let expression = field("plural").ok_or_else(bad)?;
        let rule = Self {
            count,
            expression: expression
                .bytes()
                .filter(|b| !b.is_ascii_whitespace())
                .collect(),
        };
        for n in 0..5 * TABLE as u64 {
            let form = rule.evaluate(n).ok_or_else(bad)?;
            if form >= count as u64 || rule.evaluate(short(n)) != Some(form) {
                return Err(bad());
            }
        }
        Ok(rule)
    }

    pub fn form(&self, n: u64) -> usize {
        self.evaluate(n).unwrap_or(0) as usize
    }

    /// The form of every number below [`TABLE`].
    pub fn table(&self) -> Vec<u8> {
        (0..TABLE as u64).map(|n| self.form(n) as u8).collect()
    }

    /// Whether only one number takes `form`: such a text may do without the number ("a game").
    pub fn is_single(&self, form: usize) -> bool {
        self.table()
            .iter()
            .filter(|&&f| usize::from(f) == form)
            .count()
            == 1
    }

    fn evaluate(&self, n: u64) -> Option<u64> {
        let mut rest = Parser {
            text: &self.expression,
            n,
        };
        let value = rest.choice()?;
        rest.text.is_empty().then_some(value)
    }
}

/// The number below [`TABLE`] that takes the same form.
fn short(n: u64) -> u64 {
    if n < TABLE as u64 { n } else { 100 + n % 100 }
}

/// Evaluates while it reads; both sides of a choice are read.
struct Parser<'a> {
    text: &'a [u8],
    n: u64,
}

/// Operators by how strongly they bind, the weakest first; a longer one before its prefix.
const OPERATORS: [&[&str]; 5] = [
    &["||"],
    &["&&"],
    &["==", "!="],
    &["<=", ">=", "<", ">"],
    &["%"],
];

impl Parser<'_> {
    fn take(&mut self, token: &str) -> bool {
        let found = self.text.starts_with(token.as_bytes());
        if found {
            self.text = &self.text[token.len()..];
        }
        found
    }

    fn choice(&mut self) -> Option<u64> {
        let condition = self.binary(0)?;
        if !self.take("?") {
            return Some(condition);
        }
        let yes = self.choice()?;
        if !self.take(":") {
            return None;
        }
        let no = self.choice()?;
        Some(if condition != 0 { yes } else { no })
    }

    fn binary(&mut self, level: usize) -> Option<u64> {
        let Some(operators) = OPERATORS.get(level) else {
            return self.value();
        };
        let mut left = self.binary(level + 1)?;
        while let Some(operator) = operators.iter().find(|o| self.take(o)) {
            let right = self.binary(level + 1)?;
            left = match *operator {
                "||" => u64::from(left != 0 || right != 0),
                "&&" => u64::from(left != 0 && right != 0),
                "==" => u64::from(left == right),
                "!=" => u64::from(left != right),
                "<=" => u64::from(left <= right),
                ">=" => u64::from(left >= right),
                "<" => u64::from(left < right),
                ">" => u64::from(left > right),
                _ => left.checked_rem(right)?,
            };
        }
        Some(left)
    }

    fn value(&mut self) -> Option<u64> {
        if self.take("(") {
            let value = self.choice()?;
            return self.take(")").then_some(value);
        }
        if self.take("n") {
            return Some(self.n);
        }
        let digits = self.text.iter().take_while(|b| b.is_ascii_digit()).count();
        let (number, rest) = self.text.split_at(digits);
        self.text = rest;
        std::str::from_utf8(number).ok()?.parse().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_expression() {
        let one = Plurals::parse("nplurals=2; plural=(n != 1);").unwrap();
        assert_eq!(
            (one.count, one.form(0), one.form(1), one.form(7)),
            (2, 1, 0, 1)
        );
        assert!(one.is_single(0) && !one.is_single(1));
        // Written differently by another tool, the same rule.
        let other = Plurals::parse("nplurals=2; plural=n==1?0:1").unwrap();
        assert_eq!(one.table(), other.table());
        for bad in [
            "",
            "nplurals=2; plural=",
            "nplurals=2; plural=(n != 1",
            "nplurals=2; plural=n",
            "nplurals=2; plural=m != 1",
            "nplurals=2; plural=n%0",
        ] {
            assert!(Plurals::parse(bad).is_err(), "{bad}");
        }
    }
}
