//! The agents panel's Search in what the threads said (T3 Code's thread
//! search): their messages are read once while it is used, then searched as
//! the user types, off the UI thread.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::gpui::{AppContext as _, Context, EntityId, Task};
use tern_chat::search::{self, Found, Message};

use crate::workspace::ThreadSource;

/// The typing pauses this long before the messages are searched.
const PAUSE: Duration = Duration::from_millis(120);

/// What tells that a conversation changed since it was read.
type Stamp = (u64, u64);
type Read = HashMap<EntityId, (Stamp, Arc<Vec<Message>>)>;

#[derive(Default)]
pub struct ThreadSearch {
    /// Each thread's match.
    found: HashMap<EntityId, Found>,
    /// The threads found by their names: they show no message.
    named: HashSet<EntityId>,
    /// The messages read so far, forgotten with the search.
    read: Arc<Mutex<Read>>,
    task: Option<Task<()>>,
}

/// A thread to search: its messages, or the file to read them from.
enum Job {
    Texts(Stamp, Option<Vec<(bool, String)>>),
    File { agent: String, known: Option<PathBuf>, config: Option<PathBuf>, root: PathBuf, session: Option<String> },
}

impl ThreadSearch {
    /// The message thread `id` was found by, if not by its name.
    pub fn found(&self, id: EntityId) -> Option<&Found> {
        self.found.get(&id).filter(|_| !self.named.contains(&id))
    }

    /// Thread `id`'s name holds the query.
    pub fn named(&mut self, id: EntityId) {
        self.named.insert(id);
    }

    /// The messages are still being searched.
    pub fn pending(&self) -> bool {
        self.task.is_some()
    }

    /// Search `sources` for `query`; none: forget the last search. `me` is
    /// where this lives in `V`.
    pub fn start<V: 'static>(
        &mut self,
        query: String,
        sources: Vec<(EntityId, ThreadSource)>,
        me: fn(&mut V) -> &mut Self,
        cx: &mut Context<V>,
    ) {
        self.named.clear();
        if sources.is_empty() {
            *self = Self::default();
            return;
        }
        let read = self.read.clone();
        self.task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PAUSE).await;
            let jobs: Vec<(EntityId, Job)> = {
                let known: HashMap<EntityId, Stamp> = read.lock().unwrap().iter().map(|(id, (s, _))| (*id, *s)).collect();
                let Ok(jobs) = this.update(cx, |_, cx| {
                    sources
                        .into_iter()
                        .map(|(id, source)| match source {
                            ThreadSource::Chat(view) => {
                                let view = view.read(cx);
                                let stamp = view.messages_stamp();
                                let texts =
                                    (known.get(&id) != Some(&stamp)).then(|| view.messages().map(|(user, t)| (user, t.clone())).collect());
                                (id, Job::Texts(stamp, texts))
                            },
                            ThreadSource::Saved { agent, known, config, root, session } => {
                                (id, Job::File { agent: agent.as_str().to_owned(), known, config, root, session })
                            },
                        })
                        .collect()
                }) else {
                    return;
                };
                jobs
            };
            let found = cx
                .background_spawn(async move {
                    jobs.into_iter()
                        .filter_map(|(id, job)| Some((id, search::find(&messages(id, job, &read)?, &query)?)))
                        .collect::<HashMap<_, _>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let me = me(this);
                me.found = found;
                me.task = None;
                cx.notify();
            });
        }));
    }
}

/// Thread `id`'s messages: those read before, if it didn't change since.
fn messages(id: EntityId, job: Job, read: &Mutex<Read>) -> Option<Arc<Vec<Message>>> {
    let before = read.lock().unwrap().get(&id).cloned();
    let (stamp, fresh) = match job {
        Job::Texts(stamp, None) => return before.filter(|(s, _)| *s == stamp).map(|(_, m)| m),
        Job::Texts(stamp, Some(texts)) => (stamp, texts.iter().map(|(user, t)| Message::new(*user, t)).collect()),
        Job::File { agent, known, config, root, session } => {
            let path = known.or_else(|| tern_chat::sessions::transcript_path(&agent, &config?, &root, &session?))?;
            let meta = std::fs::metadata(&path).ok()?;
            let at = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
            let stamp = (at, meta.len());
            if let Some((_, m)) = before.filter(|(s, _)| *s == stamp) {
                return Some(m);
            }
            (stamp, search::read_messages(&agent, &path).inspect_err(|e| log::debug!("search: read transcript: {e}")).ok()?)
        },
    };
    let fresh = Arc::new(fresh);
    read.lock().unwrap().insert(id, (stamp, fresh.clone()));
    Some(fresh)
}
