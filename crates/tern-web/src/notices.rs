//! The daemon's notifications, sent on as Web Push: an agent finished its
//! turn, or waits for an answer. The daemon decides what calls for one (as
//! for the desktop's); this only passes them on, to every subscribed
//! device. A page that is open on the device shows it too: the service
//! worker shows each one (browsers ask that a push always shows), with one
//! tag per agent so a newer one replaces it.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tern_mux::viewer::{ViewEvent, Viewer};

use crate::push::{Message, Push};

/// How long to wait before trying the daemon again.
const RETRY: Duration = Duration::from_secs(5);

/// Follow the daemon in `mux_dir`, for as long as the server runs.
pub fn watch(mux_dir: &Path, push: &Arc<Push>) {
    loop {
        match Viewer::connect(mux_dir) {
            Ok((viewer, mut stream)) if viewer.views_chats() => {
                if viewer.watch_notices().is_ok() {
                    while let Some(event) = stream.next() {
                        if let ViewEvent::Notice { id, title, body } = event {
                            push.send_all(&message(id, title, body));
                        }
                    }
                }
                viewer.shutdown();
            },
            // An older daemon tells no notices: until Tern restarts it.
            Ok((viewer, _)) => viewer.shutdown(),
            Err(_) => {},
        }
        std::thread::sleep(RETRY);
    }
}

fn message(id: u64, title: String, body: String) -> Message {
    Message { title, body, tag: format!("tern-{id}"), url: format!("/?s={id}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notice_opens_its_agent() {
        let m = message(42, "fix the bug".into(), "Claude finished".into());
        assert_eq!((m.tag.as_str(), m.url.as_str()), ("tern-42", "/?s=42"));
    }
}
