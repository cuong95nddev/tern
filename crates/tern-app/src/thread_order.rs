//! The order of the agents panel's threads (T3 Code's): the newest first,
//! unless the user dragged them. Each thread has a rank, higher first: the
//! time it began (in microseconds), or one between its neighbors' where it
//! was dropped. So a move writes the moved thread only, and a new thread
//! goes above them all.

use std::collections::HashMap;
use std::time::Instant;

/// The threads view's sections, in order (places in `SECTIONS`).
pub const PINNED: u8 = 0;
pub const ACTIVE: u8 = 1;
pub const SNOOZED: u8 = 2;
pub const SETTLED: u8 = 3;

/// How far under the last thread one dropped at the end goes: a second.
const STEP: u64 = 1_000_000;

/// A rank older than any thread's begun since ranks are kept: what a tab of
/// an older session gets, the last tab the newest.
pub fn restored_rank(tab: usize) -> u64 {
    1_000_000_000_000_000 + tab as u64 * STEP
}

/// A rank for a thread that begins now.
pub fn now_rank() -> u64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    now.map_or(0, |d| d.as_micros() as u64)
}

/// The rank of a thread put under `above` and over `below`, at `now`; None
/// when nothing is left between them (see `spread`).
pub fn between(above: Option<u64>, below: Option<u64>, now: u64) -> Option<u64> {
    match (above, below) {
        (None, None) => Some(now),
        // Over those that began while it was away, under the next to begin.
        (None, Some(b)) => Some(now.max(b.saturating_add(1))),
        (Some(a), None) => (a > 0).then(|| a.saturating_sub(STEP)),
        (Some(a), Some(b)) => (a > b && a - b > 1).then(|| b + (a - b) / 2),
    }
}

/// `ranks`, listed first to last, with room between each two: those too
/// close to the one above go down, the others stay.
pub fn spread(ranks: &[u64]) -> Vec<u64> {
    let mut above: Option<u64> = None;
    ranks
        .iter()
        .map(|&r| {
            let r = above.map_or(r, |a| if r.saturating_add(1) < a { r } else { a.saturating_sub(STEP) });
            above = Some(r);
            r
        })
        .collect()
}

/// A row of the threads list.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Row {
    Section(u8),
    /// A thread's rank; None for a draft, above them all.
    Thread(Option<u64>),
}

/// Where a dragged thread goes: its section and the ranks around it there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spot {
    pub section: u8,
    pub above: Option<u64>,
    pub below: Option<u64>,
}

/// Where a thread whose middle is at `y` (from the list's top) goes, among
/// `rows` with their heights, the dragged one left out: so the gap it opens
/// doesn't change the answer. None over the snoozed ones: a thread is
/// snoozed until a time, not by a drop.
pub fn spot(rows: &[(Row, f32)], y: f32) -> Option<Spot> {
    let pinned = matches!(rows.first(), Some((Row::Section(PINNED), _)));
    // None is pinned: pulled over the first place, it pins.
    let first = rows.first().map_or(0., |(_, height)| *height);
    if !pinned && y < first / 4. {
        return Some(Spot { section: PINNED, above: None, below: None });
    }
    let (mut section, mut above, mut top, mut at) = (ACTIVE, None, 0., 0);
    for (k, &(row, height)) in rows.iter().enumerate() {
        // Nothing goes over the list's first header.
        if y < top + height / 2. && !(k == 0 && pinned) {
            break;
        }
        match row {
            Row::Section(s) => (section, above) = (s, None),
            Row::Thread(rank) => above = rank,
        }
        top += height;
        at = k + 1;
    }
    // A draft stays first: one dropped over it goes under it.
    let below = rows[at..].iter().map_while(|(r, _)| if let Row::Thread(rank) = r { Some(*rank) } else { None }).flatten().next();
    (section != SNOOZED).then_some(Spot { section, above, below })
}

/// What a row is, from one drawing to the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Key {
    Section(u8),
    Thread(u64),
}

/// A row as drawn: where it is laid out, the space over it and its height.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Drawn {
    pub key: Key,
    pub top: f32,
    pub lead: f32,
    pub height: f32,
}

/// A header's height when it wasn't drawn before.
const HEADER: f32 = 32.;
/// How long a row slides to its new place (T3 Code's).
const SLIDE: f32 = 0.2;

/// The rows sliding to where a drag put them: how far off each began, and when.
#[derive(Default)]
pub struct Slides(HashMap<Key, (f32, Instant)>);

impl Slides {
    /// How far from its place row `key` is drawn at `now`.
    pub fn offset(&self, key: Key, now: Instant) -> f32 {
        let Some((from, since)) = self.0.get(&key) else { return 0. };
        let left = (1. - now.duration_since(*since).as_secs_f32() / SLIDE).max(0.);
        from * left.powi(3)
    }

    /// Whether some still slide at `now`; the ones that came are forgotten.
    pub fn moving(&mut self, now: Instant) -> bool {
        self.0.retain(|_, (_, since)| now.duration_since(*since).as_secs_f32() < SLIDE);
        !self.0.is_empty()
    }

    /// The rows go from `before` to the order of `after`: each slides from
    /// where it is seen now. `dropped` is the card let go, and where.
    pub fn go(&mut self, before: &[Drawn], after: &[Key], dropped: Option<(Key, f32)>, now: Instant) {
        let Some(first) = before.first() else { return };
        let same = before.iter().map(|d| d.key).eq(after.iter().copied());
        if same && dropped.is_none() {
            return;
        }
        let mut next = HashMap::new();
        let mut top = first.top;
        for (k, &key) in after.iter().enumerate() {
            let was = before.iter().find(|d| d.key == key);
            let (lead, height) = was.map_or((0., HEADER), |d| (d.lead, d.height));
            if k > 0 {
                top += lead;
            }
            let seen = match dropped {
                Some((id, at)) if id == key => Some(at),
                _ => was.map(|d| d.top + self.offset(key, now)),
            };
            if let Some(from) = seen.map(|at| at - top).filter(|from| from.abs() > 0.5) {
                // One already on its way to this very place goes on so.
                let on =
                    self.0.get(&key).filter(|_| was.is_some_and(|d| (d.top - top).abs() < 0.5) && dropped.is_none_or(|(id, _)| id != key));
                next.insert(key, on.copied().unwrap_or((from, now)));
            }
            top += height;
        }
        self.0 = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: fn(u64) -> (Row, f32) = |r| (Row::Thread(Some(r)), 80.);
    const S: fn(u8) -> (Row, f32) = |s| (Row::Section(s), 32.);

    #[test]
    fn a_new_thread_goes_first() {
        assert!(now_rank() > restored_rank(10_000));
        assert!(restored_rank(1) > restored_rank(0));
        // Also over one dragged to the top before it began.
        let top = between(None, Some(50), 100).unwrap();
        assert!(top == 100 && 101 > top);
    }

    #[test]
    fn a_drop_ranks_between_its_neighbors() {
        assert_eq!(between(Some(100), Some(50), 999), Some(75));
        assert_eq!(between(Some(5 * STEP), None, 999), Some(4 * STEP));
        assert_eq!(between(None, None, 999), Some(999));
        // One ahead of the clock still goes under what is dropped on it.
        assert_eq!(between(None, Some(2000), 999), Some(2001));
        assert_eq!(between(Some(51), Some(50), 999), None);
        assert_eq!(between(Some(50), Some(50), 999), None);
    }

    #[test]
    fn spreading_keeps_the_order_and_makes_room() {
        let ranks = [9 * STEP, 9 * STEP, 9 * STEP - 1, 3 * STEP];
        let out = spread(&ranks);
        assert_eq!(out, [9 * STEP, 8 * STEP, 7 * STEP, 3 * STEP]);
        assert!(out.windows(2).all(|w| between(Some(w[0]), Some(w[1]), 0).is_some()));
        assert_eq!(spread(&out), out);
    }

    #[test]
    fn the_spot_follows_the_rows_middles() {
        let rows = [T(30), T(20), T(10)];
        let at = |y| spot(&rows, y).unwrap();
        assert_eq!(at(19.), Spot { section: PINNED, above: None, below: None });
        assert_eq!(at(39.), Spot { section: ACTIVE, above: None, below: Some(30) });
        assert_eq!(at(60.), Spot { section: ACTIVE, above: Some(30), below: Some(20) });
        assert_eq!(at(900.), Spot { section: ACTIVE, above: Some(10), below: None });
    }

    #[test]
    fn headers_part_the_sections() {
        let rows = [S(PINNED), T(90), S(ACTIVE), T(30), S(SNOOZED), T(5), S(SETTLED), T(1)];
        let at = |y| spot(&rows, y);
        assert_eq!(at(-50.), Some(Spot { section: PINNED, above: None, below: Some(90) }));
        assert_eq!(at(110.), Some(Spot { section: PINNED, above: Some(90), below: None }));
        assert_eq!(at(135.), Some(Spot { section: ACTIVE, above: None, below: Some(30) }));
        assert_eq!(at(230.), Some(Spot { section: ACTIVE, above: Some(30), below: None }));
        assert_eq!(at(260.), None);
        assert_eq!(at(370.), Some(Spot { section: SETTLED, above: None, below: Some(1) }));
    }

    #[test]
    fn a_draft_stays_first() {
        let rows = [(Row::Thread(None), 60.), T(20)];
        let first = Some(Spot { section: ACTIVE, above: None, below: Some(20) });
        assert_eq!((spot(&rows, 20.), spot(&rows, 50.)), (first, first));
    }

    #[test]
    fn rows_slide_from_where_they_are_seen() {
        use std::time::Duration;
        let (a, b, c) = (Key::Thread(1), Key::Thread(2), Key::Thread(3));
        let drawn = |keys: [Key; 3]| {
            keys.iter().enumerate().map(|(i, &key)| Drawn { key, top: 100. + 80. * i as f32, lead: 0., height: 80. }).collect::<Vec<_>>()
        };
        let t0 = Instant::now();
        let mut s = Slides::default();
        s.go(&drawn([a, b, c]), &[a, b, c], None, t0);
        assert!(!s.moving(t0));
        s.go(&drawn([a, b, c]), &[b, a, c], None, t0);
        assert_eq!((s.offset(a, t0), s.offset(b, t0), s.offset(c, t0)), (-80., 80., 0.));
        // Turned back midway: from where it is, with no jump.
        let t1 = t0 + Duration::from_millis(100);
        let seen = 180. + s.offset(a, t1);
        s.go(&drawn([b, a, c]), &[a, b, c], None, t1);
        assert!((100. + s.offset(a, t1) - seen).abs() < 0.01);
        // The card let go comes from where it was.
        s.go(&drawn([a, b, c]), &[a, b, c], Some((c, 300.)), t1);
        assert_eq!(s.offset(c, t1), 40.);
        assert!(!s.moving(t1 + Duration::from_millis(250)));
    }
}
