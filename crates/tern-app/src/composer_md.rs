//! The message box's Markdown keys (T3 Code's rich composer, on plain
//! text): Enter goes on with a list, a quote or a code block instead of
//! sending, an opening fence gets its closing one, and Tab indents a list
//! item or a code line. Each returns the edit to make, or None for the
//! key's own meaning.

use std::ops::Range;

/// Replace `range` with `text`, then put the cursor at `cursor` (in the
/// text after the edit).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    pub range: Range<usize>,
    pub text: String,
    pub cursor: usize,
}

/// The indent of a level in a list or a code block, as T3 Code's.
const INDENT: &str = "  ";

/// Where the line holding `at` starts and ends.
fn line_at(text: &str, at: usize) -> Range<usize> {
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    start..end
}

fn indent_of(line: &str) -> &str {
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

/// A fence line's marker (three or more backticks or tildes, after at
/// most three spaces) and what follows it.
fn fence(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let ch = trimmed.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let n = trimmed.chars().take_while(|c| *c == ch).count();
    (n >= 3).then(|| trimmed.split_at(n))
}

/// The fence of the code block the line starting at `start` is in, if any
/// (the lines before it open one and don't close it).
fn open_fence(text: &str, start: usize) -> Option<String> {
    let mut open: Option<String> = None;
    for line in text[..start].lines() {
        match (&open, fence(line)) {
            (None, Some((marker, _))) => open = Some(marker.to_owned()),
            // A closing fence: as long as the opening one, nothing after it.
            (Some(o), Some((marker, rest))) if marker.starts_with(o.as_str()) && rest.trim().is_empty() => open = None,
            _ => {},
        }
    }
    open
}

/// The fenced code blocks of `text`: the bytes of each one's code (an
/// unclosed one runs to the end) and the first word of its info string,
/// the language (T3 Code's composer colors their code).
pub fn code_blocks(text: &str) -> Vec<(Range<usize>, &str)> {
    let mut out = Vec::new();
    let mut open: Option<(String, usize, &str)> = None;
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let start = at;
        at += line.len();
        let bare = line.trim_end_matches(['\n', '\r']);
        match (&open, fence(bare)) {
            (None, Some((marker, info))) if !info.contains(marker.chars().next().unwrap_or('`')) => {
                let lang = info.split_whitespace().next().unwrap_or("");
                open = Some((marker.to_owned(), at, lang));
            },
            (Some((o, _, _)), Some((marker, rest))) if marker.starts_with(o.as_str()) && rest.trim().is_empty() => {
                if let Some((_, from, lang)) = open.take() {
                    out.push((from..start, lang));
                }
            },
            _ => {},
        }
    }
    if let Some((_, from, lang)) = open {
        out.push((from..text.len(), lang));
    }
    out.retain(|(r, _)| !r.is_empty());
    out
}

/// A list item's marker, as T3 Code's `parseListMarker` reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind<'a> {
    /// `3.` or `3)`, maybe with a task box after it.
    Ordered {
        number: &'a str,
        delim: char,
        task: bool,
    },
    /// `- [ ]`.
    Task {
        bullet: char,
    },
    Bullet {
        bullet: char,
    },
}

#[derive(Debug, Clone, Copy)]
struct Marker<'a> {
    indent: &'a str,
    kind: Kind<'a>,
    /// The spaces after it ("" when the line ends there).
    space: &'a str,
    /// Where its words start in the line (bytes).
    end: usize,
    /// The column a nested item must reach to belong to it.
    column: usize,
}

/// CommonMark's longest ordered marker: nine digits.
const MAX_ORDERED: u64 = 999_999_999;

/// Columns `s`'s leading spaces and tabs take, from column `from` (a tab
/// goes to the next stop of four).
fn width(s: &str, from: usize) -> usize {
    let mut col = from;
    for c in s.chars() {
        match c {
            ' ' => col += 1,
            '\t' => col += 4 - col % 4,
            _ => break,
        }
    }
    col - from
}

/// The column a marker's words start at: 1 to 4 columns of padding after
/// it; wider padding is code, so one past the marker.
fn content_column(indent: &str, marker_width: usize, padding: &str) -> usize {
    let end = width(indent, 0) + marker_width;
    let space = width(padding, end);
    end + if (1..=4).contains(&space) { space } else { 1 }
}

/// What follows a marker: its spaces and tabs, or the rest when only
/// white space is left (`(?:[ \t]+)|\s*$`).
fn gap(rest: &str) -> Option<&str> {
    let n = rest.len() - rest.trim_start_matches([' ', '\t']).len();
    if n > 0 {
        Some(&rest[..n])
    } else if rest.trim().is_empty() {
        Some(rest)
    } else {
        None
    }
}

/// A task box after a marker: its length and the gap after it.
fn checkbox(rest: &str) -> Option<(usize, &str)> {
    let boxed = ["[ ]", "[x]", "[X]"].into_iter().find(|b| rest.starts_with(b))?;
    let space = gap(&rest[boxed.len()..])?;
    Some((boxed.len() + space.len(), space))
}

fn marker(line: &str) -> Option<Marker<'_>> {
    let indent = indent_of(line);
    let rest = &line[indent.len()..];
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if (1..=9).contains(&digits)
        && let Some(delim) = rest[digits..].chars().next().filter(|c| *c == '.' || *c == ')')
        && let Some(space) = gap(&rest[digits + 1..])
    {
        let after = digits + 1 + space.len();
        let boxed = if space.is_empty() { None } else { checkbox(&rest[after..]) };
        return Some(Marker {
            indent,
            kind: Kind::Ordered { number: &rest[..digits], delim, task: boxed.is_some() },
            space: boxed.map_or(space, |b| b.1),
            end: indent.len() + after + boxed.map_or(0, |b| b.0),
            column: content_column(indent, digits + 1, space),
        });
    }
    let bullet = rest.chars().next().filter(|c| matches!(c, '-' | '*' | '+'))?;
    let after = &rest[1..];
    // The box is the item's words, so a task's words start after its bullet.
    let pad = after.len() - after.trim_start_matches([' ', '\t']).len();
    if (1..=4).contains(&pad)
        && width(&after[..pad], width(indent, 0) + 1) <= 4
        && let Some((len, space)) = checkbox(&after[pad..])
    {
        return Some(Marker {
            indent,
            kind: Kind::Task { bullet },
            space,
            end: indent.len() + 1 + pad + len,
            column: content_column(indent, 1, &after[..pad]),
        });
    }
    let space = gap(after)?;
    Some(Marker {
        indent,
        kind: Kind::Bullet { bullet },
        space,
        end: indent.len() + 1 + space.len(),
        column: content_column(indent, 1, space),
    })
}

/// The ordered marker after `number`: one more, as wide when it had
/// leading zeros; it stays at nine digits.
fn next_number(number: &str) -> String {
    let next = number.parse::<u64>().map_or(1, |n| n + 1);
    let next = format!("{next:0w$}", w = number.len());
    if next.len() <= 9 { next } else { number.to_owned() }
}

/// What starts the item after one with marker `m`.
fn next_marker(m: &Marker) -> String {
    match m.kind {
        Kind::Ordered { number, delim, task } => format!("{}{}{delim} {}", m.indent, next_number(number), if task { "[ ] " } else { "" }),
        Kind::Task { bullet } => format!("{}{bullet} [ ] ", m.indent),
        Kind::Bullet { bullet } => format!("{}{bullet} ", m.indent),
    }
}

/// The list items right above the line starting at `start`, nearest first,
/// up to the first line that is none.
fn markers_above(text: &str, mut start: usize) -> impl Iterator<Item = Marker<'_>> {
    std::iter::from_fn(move || {
        if start == 0 {
            return None;
        }
        let end = start - 1;
        start = text[..end].rfind('\n').map_or(0, |i| i + 1);
        marker(&text[start..end])
    })
}

/// The item `m` (on the line starting at `start`) is nested in.
fn parent_marker<'a>(text: &'a str, start: usize, m: &Marker) -> Option<Marker<'a>> {
    let w = width(m.indent, 0);
    markers_above(text, start).find(|above| width(above.indent, 0) < w)
}

/// The number item `m` takes as it is nested after `previous` (its new
/// sibling above): the next of it, or 1. Its length in the line, and it.
fn nested_number(m: &Marker, previous: Option<&Marker>) -> (usize, String) {
    let Kind::Ordered { number, delim, .. } = m.kind else { return (0, String::new()) };
    let text = match previous.map(|p| p.kind) {
        Some(Kind::Ordered { number: prev, delim: d, .. }) if d == delim => next_number(prev),
        _ => "1".to_owned(),
    };
    (number.len(), text)
}

/// The ordered items after the line ending at `after` that are siblings of
/// `m`, numbered from `expected` (T3 Code's `renumberFollowingItems`):
/// where the changed text ends, and what it is from `after` there. Lines
/// nested in an item whose marker got wider or narrower move with it.
fn renumber(text: &str, after: usize, m: &Marker, mut expected: u64) -> Option<(usize, String)> {
    let Kind::Ordered { delim, .. } = m.kind else { return None };
    let base = width(m.indent, 0);
    let mut out = String::new();
    // The content columns before the change, and how far each moved.
    let mut parents: Vec<(usize, isize)> = Vec::new();
    let (mut pos, mut copied) = (after, after);
    while pos < text.len() && expected <= MAX_ORDERED {
        let start = pos + 1;
        let end = text[start..].find('\n').map_or(text.len(), |i| start + i);
        pos = end;
        let line = &text[start..end];
        let w = width(line, 0);
        if line.trim().is_empty() || w < base {
            break;
        }
        while parents.last().is_some_and(|p| p.0 > w) {
            parents.pop();
        }
        if w > base {
            let Some(&(_, shift)) = parents.last().filter(|p| p.1 != 0) else { continue };
            let indent = indent_of(line);
            let moved = " ".repeat(w.saturating_add_signed(shift));
            out.push_str(&text[copied..start]);
            out.push_str(&moved);
            copied = start + indent.len();
            if let Some(child) = marker(line)
                && let Some(now) = marker(&format!("{moved}{}", &line[indent.len()..]))
            {
                parents.push((child.column, now.column as isize - child.column as isize));
            }
            continue;
        }
        let Some(item) = marker(line) else { break };
        let Kind::Ordered { number, delim: d, .. } = item.kind else { break };
        if d != delim {
            break;
        }
        let at = start + item.indent.len();
        let now = if number.starts_with('0') { format!("{expected:0w$}", w = number.len()) } else { expected.to_string() };
        if now != number {
            out.push_str(&text[copied..at]);
            out.push_str(&now);
            copied = at + number.len();
            if now.len() != number.len()
                && let Some(moved) = marker(&format!("{}{now}{}", item.indent, &text[copied..end]))
            {
                parents.push((item.column, moved.column as isize - item.column as isize));
            }
        }
        expected += 1;
    }
    (!out.is_empty()).then_some((copied, out))
}

/// An edit replacing `range.start..replaced` with `replacement`, then the
/// rest of the line, then `following` (a renumbering) when there is one.
fn with_following(
    line: Range<usize>,
    text: &str,
    replaced: usize,
    replacement: String,
    following: Option<(usize, String)>,
    cursor: usize,
) -> Edit {
    match following {
        Some((end, after)) => Edit { range: line.start..end, text: replacement + &text[replaced..line.end] + &after, cursor },
        None => Edit { range: line.start..replaced, text: replacement, cursor },
    }
}

/// The number an ordered marker says.
fn number_of(m: &Marker) -> u64 {
    match m.kind {
        Kind::Ordered { number, .. } => number.parse().unwrap_or(0),
        _ => 0,
    }
}

/// Enter at `at` with nothing selected.
pub fn enter(text: &str, at: usize) -> Option<Edit> {
    let line = line_at(text, at);
    let here = &text[line.clone()];
    let at_end = at == line.end;
    let indent = indent_of(here);

    if let Some(open) = open_fence(text, line.start) {
        // The closing fence: out of the block (T3 Code's
        // `exitCodeBlockOnClosingFence`); in it, the next line keeps the
        // indent (`indentedNewlineInCodeBlock`).
        let closing = fence(here).is_some_and(|(m, rest)| m.starts_with(open.as_str()) && rest.trim().is_empty());
        let insert = if closing && at_end { "\n".to_owned() } else { format!("\n{}", indent_of(&here[..at - line.start])) };
        return Some(Edit { range: at..at, cursor: at + insert.len(), text: insert });
    }
    // An opening fence (```rust): the block, closed, the cursor in it
    // (`convertCodeFenceOnEnter`).
    if let Some((marker, info)) = fence(here)
        && at_end
        && !info.contains(marker.chars().next().unwrap_or('`'))
    {
        let insert = format!("\n{indent}\n{indent}{marker}");
        return Some(Edit { range: at..at, cursor: at + 1 + indent.len(), text: insert });
    }
    if let Some(m) = marker(here).filter(|m| !m.space.is_empty()) {
        let body = line.start + m.end;
        if at < body {
            return None;
        }
        if text[body..line.end].trim().is_empty() {
            // An empty item ends its list: a nested one becomes its
            // parent's next item, one at the left loses its marker (T3
            // Code's lift); the parent's later items are renumbered.
            let parent = parent_marker(text, line.start, &m);
            let replacement = parent.as_ref().map(next_marker).unwrap_or_default();
            let cursor = line.start + replacement.len();
            let following = parent.as_ref().and_then(|p| renumber(text, line.end, p, number_of(p) + 2));
            return Some(with_following(line.start..line.end, text, at.max(body), replacement, following, cursor));
        }
        let insert = format!("\n{}", next_marker(&m));
        let cursor = at + insert.len();
        // The later items of an ordered list move up a number.
        if let Some((end, after)) = renumber(text, line.end, &m, number_of(&m) + 2) {
            return Some(Edit { range: at..end, text: insert + &text[at..line.end] + &after, cursor });
        }
        return Some(Edit { range: at..at, cursor, text: insert });
    }
    // A quote goes on; an empty quote line ends it.
    let rest = &here[indent.len()..];
    if rest.starts_with('>') {
        let marks = rest.chars().take_while(|c| *c == '>' || *c == ' ').count();
        let prefix = &here[..indent.len() + marks];
        if at < line.start + prefix.len() {
            return None;
        }
        if here[prefix.len()..].trim().is_empty() && at_end {
            return Some(Edit { range: line.clone(), text: String::new(), cursor: line.start });
        }
        let prefix = if prefix.ends_with(' ') { prefix.to_owned() } else { format!("{prefix} ") };
        let insert = format!("\n{prefix}");
        return Some(Edit { range: at..at, cursor: at + insert.len(), text: insert });
    }
    None
}

/// Tab (Shift-Tab: `out`) at `at` with nothing selected: a list item or a
/// line in a code block moves a level in or out.
pub fn tab(text: &str, at: usize, out: bool) -> Option<Edit> {
    let line = line_at(text, at);
    let here = &text[line.clone()];
    let in_code = open_fence(text, line.start).is_some() && fence(here).is_none();
    if !in_code && let Some(m) = marker(here) {
        return Some(if out { outdent(text, line, at, &m) } else { indent(text, line, at, &m) });
    }
    if !in_code {
        return None;
    }
    if !out {
        return Some(Edit { range: line.start..line.start, text: INDENT.to_owned(), cursor: at + INDENT.len() });
    }
    let indent = indent_of(here);
    let cut = if indent.ends_with('\t') { 1 } else { indent.len().min(INDENT.len()) };
    Some(Edit { range: line.start..line.start + cut, text: String::new(), cursor: at.saturating_sub(cut).max(line.start) })
}

/// Where the cursor goes when `line.start..replaced` became `replacement`.
fn moved_cursor(line: &Range<usize>, at: usize, replaced: usize, indent: usize, replacement: usize) -> usize {
    if at < replaced { line.start + indent } else { at - replaced + line.start + replacement }
}

/// Item `m` nests in the sibling above it, at that one's words (or as its
/// earlier nested items are), numbered after them; its later siblings move
/// up a number (T3 Code's `indentListLine`). With none above, two spaces.
fn indent(text: &str, line: Range<usize>, at: usize, m: &Marker) -> Edit {
    let w = width(m.indent, 0);
    let mut previous: Option<Marker> = None;
    for above in markers_above(text, line.start) {
        let aw = width(above.indent, 0);
        if aw < w {
            break;
        }
        if aw > w {
            if previous.is_none_or(|p| aw < width(p.indent, 0)) {
                previous = Some(above);
            }
            continue;
        }
        let indent = match &previous {
            Some(p) => p.indent.to_owned(),
            None => format!("{}{}", above.indent, " ".repeat(above.column - aw)),
        };
        let (len, number) = nested_number(m, previous.as_ref());
        let replaced = line.start + m.indent.len() + len;
        let cursor = moved_cursor(&line, at, replaced, indent.len(), indent.len() + number.len());
        let following = renumber(text, line.end, m, number_of(m));
        return with_following(line, text, replaced, indent + &number, following, cursor);
    }
    Edit { range: line.start..line.start, text: INDENT.to_owned(), cursor: at + INDENT.len() }
}

/// Item `m` moves out to its parent's level, numbered after it; its later
/// siblings now nest under it, numbered from 1 (T3 Code's
/// `outdentListLine`). At the left it stays.
fn outdent(text: &str, line: Range<usize>, at: usize, m: &Marker) -> Edit {
    if m.indent.is_empty() {
        return Edit { range: at..at, text: String::new(), cursor: at };
    }
    let parent = parent_marker(text, line.start, m);
    // With no parent above, one step of Tab's two spaces back.
    let indent = match &parent {
        Some(p) => p.indent.to_owned(),
        None => {
            let cut = if m.indent.starts_with('\t') { 1 } else { m.indent.bytes().take_while(|b| *b == b' ').count().min(2) };
            m.indent[cut..].to_owned()
        },
    };
    let continues = matches!(
        (parent.map(|p| p.kind), m.kind),
        (Some(Kind::Ordered { delim: a, .. }), Kind::Ordered { delim: b, .. }) if a == b
    );
    let (len, number) = if continues { nested_number(m, parent.as_ref()) } else { (0, String::new()) };
    let replaced = line.start + m.indent.len() + len;
    let cursor = moved_cursor(&line, at, replaced, indent.len(), indent.len() + number.len());
    let following = if continues {
        let parent = parent.as_ref().expect("an ordered parent");
        let renumbered = renumber(text, line.end, parent, number_of(parent) + 2);
        let left = renumber(text, line.end, m, 1);
        match (left, renumbered) {
            // The parent's renumbering skips those deeper lines: its own
            // changes start after them.
            (Some((lend, ltext)), Some((rend, rtext))) => match rtext.get(lend - line.end..) {
                Some(rest) => Some((rend, ltext + rest)),
                None => Some((lend, ltext)),
            },
            (l, r) => l.or(r),
        }
    } else {
        None
    };
    with_following(line, text, replaced, indent + &number, following, cursor)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `text` with `|` for the cursor, after Enter: None, or the text with its cursor.
    fn enter_at(text: &str) -> Option<String> {
        let at = text.find('|').unwrap();
        let text = text.replacen('|', "", 1);
        enter(&text, at).map(|e| apply(&text, &e))
    }

    fn tab_at(text: &str, out: bool) -> Option<String> {
        let at = text.find('|').unwrap();
        let text = text.replacen('|', "", 1);
        tab(&text, at, out).map(|e| apply(&text, &e))
    }

    fn apply(text: &str, e: &Edit) -> String {
        let mut t = text.to_owned();
        t.replace_range(e.range.clone(), &e.text);
        t.insert(e.cursor, '|');
        t
    }

    #[test]
    fn plain_text_is_left_to_the_key() {
        assert_eq!(enter_at("hello|"), None);
        assert_eq!(enter_at("-x|"), None);
        assert_eq!(enter_at("2024. was|"), Some("2024. was\n2025. |".into()));
    }

    #[test]
    fn a_list_goes_on_and_an_empty_item_ends_it() {
        assert_eq!(enter_at("- one|"), Some("- one\n- |".into()));
        assert_eq!(enter_at("  * two|"), Some("  * two\n  * |".into()));
        assert_eq!(enter_at("9. nine|"), Some("9. nine\n10. |".into()));
        assert_eq!(enter_at("1) a|"), Some("1) a\n2) |".into()));
        assert_eq!(enter_at("- [x] done|"), Some("- [x] done\n- [ ] |".into()));
        assert_eq!(enter_at("- one\n- |"), Some("- one\n|".into()));
        assert_eq!(enter_at("- one\n  - |"), Some("- one\n- |".into()));
        // Split in the middle: the rest goes to the new item.
        assert_eq!(enter_at("- on|e"), Some("- on\n- |e".into()));
        // In the marker: the key's own.
        assert_eq!(enter_at("-| one"), None);
    }

    #[test]
    fn code_blocks_open_closed_and_keep_their_indent() {
        assert_eq!(enter_at("```rust|"), Some("```rust\n|\n```".into()));
        assert_eq!(enter_at("  ~~~|"), Some("  ~~~\n  |\n  ~~~".into()));
        assert_eq!(enter_at("```\n    let a = 1;|\n```"), Some("```\n    let a = 1;\n    |\n```".into()));
        // A list marker in a code block is code.
        assert_eq!(enter_at("```\n- x|"), Some("```\n- x\n|".into()));
        // The closing fence: out of the block.
        assert_eq!(enter_at("```\ncode\n```|"), Some("```\ncode\n```\n|".into()));
        // After the block: plain text again.
        assert_eq!(enter_at("```\ncode\n```\nafter|"), None);
        // Inline code isn't a fence.
        assert_eq!(enter_at("``` a ``` b|"), None);
    }

    #[test]
    fn code_blocks_are_found_with_their_language() {
        let text = "see\n```rust\nfn a() {}\n```\n~~~\nplain\n~~~\n``` py x\nopen";
        let blocks: Vec<(&str, &str)> = code_blocks(text).into_iter().map(|(r, l)| (&text[r], l)).collect();
        assert_eq!(blocks, vec![("fn a() {}\n", "rust"), ("plain\n", ""), ("open", "py")]);
        // Inline code and empty blocks are none.
        assert!(code_blocks("``` a ``` b").is_empty());
        assert!(code_blocks("```\n```").is_empty());
    }

    #[test]
    fn quotes_go_on_and_an_empty_one_ends() {
        assert_eq!(enter_at("> said|"), Some("> said\n> |".into()));
        assert_eq!(enter_at("> said\n> |"), Some("> said\n|".into()));
    }

    #[test]
    fn ordered_lists_renumber_as_items_come_and_go() {
        // A new item: the later ones move up.
        assert_eq!(enter_at("1. a|\n2. b\n3. c"), Some("1. a\n2. |\n3. b\n4. c".into()));
        // Split in the middle too.
        assert_eq!(enter_at("1. a|b\n2. c"), Some("1. a\n2. |b\n3. c".into()));
        // Other delimiters and lists below a gap are left.
        assert_eq!(enter_at("1. a|\n2) b"), Some("1. a\n2. |\n2) b".into()));
        assert_eq!(enter_at("1. a|\n\n2. b"), Some("1. a\n2. |\n\n2. b".into()));
        // Leading zeros keep their width.
        assert_eq!(enter_at("01. a|\n02. b"), Some("01. a\n02. |\n03. b".into()));
        // A wider number moves what is nested in it.
        assert_eq!(enter_at("8. a|\n9. b\n   - x"), Some("8. a\n9. |\n10. b\n    - x".into()));
        // An empty nested item becomes the parent's next; the parent's later items follow.
        assert_eq!(enter_at("1. a\n   - |\n2. b"), Some("1. a\n2. |\n3. b".into()));
    }

    #[test]
    fn tab_nests_an_item_in_its_sibling_and_renumbers() {
        // Under the sibling's words, numbered from 1; the later ones move down.
        assert_eq!(tab_at("1. a\n2. b|\n3. c", false), Some("1. a\n   1. b|\n2. c".into()));
        // After the sibling's nested items, numbered after them.
        assert_eq!(tab_at("1. a\n   1. x\n2. b|", false), Some("1. a\n   1. x\n   2. b|".into()));
        assert_eq!(tab_at("- a\n- b|", false), Some("- a\n  - b|".into()));
        // Shift-Tab: back at the parent's level, after it; the later siblings nest under it.
        assert_eq!(tab_at("1. a\n   1. b|\n   2. c\n2. d", true), Some("1. a\n2. b|\n   1. c\n3. d".into()));
        assert_eq!(tab_at("- a\n  - b|", true), Some("- a\n- b|".into()));
    }

    #[test]
    fn tab_moves_items_and_code_lines() {
        assert_eq!(tab_at("- one|", false), Some("  - one|".into()));
        assert_eq!(tab_at("  - one|", true), Some("- one|".into()));
        assert_eq!(tab_at("- one|", true), Some("- one|".into()));
        assert_eq!(tab_at("```\nx|", false), Some("```\n  x|".into()));
        assert_eq!(tab_at("plain|", false), None);
    }
}
