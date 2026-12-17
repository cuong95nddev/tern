//! Snoozing a thread, as T3 Code: out of the way until a time, its agent
//! asking for the user, or the user waking it. The times to pick from, how
//! they read, and the dialog for any other.

use std::rc::Rc;

use chrono::{DateTime, Datelike, Days, Local, TimeDelta, TimeZone, Timelike};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::calendar::Matcher;
use gpui_kit::component::date_picker::{DatePicker, DatePickerState};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::time_field::{HourCycle, TimePrecision};
use gpui_kit::*;

use crate::template::{self, Framed, on_event};

/// A wake that never comes: the thread sleeps until woken by hand.
pub const FOREVER: u64 = u64::MAX;

/// One time of the snooze menu.
#[derive(Clone, Debug, PartialEq)]
pub struct Preset {
    pub label: &'static str,
    /// The wake's time, with its day when the label doesn't say it.
    pub when: String,
    /// Minutes from when it is picked, for "In 1 hour".
    after: Option<i64>,
    until: u64,
}

impl Preset {
    /// When it wakes, picked at `now`; `None` once that is past (a menu left open).
    pub fn wake(&self, now: u64) -> Option<u64> {
        let until = self.after.map_or(self.until, |m| now + m as u64 * 60);
        (until > now).then_some(until)
    }
}

/// The menu's times at `now` (T3 Code's defaults), soonest first, one per minute.
pub fn presets<Tz: TimeZone>(now: DateTime<Tz>) -> Vec<Preset>
where
    Tz::Offset: std::fmt::Display,
{
    let time = |t: &DateTime<Tz>| t.format("%-I:%M %p").to_string();
    let dated = |t: &DateTime<Tz>| if t.date_naive() == now.date_naive() { time(t) } else { t.format("%a %-I:%M %p").to_string() };
    let after = |label, minutes| {
        let t = now.clone() + TimeDelta::minutes(minutes);
        Some(Preset { label, when: dated(&t), after: Some(minutes), until: t.timestamp().max(0) as u64 })
    };
    // Calendar days, not 24 hours: a clock change must not shift the hour.
    let at = |label, days: u64, hour, named: bool| {
        let day = now.date_naive().checked_add_days(Days::new(days))?;
        let t = now.timezone().from_local_datetime(&day.and_hms_opt(hour, 0, 0)?).earliest()?;
        let when = if named { time(&t) } else { dated(&t) };
        (t > now).then(|| Preset { label, when, after: None, until: t.timestamp().max(0) as u64 })
    };
    let to_monday = match u64::from((7 - now.weekday().num_days_from_monday()) % 7) {
        0 => 7,
        n => n,
    };
    let mut all: Vec<Preset> = [
        after("In 1 hour", 60),
        after("In 3 hours", 180),
        at("This evening", 0, 18, true),
        at("Tomorrow", 1, 9, true),
        // On a Sunday that is tomorrow, already there.
        at("Next week", to_monday, 9, false),
    ]
    .into_iter()
    .flatten()
    .collect();
    all.sort_by_key(|p| p.until / 60);
    all.dedup_by_key(|p| p.until / 60);
    all.push(Preset { label: "Indefinitely", when: String::new(), after: None, until: FOREVER });
    all
}

/// How long until a thread snoozed until `until` wakes: "5m", "3h", "2d", "∞".
pub fn wake_label(until: u64, now: u64) -> String {
    if until == FOREVER {
        return "∞".into();
    }
    match (until / 60).saturating_sub(now / 60).max(1) {
        m if m < 60 => format!("{m}m"),
        m if m < 24 * 60 => format!("{}h", m.div_ceil(60)),
        m => format!("{}d", m.div_ceil(24 * 60)),
    }
}

/// `amount` of `unit` (see [`UNITS`]) in seconds; `None` when it is no duration.
fn duration(amount: &str, unit: usize) -> Option<u64> {
    let n: f64 = amount.trim().replace(',', ".").parse().ok()?;
    let secs = (n * UNITS.get(unit)?.1 as f64).round();
    // Ten years at most: what is longer is "Indefinitely".
    (1. ..=10. * 366. * 86_400.).contains(&secs).then_some(secs as u64)
}

/// A duration's units and their seconds.
const UNITS: [(&str, u64); 3] = [("Minutes", 60), ("Hours", 3600), ("Days", 86_400)];

/// Snoozes until this time.
type Apply = Rc<dyn Fn(u64, &mut Window, &mut App)>;

/// The "Custom…" dialog: until a date and time, or for a duration.
struct Custom {
    for_duration: bool,
    date: Entity<DatePickerState>,
    amount: Entity<InputState>,
    unit: usize,
    error: Option<&'static str>,
    apply: Apply,
    _amount: Subscription,
}

/// Ask until when to snooze; `apply` gets it.
pub fn ask_custom(apply: Apply, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| {
        let start = Local::now() + TimeDelta::hours(1);
        let start = start.naive_local();
        let today = start.date();
        let date = cx.new(|cx| {
            let mut s = DatePickerState::new(window, cx)
                .time_precision(TimePrecision::Minute)
                .hour_cycle(HourCycle::H12)
                .date_format("%b %-d, %Y, %-I:%M %p")
                .disabled_matcher(Matcher::custom(move |d| *d < today));
            s.set_date_time(start.with_second(0).unwrap_or(start), window, cx);
            s
        });
        let amount = cx.new(|cx| InputState::new(window, cx).default_value("2"));
        let _amount = cx.subscribe_in(&amount, window, |this: &mut Custom, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::PressEnter { .. } => this.submit(window, cx),
            InputEvent::Change => {
                this.error = None;
                cx.notify();
            },
            _ => {},
        });
        Custom { for_duration: false, date, amount, unit: 1, error: None, apply, _amount }
    });
    window.open_dialog(cx, move |dialog, _, cx| {
        let of = view.downgrade();
        let footer = template::render(
            "dialog.snooze.footer",
            template::Scope::new("snooze"),
            &mut |n, _, f| match (n, f) {
                ("cancel", Framed::Button(b)) => b.on_click(|_, window, cx| window.close_dialog(cx)).into_any_element(),
                ("ok", Framed::Button(b)) => {
                    b.on_click(on_event(&of, |this, _: &ClickEvent, window, cx| this.submit(window, cx))).into_any_element()
                },
                (_, f) => f.into_any_element(),
            },
            cx,
        );
        let view = view.clone();
        dialog.w(crate::style::dialog_width(false, cx)).title("Custom Snooze").footer(footer).content(move |c, _, _| c.child(view.clone()))
    });
}

impl Custom {
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = crate::workspace::now_secs();
        let until = if self.for_duration {
            duration(self.amount.read(cx).value().as_ref(), self.unit).map(|s| now + s)
        } else {
            let at = self.date.read(cx).date_time().start();
            at.and_then(|t| Local.from_local_datetime(&t).earliest()).and_then(|t| u64::try_from(t.timestamp()).ok()).filter(|t| *t > now)
        };
        let Some(until) = until else {
            self.error = Some(if self.for_duration { "Enter a positive duration." } else { "Choose a valid date and time in the future." });
            return cx.notify();
        };
        window.close_dialog(cx);
        // Once this dialog is no longer being updated.
        let apply = self.apply.clone();
        window.defer(cx, move |window, cx| apply(until, window, cx));
    }
}

impl Render for Custom {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let me = cx.entity().downgrade();
        // The two ways, then the units: an option's frame goes by its place in that run.
        let option = |i: usize, label: &'static str, on: bool| {
            template::Scope::new(format!("snooze-option-{i}")).var("label", label).var("on", on).at(i)
        };
        let units = UNITS.iter().enumerate().map(|(i, (label, _))| option(2 + i, label, i == self.unit)).collect();
        let scope = template::Scope::new("snooze")
            .var("for_duration", self.for_duration)
            .var("error", self.error.unwrap_or_default())
            .slot("field", DatePicker::new(&self.date))
            .slot("input", Input::new(&self.amount))
            .numbered("modes", vec![option(0, "Date and time", !self.for_duration), option(1, "Duration", self.for_duration)])
            .numbered("units", units);
        template::render(
            "dialog.snooze",
            scope,
            &mut |name, ix, f| match (name, f, ix) {
                ("option", Framed::Box(d), Some(i)) => d
                    .id(("snooze-option", i))
                    .cursor_pointer()
                    .on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, window, cx| {
                        match i {
                            0 => this.for_duration = false,
                            1 => {
                                this.for_duration = true;
                                this.amount.update(cx, |a, cx| a.focus(window, cx));
                            },
                            _ => this.unit = i - 2,
                        }
                        this.error = None;
                        cx.notify();
                    }))
                    .into_any_element(),
                (_, f, _) => f.into_any_element(),
            },
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{FOREVER, duration, presets, wake_label};
    use chrono::{DateTime, TimeZone as _};

    fn at(y: i32, m: u32, d: u32, h: u32, min: u32) -> DateTime<chrono::FixedOffset> {
        chrono::FixedOffset::east_opt(7 * 3600).unwrap().with_ymd_and_hms(y, m, d, h, min, 30).unwrap()
    }

    fn rows(now: DateTime<chrono::FixedOffset>) -> Vec<(&'static str, String)> {
        presets(now).into_iter().map(|p| (p.label, p.when)).collect()
    }

    #[test]
    fn the_menu_lists_t3s_times_soonest_first() {
        // A Wednesday afternoon.
        let got = rows(at(2026, 12, 16, 14, 10));
        let want = [
            ("In 1 hour", "3:10 PM"),
            ("In 3 hours", "5:10 PM"),
            ("This evening", "6:00 PM"),
            ("Tomorrow", "9:00 AM"),
            ("Next week", "Mon 9:00 AM"),
            ("Indefinitely", ""),
        ];
        assert_eq!(got, want.map(|(l, w)| (l, w.to_owned())));
    }

    #[test]
    fn past_times_and_doubles_are_left_out() {
        // A Sunday night: no evening left, and next week is tomorrow.
        let got = rows(at(2026, 12, 20, 23, 30));
        let want = [("In 1 hour", "Mon 12:30 AM"), ("In 3 hours", "Mon 2:30 AM"), ("Tomorrow", "9:00 AM"), ("Indefinitely", "")];
        assert_eq!(got, want.map(|(l, w)| (l, w.to_owned())));
        // A Monday's next week is the Monday after.
        let monday = at(2026, 12, 21, 8, 0);
        let next = presets(monday).into_iter().find(|p| p.label == "Next week").unwrap();
        assert_eq!(next.until as i64 - monday.timestamp(), 7 * 86_400 + 3600 - 30);
    }

    #[test]
    fn a_duration_counts_from_its_pick() {
        let now = at(2026, 12, 16, 14, 10);
        let all = presets(now);
        let later = now.timestamp() as u64 + 600;
        assert_eq!(all[0].wake(later), Some(later + 3600));
        assert_eq!(all[2].wake(u64::MAX - 1), None, "past by then");
        assert_eq!(all.last().unwrap().wake(later), Some(FOREVER));
    }

    #[test]
    fn wake_labels() {
        assert_eq!(wake_label(30, 0), "1m");
        assert_eq!(wake_label(59 * 60, 0), "59m");
        assert_eq!(wake_label(61 * 60, 0), "2h");
        assert_eq!(wake_label(25 * 3600, 0), "2d");
        assert_eq!(wake_label(FOREVER, 0), "∞");
    }

    #[test]
    fn durations() {
        assert_eq!(duration("2", 1), Some(7200));
        assert_eq!(duration(" 1,5 ", 2), Some(129_600));
        assert_eq!(duration("0", 1), None);
        assert_eq!(duration("-1", 1), None);
        assert_eq!(duration("1e12", 1), None);
        assert_eq!(duration("soon", 1), None);
    }
}
