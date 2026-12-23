//! Saving the comparison as Markdown or JSON.

use mixerlink_proto::compat::{CompatReport, PeerCell, Severity};
use std::fmt::Write;

const MAX_CELL_CHARS: usize = 1000;

/// Makes text from other people harmless inside a Markdown table: no new columns or lines, no
/// HTML, no links, no formatting.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut previous = ' ';
    let mut chars = text.chars().take(MAX_CELL_CHARS).peekable();
    while let Some(c) = chars.next() {
        let before_space = chars.peek().is_none_or(|next| next.is_whitespace());
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            c if mixerlink_proto::text::is_forbidden_char(c) => out.push(' '),
            '\\' | '`' | '*' | '_' | '[' | ']' | '(' | ')' | '|' | '~' | '!' | '#' | '@' | '$' => {
                out.push('\\');
                out.push(c);
            }
            // Stops viewers from turning `www.example.com` or `http://...` into a link, while
            // version numbers and ordinary sentences stay readable.
            '.' if previous.is_alphabetic() && !before_space => out.push_str("\\."),
            ':' if !before_space => out.push_str("\\:"),
            c => out.push(c),
        }
        previous = c;
    }
    out
}

fn cell(cell: &PeerCell) -> String {
    if cell.installed.is_empty() {
        return "not installed".to_owned();
    }
    let parts: Vec<String> = cell
        .installed
        .iter()
        .take(8)
        .map(|(format, version)| match version {
            Some(version) => format!("{} {}", format.label(), escape(version)),
            None => format!("{} (version unknown)", format.label()),
        })
        .collect();
    parts.join(", ")
}

const fn severity(s: Severity) -> &'static str {
    match s {
        Severity::Info => "Info",
        Severity::Warning => "Warning",
        Severity::Problem => "Problem",
    }
}

const fn yes_no(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "yes",
        Some(false) => "no",
        None => "unknown",
    }
}

/// The report as a Markdown document.
#[must_use]
pub fn to_markdown(report: &CompatReport) -> String {
    let mut out = String::from("# MixerLink compatibility report\n\n");
    // Writing to a String cannot fail, so the results are ignored.
    let _ = writeln!(
        out,
        "- Same FL Studio version: {}\n- Same sample rate: {}\n\
         - FL Studio plugins everybody has: {}%\n- Other plugins everybody has: {}%",
        yes_no(report.fl_versions_match),
        yes_no(report.sample_rates_match),
        report.native_ready_percent,
        report.third_party_ready_percent
    );
    if !report.alerts.is_empty() {
        out.push_str("\n## Things to know\n\n");
        for alert in &report.alerts {
            let label = severity(alert.severity);
            let _ = writeln!(out, "- **{label}:** {}", escape(&alert.message));
        }
    }
    out.push_str("\n## Plugins\n\n| Plugin | Vendor | Status |");
    for (_, name) in &report.peers {
        let _ = write!(out, " {} |", escape(name));
    }
    out.push_str("\n|---|---|---|");
    out.push_str(&"---|".repeat(report.peers.len()));
    out.push('\n');
    for row in &report.rows {
        let _ = write!(
            out,
            "| {} | {} | {} |",
            escape(&row.name),
            escape(row.vendor.as_deref().unwrap_or("")),
            row.status.label()
        );
        for peer in &row.cells {
            let _ = write!(out, " {} |", cell(peer));
        }
        out.push('\n');
    }
    out
}

/// The report as readable JSON.
pub fn to_json(report: &CompatReport) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(report)
}
