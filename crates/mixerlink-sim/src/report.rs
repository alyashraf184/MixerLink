//! What a run found out, as text for people and as JSON for scripts.

use serde_json::{Value, json};
use std::fmt::Write as _;

/// One thing that had to be true.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub name: String,
    pub passed: bool,
    pub detail: String,
}

/// The result of one command.
#[derive(Debug, Clone)]
pub struct Report {
    pub title: String,
    pub checks: Vec<Check>,
    /// Plain-English lines with measurements.
    pub lines: Vec<String>,
    /// The same measurements for programs.
    pub data: Value,
}

impl Report {
    pub(crate) fn new(title: String) -> Self {
        Self {
            title,
            checks: Vec::new(),
            lines: Vec::new(),
            data: json!({}),
        }
    }

    pub(crate) fn check(&mut self, name: &str, passed: bool, detail: impl Into<String>) {
        self.checks.push(Check {
            name: name.to_owned(),
            passed,
            detail: detail.into(),
        });
    }

    pub(crate) fn line(&mut self, text: impl Into<String>) {
        self.lines.push(text.into());
    }

    pub(crate) fn set(&mut self, name: &str, value: Value) {
        if let Some(map) = self.data.as_object_mut() {
            map.insert(name.to_owned(), value);
        }
    }

    /// A run without a single check proves nothing, so it does not pass.
    #[must_use]
    pub fn passed(&self) -> bool {
        !self.checks.is_empty() && self.checks.iter().all(|c| c.passed)
    }

    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = format!("{}\n\n", self.title);
        for check in &self.checks {
            let mark = if check.passed { "ok  " } else { "FAIL" };
            // Writing to a String cannot fail.
            let _ = writeln!(out, "  [{mark}] {}", check.name);
            if !check.detail.is_empty() {
                for line in check.detail.lines() {
                    let _ = writeln!(out, "         {line}");
                }
            }
        }
        out.push('\n');
        for line in &self.lines {
            let _ = writeln!(out, "  {line}");
        }
        let failed = self.checks.iter().filter(|c| !c.passed).count();
        let _ = if self.passed() {
            writeln!(out, "\nRESULT: passed, all {} checks.", self.checks.len())
        } else {
            writeln!(
                out,
                "\nRESULT: FAILED, {failed} of {} checks.",
                self.checks.len()
            )
        };
        out
    }

    #[must_use]
    pub fn to_json(&self) -> Value {
        let checks: Vec<Value> = self
            .checks
            .iter()
            .map(|c| json!({"name": c.name, "passed": c.passed, "detail": c.detail}))
            .collect();
        let mut out = json!({"passed": self.passed(), "checks": checks});
        if let (Some(out), Some(data)) = (out.as_object_mut(), self.data.as_object()) {
            out.extend(data.clone());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_failed_check_fails_the_run() {
        let mut report = Report::new("Test".into());
        assert!(!report.passed(), "nothing was checked yet");
        report.check("a", true, "");
        assert!(report.passed());
        report.check("b", false, "why");
        assert!(!report.passed());
        assert!(report.to_text().contains("FAILED, 1 of 2"));
        assert_eq!(report.to_json()["passed"], false);
    }
}
