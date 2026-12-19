//! A chat reply's Mermaid blocks, drawn as SVG for the page (the chat tab
//! draws them with the same renderer, `tern-app/src/mermaid.rs`), in the
//! theme the app wrote in the chat's look.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{LazyLock, Mutex};
use std::time::SystemTime;

use mermaid_rs_renderer::{RenderOptions, Theme};

/// The most diagrams kept drawn.
const KEPT: usize = 64;

/// The look's theme, with when its file was written.
static THEME: LazyLock<Mutex<Option<(SystemTime, Theme)>>> = LazyLock::new(Mutex::default);
static DRAWN: LazyLock<Mutex<HashMap<u64, Option<String>>>> = LazyLock::new(Mutex::default);

/// The theme in the look the app wrote, read again when it changes.
fn theme() -> Theme {
    let path = tern_mux::paths::web_look_path();
    let modified = std::fs::metadata(&path).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
    let mut held = THEME.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, theme)) = held.as_ref()
        && *at == modified
    {
        return theme.clone();
    }
    let look: serde_json::Value = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let dark = look["dark"].as_bool().unwrap_or(true);
    let theme =
        serde_json::from_value::<Theme>(look["mermaid"].clone()).unwrap_or_else(|_| if dark { Theme::dark() } else { Theme::modern() });
    *held = Some((modified, theme.clone()));
    theme
}

/// The ```mermaid blocks of `markdown` that are closed, in order.
pub fn blocks(markdown: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut open: Option<(String, bool, String)> = None;
    for line in markdown.lines() {
        let t = line.trim_start();
        match &mut open {
            None => {
                let fence: String = t.chars().take_while(|c| *c == '`' || *c == '~').collect();
                if fence.len() >= 3 && fence.chars().all(|c| c == fence.chars().next().unwrap_or('`')) {
                    let lang = t[fence.len()..].split_whitespace().next().unwrap_or("");
                    open = Some((fence, lang.eq_ignore_ascii_case("mermaid"), String::new()));
                }
            },
            Some((fence, mermaid, body)) => {
                if t.starts_with(fence.as_str()) && t.trim_end().chars().all(|c| c == fence.chars().next().unwrap_or('`')) {
                    if *mermaid {
                        out.push(std::mem::take(body));
                    }
                    open = None;
                } else {
                    body.push_str(line);
                    body.push('\n');
                }
            },
        }
    }
    out
}

/// Each closed Mermaid block of `markdown` as SVG, or None where it isn't
/// a diagram.
pub fn diagrams(markdown: &str) -> Vec<Option<String>> {
    if !markdown.contains("mermaid") {
        return Vec::new();
    }
    let blocks = blocks(markdown);
    if blocks.is_empty() {
        return Vec::new();
    }
    let theme = theme();
    let tag = format!("{theme:?}");
    blocks
        .iter()
        .map(|source| {
            let mut h = DefaultHasher::new();
            (source.trim(), &tag).hash(&mut h);
            let key = h.finish();
            if let Some(done) = DRAWN.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
                return done.clone();
            }
            let svg =
                mermaid_rs_renderer::render_with_options(source.trim(), RenderOptions { theme: theme.clone(), layout: Default::default() })
                    .ok()
                    .filter(|svg| svg.contains("<text"));
            let mut drawn = DRAWN.lock().unwrap_or_else(|e| e.into_inner());
            if drawn.len() >= KEPT {
                drawn.clear();
            }
            drawn.insert(key, svg.clone());
            svg
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_mermaid_blocks_are_found() {
        let md = "a\n```mermaid\ngraph TD\n  A-->B\n```\n```rust\nfn x() {}\n```\n~~~mermaid\nopen";
        assert_eq!(blocks(md), vec!["graph TD\n  A-->B\n".to_owned()]);
    }

    #[test]
    fn a_diagram_draws() {
        let d = diagrams("```mermaid\ngraph TD\n  A-->B\n```");
        assert!(d[0].as_deref().is_some_and(|s| s.contains("<svg")), "{d:?}");
    }
}
