//! A Markdown table copied as Markdown, CSV, HTML or aligned text for chat
//! apps: T3 Code's table Copy menu (`MarkdownTable.tsx`, its
//! `markdown-clipboard.ts` serializers), from the table the chat drew.

use gpui_kit::component::text::TableData;

/// The header row then the body rows, as many cells each as the widest.
fn grid(t: &TableData) -> Vec<Vec<&str>> {
    let rows: Vec<&Vec<String>> = std::iter::once(&t.headers).chain(&t.rows).collect();
    let columns = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    rows.iter().map(|r| (0..columns).map(|c| r.get(c).map_or("", String::as_str)).collect()).collect()
}

/// A column's alignment as the Markdown's delimiter row says (`:-:`, `--:`).
fn aligns(t: &TableData) -> Vec<&'static str> {
    let Some(delimiter) = t.markdown.lines().nth(1) else { return Vec::new() };
    delimiter
        .trim()
        .trim_matches('|')
        .split('|')
        .map(|d| {
            let d = d.trim();
            match (d.starts_with(':'), d.ends_with(':')) {
                (true, true) => "center",
                (false, true) => "right",
                _ => "",
            }
        })
        .collect()
}

pub fn markdown(t: &TableData) -> String {
    t.markdown.clone()
}

/// A field quoted when it holds `"`, a comma, a line break or edge spaces.
fn csv_cell(v: &str) -> String {
    if v.contains(['"', ',', '\n', '\u{2028}', '\u{2029}']) || v != v.trim() {
        format!("\"{}\"", v.replace('"', "\"\""))
    } else {
        v.to_owned()
    }
}

pub fn csv(t: &TableData) -> String {
    grid(t).iter().map(|r| r.iter().map(|c| csv_cell(c)).collect::<Vec<_>>().join(",")).collect::<Vec<_>>().join("\n")
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

pub fn html(t: &TableData) -> String {
    let aligns = aligns(t);
    let cell = |tag: &str, c: usize, text: &str| match aligns.get(c).filter(|a| !a.is_empty()) {
        Some(a) => format!("<{tag} align=\"{a}\">{}</{tag}>", escape_html(text)),
        None => format!("<{tag}>{}</{tag}>", escape_html(text)),
    };
    let rows = grid(t);
    let Some((head, body)) = rows.split_first() else { return String::new() };
    let row = |tag: &str, r: &[&str]| format!("<tr>{}</tr>", r.iter().enumerate().map(|(c, v)| cell(tag, c, v)).collect::<String>());
    let body: String = body.iter().map(|r| row("td", r)).collect();
    format!("<table><thead>{}</thead><tbody>{body}</tbody></table>", row("th", head))
}

/// Columns a cell takes in a monospace font: wide East Asian and emoji
/// characters two, marks none (T3 Code's `monospaceWidth`, near enough).
fn width(s: &str) -> usize {
    s.chars()
        .map(|c| match c as u32 {
            0x300..=0x36f | 0x200b..=0x200f | 0xfe00..=0xfe0e => 0,
            0x1100..=0x115f
            | 0x2e80..=0x3029
            | 0x302e..=0x3098
            | 0x309b..=0xa4cf
            | 0xac00..=0xd7a3
            | 0xf900..=0xfaff
            | 0xfe30..=0xfe4f
            | 0xff00..=0xff60
            | 0xffe0..=0xffe6
            | 0x1f300..=0x1faff
            | 0x20000..=0x3fffd => 2,
            _ => 1,
        })
        .sum()
}

fn pad(text: &str, to: usize, align: &str) -> String {
    let gap = to.saturating_sub(width(text));
    match align {
        "right" => format!("{}{text}", " ".repeat(gap)),
        "center" => format!("{}{text}{}", " ".repeat(gap / 2), " ".repeat(gap - gap / 2)),
        _ => format!("{text}{}", " ".repeat(gap)),
    }
}

/// The table as aligned plain text in a code fence, for apps that show no
/// Markdown tables (T3 Code's "Copy for chat apps").
pub fn for_chat(t: &TableData) -> String {
    let rows = grid(t);
    let Some((head, body)) = rows.split_first() else { return String::new() };
    let aligns = aligns(t);
    let widths: Vec<usize> = (0..head.len()).map(|c| rows.iter().map(|r| width(r[c])).max().unwrap_or(0).max(1)).collect();
    let line = |r: &[&str]| {
        widths
            .iter()
            .enumerate()
            .map(|(c, &w)| pad(r[c], w, aligns.get(c).copied().unwrap_or("")))
            .collect::<Vec<_>>()
            .join("  ")
            .trim_end()
            .to_owned()
    };
    let lines: Vec<String> = std::iter::once(line(head))
        .chain(std::iter::once(widths.iter().map(|&w| "-".repeat(w)).collect::<Vec<_>>().join("  ")))
        .chain(body.iter().map(|r| line(r)))
        .collect();
    let text = lines.join("\n");
    // A fence longer than any run of backticks in it.
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}\n{text}\n{fence}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> TableData {
        TableData {
            headers: vec!["Name".into(), "Count".into()],
            rows: vec![vec!["a, b".into(), "12".into()], vec!["say \"hi\"".into()]],
            markdown: "| Name | Count |\n| :-- | --: |\n| a, b | 12 |\n| say \"hi\" |".into(),
            span: None,
        }
    }

    #[test]
    fn csv_quotes_as_t3_does() {
        assert_eq!(csv(&table()), "Name,Count\n\"a, b\",12\n\"say \"\"hi\"\"\",");
        assert_eq!(csv_cell(" x"), "\" x\"");
    }

    #[test]
    fn html_keeps_the_alignment() {
        assert_eq!(
            html(&table()),
            "<table><thead><tr><th>Name</th><th align=\"right\">Count</th></tr></thead><tbody><tr><td>a, b</td><td align=\"right\">12</td></tr><tr><td>say &quot;hi&quot;</td><td align=\"right\"></td></tr></tbody></table>"
        );
    }

    #[test]
    fn chat_text_lines_up_in_a_fence() {
        assert_eq!(for_chat(&table()), "```\nName      Count\n--------  -----\na, b         12\nsay \"hi\"\n```");
        let wide =
            TableData { headers: vec!["名前".into(), "x".into()], rows: vec![vec!["ab".into(), "y".into()]], ..Default::default() };
        assert_eq!(for_chat(&wide), "```\n名前  x\n----  -\nab    y\n```");
    }
}
