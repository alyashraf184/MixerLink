//! Comparing version numbers such as `1.36.8`.

use std::cmp::Ordering;

/// A version split into numbers. `1.3` and `1.3.0.0` are equal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    numbers: Vec<u64>,
    /// Whatever follows the numbers, e.g. `beta 2`.
    suffix: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Difference {
    Same,
    Minor,
    Major,
}

impl Version {
    /// `None` when the text does not start with a number.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().to_lowercase();
        let mut rest = text.strip_prefix('v').unwrap_or(&text);
        let mut numbers = Vec::new();
        loop {
            let end = rest
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(rest.len());
            let (digits, tail) = rest.split_at_checked(end)?;
            numbers.push(digits.parse().ok()?);
            rest = tail;
            match tail.strip_prefix('.') {
                Some(next) if next.starts_with(|c: char| c.is_ascii_digit()) => rest = next,
                _ => break,
            }
        }
        while numbers.last() == Some(&0) {
            numbers.pop();
        }
        Some(Self {
            numbers,
            suffix: rest.trim().to_owned(),
        })
    }

    #[must_use]
    pub fn major(&self) -> u64 {
        self.numbers.first().copied().unwrap_or(0)
    }

    #[must_use]
    pub fn difference(&self, other: &Self) -> Difference {
        if self == other {
            Difference::Same
        } else if self.major() == other.major() {
            Difference::Minor
        } else {
            Difference::Major
        }
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.numbers
            .cmp(&other.numbers)
            .then_with(|| self.suffix.cmp(&other.suffix))
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn difference(a: &str, b: &str) -> Difference {
        Version::parse(a)
            .unwrap()
            .difference(&Version::parse(b).unwrap())
    }

    #[test]
    fn compares_numbers_not_text() {
        assert_eq!(difference("1.3", "v1.3.0.0"), Difference::Same);
        assert_eq!(difference("1.36.1", "1.36.8"), Difference::Minor);
        assert_eq!(difference("1.9", "2.0"), Difference::Major);
        assert_eq!(difference("1.2", "1.2 beta"), Difference::Minor);
        assert!(Version::parse("1.10") > Version::parse("1.9"));
    }

    #[test]
    fn rejects_text_without_numbers() {
        for bad in ["", "beta", ".", "v", "99999999999999999999999"] {
            assert_eq!(Version::parse(bad), None, "{bad}");
        }
    }
}
