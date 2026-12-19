//! Stashed prompts (T3 Code's composer stash, ⌘S): what the message box held,
//! put away to bring back later in any chat. One list for all chats, newest
//! first, at most [`MAX`]; kept in `data/chat-stash.json`, the images beside
//! it in `data/chat-stash/`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::{Image, ImageFormat};
use serde::{Deserialize, Serialize};

/// T3 Code's limit: when full, nothing is put away (nor pushed out).
pub const MAX: usize = 100;

/// A snippet's length in characters (T3 Code's 90 graphemes).
const SNIPPET: usize = 90;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Stashed {
    pub id: String,
    /// The words, with `[Pasted text #N +L lines]` for each of `pasted`.
    pub text: String,
    pub pasted: Vec<String>,
    pub images: Vec<StashedImage>,
    /// The chats attached to it: (session id, title).
    pub chats: Vec<(String, String)>,
    /// The reply passages it cites.
    pub citations: Vec<tern_chat::citations::Citation>,
    /// Seconds since the epoch.
    pub at: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StashedImage {
    pub name: String,
    /// Its file in `data/chat-stash/`.
    pub file: String,
}

fn path() -> PathBuf {
    crate::dirs::data().join("chat-stash.json")
}

fn images_dir() -> PathBuf {
    crate::dirs::data().join("chat-stash")
}

/// The list as last read or written: read once, shared by every chat.
static LIST: Mutex<Option<Arc<Vec<Stashed>>>> = Mutex::new(None);

pub fn entries() -> Arc<Vec<Stashed>> {
    let mut list = LIST.lock().unwrap_or_else(|e| e.into_inner());
    list.get_or_insert_with(|| {
        let read = std::fs::read(path()).ok().and_then(|b| serde_json::from_slice::<Vec<Stashed>>(&b).ok());
        Arc::new(read.unwrap_or_default())
    })
    .clone()
}

fn store(entries: Vec<Stashed>) -> std::io::Result<()> {
    let path = path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&entries).unwrap_or_default())?;
    std::fs::rename(&tmp, &path)?;
    *LIST.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(entries));
    Ok(())
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or_default()
}

fn extension(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Jpeg => "jpg",
        ImageFormat::Gif => "gif",
        ImageFormat::Webp => "webp",
        _ => "png",
    }
}

fn format_of(file: &str) -> ImageFormat {
    match file.rsplit('.').next() {
        Some("jpg") => ImageFormat::Jpeg,
        Some("gif") => ImageFormat::Gif,
        Some("webp") => ImageFormat::Webp,
        _ => ImageFormat::Png,
    }
}

#[derive(Debug)]
pub enum StashError {
    Full,
    Io(std::io::Error),
}

/// Put a prompt away, first in the list.
pub fn add(
    text: String,
    pasted: Vec<String>,
    images: &[(String, Arc<Image>)],
    chats: Vec<(String, String)>,
    citations: Vec<tern_chat::citations::Citation>,
) -> Result<(), StashError> {
    let mut list = (*entries()).clone();
    if list.len() >= MAX {
        return Err(StashError::Full);
    }
    let id = format!("{:x}", SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or_default());
    let dir = images_dir();
    let mut saved = Vec::new();
    if !images.is_empty() {
        std::fs::create_dir_all(&dir).map_err(StashError::Io)?;
    }
    for (n, (name, image)) in images.iter().enumerate() {
        let file = format!("{id}-{n}.{}", extension(image.format()));
        std::fs::write(dir.join(&file), image.bytes()).map_err(StashError::Io)?;
        saved.push(StashedImage { name: name.clone(), file });
    }
    list.insert(0, Stashed { id, text, pasted, images: saved, chats, citations, at: now() });
    store(list).map_err(StashError::Io)
}

/// Take entry `id` out of the list, with its images read back.
pub fn take(id: &str) -> Option<(Stashed, Vec<(String, Image)>)> {
    let mut list = (*entries()).clone();
    let at = list.iter().position(|e| e.id == id)?;
    let entry = list.remove(at);
    let images = entry
        .images
        .iter()
        .filter_map(|i| {
            let bytes = std::fs::read(images_dir().join(&i.file)).ok()?;
            Some((i.name.clone(), Image::from_bytes(format_of(&i.file), bytes)))
        })
        .collect();
    if let Err(e) = store(list) {
        log::warn!("chat stash: {e}");
    }
    remove_images(&entry);
    Some((entry, images))
}

/// Delete entry `id`.
pub fn remove(id: &str) {
    let mut list = (*entries()).clone();
    let Some(at) = list.iter().position(|e| e.id == id) else { return };
    let entry = list.remove(at);
    if let Err(e) = store(list) {
        log::warn!("chat stash: {e}");
    }
    remove_images(&entry);
}

fn remove_images(entry: &Stashed) {
    for i in &entry.images {
        let _ = std::fs::remove_file(images_dir().join(&i.file));
    }
}

/// What a row shows of it: the words on one line, cut at [`SNIPPET`]; with
/// none, what it holds (T3 Code's `(2 images)`, its attached chats too).
pub fn snippet(e: &Stashed) -> String {
    let words = e.text.split_whitespace().collect::<Vec<_>>().join(" ");
    if words.is_empty() {
        let count = |n: usize, one: &str| match n {
            0 => None,
            1 => Some(format!("1 {one}")),
            n => Some(format!("{n} {one}s")),
        };
        let held: Vec<String> = [count(e.images.len(), "image"), count(e.chats.len(), "chat"), count(e.citations.len(), "quote")]
            .into_iter()
            .flatten()
            .collect();
        return if held.is_empty() { "(empty)".to_owned() } else { format!("({})", held.join(", ")) };
    }
    if words.chars().count() <= SNIPPET {
        return words;
    }
    let cut: String = words.chars().take(SNIPPET - 1).collect();
    format!("{}…", cut.trim_end())
}

/// `5m`, `3h`, `2d`: how long ago it was put away.
pub fn age(e: &Stashed) -> String {
    let s = now().saturating_sub(e.at);
    match s {
        0..60 => "now".to_owned(),
        60..3600 => format!("{}m", s / 60),
        3600..86400 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86400),
    }
}

/// `typed` and `stashed` as one: the stashed words after a blank line
/// (T3 Code's restore never replaces). The pasted-text references of the
/// stashed words are renumbered to follow the `already` pasted ones.
pub fn merged(typed: &str, already: usize, stashed: &Stashed) -> String {
    let mut text = stashed.text.clone();
    for (n, pasted) in stashed.pasted.iter().enumerate().rev() {
        let lines = pasted.lines().count();
        text = text
            .replace(&format!("[Pasted text #{} +{lines} lines]", n + 1), &format!("[Pasted text #{} +{lines} lines]", already + n + 1));
    }
    let typed = typed.trim_end();
    if typed.is_empty() { text } else { format!("{typed}\n\n{text}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_snippet_is_one_short_line() {
        let e = |text: &str| Stashed { text: text.into(), ..Default::default() };
        assert_eq!(snippet(&e("fix  the\n\nbuild")), "fix the build");
        let long = snippet(&e(&"word ".repeat(40)));
        assert!(long.ends_with('…') && long.chars().count() <= SNIPPET, "{long}");
        let images = Stashed { images: vec![StashedImage::default(); 2], ..Default::default() };
        assert_eq!(snippet(&images), "(2 images)");
        assert_eq!(snippet(&e("")), "(empty)");
        let chats = Stashed { chats: vec![("a".into(), "Ping".into())], ..images };
        assert_eq!(snippet(&chats), "(2 images, 1 chat)");
    }

    #[test]
    fn restoring_appends_and_renumbers_pastes() {
        let e = Stashed { text: "see [Pasted text #1 +2 lines]".into(), pasted: vec!["a\nb".into()], ..Default::default() };
        assert_eq!(merged("", 0, &e), "see [Pasted text #1 +2 lines]");
        assert_eq!(merged("first  \n", 1, &e), "first\n\nsee [Pasted text #2 +2 lines]");
    }
}
