//! The cards that wait for the user, for any front end: the request card
//! (`chat.approval`: run a command? apply changes? the plan), the question
//! card (`chat.question`: Claude's `AskUserQuestion`, one question at a
//! time) and an MCP server's form (`chat.elicit`). Their values come from
//! here, and so does what the user picked; the front end draws them, keeps
//! the text boxes, and writes the answers.

use std::collections::HashMap;
use std::path::Path;

use serde_json::{Value, json};

use crate::model::{Ask, Elicit, ElicitAnswer, FieldKind};
use crate::timeline::{Vars, ask_look};

/// What option `o` of question `q` of `AskUserQuestion` request `ask` means.
pub fn option_about(ask: &Ask, q: usize, o: usize) -> String {
    ask.input.pointer(&format!("/questions/{q}/options/{o}/description")).and_then(Value::as_str).unwrap_or_default().to_owned()
}

/// The request card's values (`ask_*`). `open`: its details are shown;
/// `words`: the user typed a reply on it; `diff`: the front end shows the
/// change it asks to make.
pub fn approval_vars(ask: &Ask, root: &Path, open: bool, words: bool, diff: bool) -> Vars {
    let look = ask_look(ask, root);
    let plan = look.plan.is_some();
    let long = look.detail.lines().count() > 3 || look.detail.len() > 240;
    Vars::default()
        .var("asking", true)
        .var("questioning", false)
        // A plan's card is the full one: roomier, its title bolder.
        .var("ask_pad_x", if plan { 16. } else { 10. })
        .var("ask_pad_top", if plan { 12. } else { 6. })
        .var("ask_pad_bottom", if plan { 12. } else { 8. })
        .var("ask_gap", if plan { 8. } else { 6. })
        .var("ask_weight", if plan { 600. } else { 500. })
        .var("ask_icon", if plan { 16. } else { 14. })
        .var("ask_icon_top", if plan { 2. } else { 5. })
        // Past it the detail scrolls: a plan gets more room.
        .var("ask_content_max", if plan { 420. } else { 288. })
        .var("ask_footer_x", if plan { -16. } else { -10. })
        .var("ask_footer_bottom", if plan { -12. } else { -8. })
        // The reply's text lines up with the title (the box pads it by 8).
        .var("ask_footer_left", if plan { 8. } else { 22. })
        .var("ask_title", look.title)
        .var("ask_about", look.about.clone())
        .var("ask_detail", look.detail.clone())
        .var("ask_body", plan || !look.about.is_empty() || !look.detail.is_empty())
        .var("ask_open", open)
        .var("ask_more", long || diff)
        .var("ask_plan", plan)
        .var("ask_words", words)
        .var("ask_session", !plan && ask.suggestions.as_array().is_some_and(|s| !s.is_empty()))
        .var("ask_allow", if plan { "Approve plan" } else { "Allow" })
        .var("ask_deny", if plan { "Keep planning" } else { "Deny" })
        .var("ask_send", if plan { "Send and keep planning" } else { "Deny and send" })
        .var("ask_diff", diff)
}

/// What the words typed for a question are, among its picks.
const TYPED: &str = "\u{0}typed";

/// The question card's state: the question shown, what was picked for
/// each, the words typed for each, and whether it is folded to a line.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Question {
    pub step: usize,
    picks: Vec<(usize, String)>,
    typed: HashMap<usize, String>,
    pub folded: bool,
}

impl Question {
    /// Question `q` has an answer: an option, or words typed.
    pub fn answered(&self, q: usize) -> bool {
        self.picks.iter().any(|p| p.0 == q && (p.1 != TYPED || self.typed.get(&q).is_some_and(|t| !t.trim().is_empty())))
    }

    /// Option `label` of the question shown is picked.
    pub fn picked(&self, label: &str) -> bool {
        self.picks.iter().any(|p| p.0 == self.step && p.1 == label)
    }

    /// The words typed for question `q`.
    pub fn typed(&self, q: usize) -> &str {
        self.typed.get(&q).map_or("", String::as_str)
    }

    /// Pick option `label` of the question shown (again: take it back).
    /// True when the card moves on a moment later: a question that takes
    /// one answer, newly picked.
    pub fn pick(&mut self, ask: &Ask, label: &str) -> bool {
        let q = self.step;
        let multi = ask.questions().get(q).is_some_and(|q| q.3);
        let had = self.picked(label);
        if multi {
            self.picks.retain(|p| !(p.0 == q && p.1 == label));
        } else {
            self.picks.retain(|p| p.0 != q);
        }
        if !had {
            self.picks.push((q, label.to_owned()));
        }
        !multi && !had
    }

    /// The words typed for the question shown are `text`: they answer it
    /// (instead of its option, when it takes one). False when unchanged.
    pub fn set_typed(&mut self, ask: &Ask, text: &str) -> bool {
        let q = self.step;
        let multi = ask.questions().get(q).is_some_and(|q| q.3);
        if self.typed.get(&q).map_or(text.is_empty(), |t| t == text) {
            return false;
        }
        self.typed.insert(q, text.to_owned());
        if text.trim().is_empty() {
            self.picks.retain(|p| !(p.0 == q && p.1 == TYPED));
        } else if !self.picks.iter().any(|p| p.0 == q && p.1 == TYPED) {
            if !multi {
                self.picks.retain(|p| p.0 != q);
            }
            self.picks.push((q, TYPED.to_owned()));
        }
        true
    }

    /// Show question `step` (the last, past it).
    pub fn go(&mut self, ask: &Ask, step: usize) {
        self.step = step.min(ask.questions().len().saturating_sub(1));
    }

    /// On from the question shown: `None` while there is a next one (now
    /// shown), else the answers to send (`Some(None)`: none was answered,
    /// so the questions are dismissed).
    pub fn advance(&mut self, ask: &Ask) -> Option<Option<Value>> {
        if self.step + 1 < ask.questions().len() {
            self.step += 1;
            return None;
        }
        Some(self.answers(ask))
    }

    /// The answers, by question: the options picked, then the words typed.
    pub fn answers(&self, ask: &Ask) -> Option<Value> {
        let mut answers = serde_json::Map::new();
        for (qi, (text, header, labels, multi)) in ask.questions().into_iter().enumerate() {
            let has = |l: &str| self.picks.iter().any(|p| p.0 == qi && p.1 == l);
            let mut picked: Vec<String> = labels.into_iter().filter(|l| has(l)).collect();
            if has(TYPED) {
                picked.extend(self.typed.get(&qi).map(|t| t.trim().to_owned()).filter(|t| !t.is_empty()));
            }
            let Some(first) = picked.first().cloned() else { continue };
            let key = if text.is_empty() { header } else { text };
            answers.insert(key, if multi { json!(picked) } else { json!(first) });
        }
        (!answers.is_empty()).then_some(Value::Object(answers))
    }

    /// The question card's values (`q_*`).
    pub fn vars(&self, ask: &Ask) -> Vars {
        let questions = ask.questions();
        let total = questions.len();
        let step = self.step.min(total.saturating_sub(1));
        let (text, header, labels, _) = questions.get(step).cloned().unwrap_or_default();
        let options = labels
            .iter()
            .enumerate()
            .map(|(i, label)| {
                let (shown, recommended) = match label.strip_suffix("(Recommended)") {
                    Some(l) => (l.trim_end().to_owned(), true),
                    None => (label.clone(), false),
                };
                Vars::default()
                    .var("n", (i + 1).to_string())
                    .var("label", shown)
                    .var("recommended", recommended)
                    .var("about", option_about(ask, step, i))
                    .var("on", self.picks.iter().any(|p| p.0 == step && p.1 == *label))
            })
            .collect();
        let current = self.answered(step);
        let any = (0..total).any(|q| self.answered(q));
        let last = step + 1 >= total;
        let confirm = match (last, current, any) {
            (false, true, _) => "Next",
            (false, false, _) => "Skip",
            (true, true, _) => "Submit",
            (true, false, true) => "Skip and submit",
            (true, false, false) => "Skip",
        };
        let typed_on = self.picks.iter().any(|p| p.0 == step && p.1 == TYPED) && current;
        Vars::default()
            .var("asking", false)
            .var("questioning", true)
            .var("q_folded", self.folded)
            .var("q_text", if text.is_empty() { header } else { text })
            .var("q_many", total > 1)
            .var("q_multi", questions.get(step).is_some_and(|q| q.3))
            .var("q_pos", (step + 1).to_string())
            .var("q_total", total.to_string())
            .var("q_answered", current)
            .var("q_has_prev", step > 0)
            .var("q_has_next", !last)
            .var("q_has_options", !labels.is_empty())
            .list("q_options", options)
            .var("q_typed_on", typed_on)
            .var("q_filled", current)
            .var("q_confirm", confirm)
    }

    /// The label of option `n` (from 0) of the question shown.
    pub fn option(&self, ask: &Ask, n: usize) -> Option<String> {
        ask.questions().get(self.step).and_then(|q| q.2.get(n).cloned())
    }
}

/// What the user picked on a form, by field: the choices and yes/no.
pub type FormPicks = HashMap<usize, Value>;

/// Pick `value` for field `fi` of form `e`: one of a field of many choices
/// goes on or off; the rest replace what was picked.
pub fn form_pick(e: &Elicit, picks: &mut FormPicks, fi: usize, value: Value) {
    let many = matches!(e.fields.get(fi).map(|f| &f.kind), Some(FieldKind::Choice { many: true, .. }));
    if many {
        let slot = picks.entry(fi).or_insert_with(|| Value::Array(Vec::new()));
        if let Value::Array(list) = slot {
            match list.iter().position(|v| *v == value) {
                Some(at) => {
                    list.remove(at);
                },
                None => list.push(value),
            }
        }
    } else {
        picks.insert(fi, value);
    }
}

/// What form `e` sends, from the choices picked and the text typed in each
/// field (`text`); or the titles of the fields it still wants.
pub fn form_content(e: &Elicit, picks: &FormPicks, text: &dyn Fn(usize) -> String) -> Result<Value, Vec<String>> {
    let mut content = serde_json::Map::new();
    let mut wanting = Vec::new();
    for (fi, f) in e.fields.iter().enumerate() {
        let value = match &f.kind {
            FieldKind::Text | FieldKind::Number { .. } => {
                let text = text(fi).trim().to_owned();
                match (&f.kind, text.is_empty()) {
                    (_, true) => None,
                    (FieldKind::Number { integer: true }, _) => match text.parse::<i64>() {
                        Ok(n) => Some(json!(n)),
                        Err(_) => {
                            wanting.push(f.title.clone());
                            continue;
                        },
                    },
                    (FieldKind::Number { .. }, _) => match text.parse::<f64>() {
                        Ok(n) => Some(json!(n)),
                        Err(_) => {
                            wanting.push(f.title.clone());
                            continue;
                        },
                    },
                    _ => Some(Value::String(text)),
                }
            },
            FieldKind::Bool => picks.get(&fi).cloned().or_else(|| f.default.clone()),
            FieldKind::Choice { many, .. } => match picks.get(&fi).cloned().or_else(|| f.default.clone()) {
                Some(Value::Array(a)) if *many && a.is_empty() => None,
                v => v,
            },
        };
        match value {
            Some(v) => {
                content.insert(f.name.clone(), v);
            },
            None if f.required => wanting.push(f.title.clone()),
            None => {},
        }
    }
    if wanting.is_empty() { Ok(Value::Object(content)) } else { Err(wanting) }
}

/// What an entry of a form's `fields` list is: a field's text box (its
/// index), or an option (its field and value).
#[derive(Debug, Clone, PartialEq)]
pub enum FormItem {
    Input(usize),
    Option(usize, Value),
}

/// Form `e` as its row draws it: the template, its values, and what each
/// entry of its `fields` list is. An answered one is a line, as an
/// answered request's (`chat.receipt`). `text`: the words in each field.
pub fn elicit_vars(e: &Elicit, picks: &FormPicks, text: &dyn Fn(usize) -> String) -> (&'static str, Vars, Vec<FormItem>) {
    let server = if e.server.is_empty() { "An MCP server" } else { e.server.as_str() };
    if let Some(answer) = &e.answer {
        let (icon, words) = match answer {
            ElicitAnswer::Accept(_) if e.url.is_some() => ("shield-check", format!("You opened {server}'s page")),
            ElicitAnswer::Accept(_) => ("shield-check", format!("You sent {server}'s form")),
            ElicitAnswer::Decline => ("shield-x", format!("You declined {server}'s form")),
            ElicitAnswer::Withdrawn => ("shield-minus", format!("{server} withdrew its form")),
        };
        return ("chat.receipt", Vars::default().var("icon", icon).var("before", words), Vec::new());
    }
    // Each field flat: its title and box, or its options (the first carries the title).
    let mut fields = Vec::new();
    let mut items = Vec::new();
    for (fi, f) in e.fields.iter().enumerate() {
        let title = if f.required { format!("{} *", f.title) } else { f.title.clone() };
        let head = |item: Vars| item.var("label", title.as_str()).var("description", f.description.as_str());
        let choices: Vec<(Value, String)> = match &f.kind {
            FieldKind::Bool => vec![(json!(true), "Yes".into()), (json!(false), "No".into())],
            FieldKind::Choice { options, .. } => options.clone(),
            FieldKind::Text | FieldKind::Number { .. } => {
                fields.push(head(Vars::default()).var("input", true).var("value", text(fi)));
                items.push(FormItem::Input(fi));
                continue;
            },
        };
        let picked = picks.get(&fi).or(f.default.as_ref());
        for (oi, (value, label)) in choices.into_iter().enumerate() {
            let on = match picked {
                Some(Value::Array(list)) => list.contains(&value),
                Some(v) => *v == value,
                None => false,
            };
            let mut item = Vars::default().var("option", label).var("picked", on);
            if oi == 0 {
                item = head(item);
            }
            items.push(FormItem::Option(fi, value));
            fields.push(item);
        }
    }
    let wanting = match (&e.url, form_content(e, picks, text)) {
        (Some(_), _) | (_, Ok(_)) => String::new(),
        (None, Err(w)) => format!("Still wanted: {}", w.join(", ")),
    };
    let vars = Vars::default()
        .var("title", format!("{server} asks for your input"))
        .var("message", e.message.as_str())
        .var("url", e.url.clone().unwrap_or_default())
        .var("openable", e.url.as_deref().is_some_and(web_url))
        .var("wanting", wanting.clone())
        .var("complete", wanting.is_empty())
        .var("has_fields", !fields.is_empty())
        .list("fields", fields);
    ("chat.elicit", vars, items)
}

/// `url` is a web page (http or https): the only kind a form may open.
pub fn web_url(url: &str) -> bool {
    let scheme = url.split_once(':').map(|(s, _)| s.to_ascii_lowercase());
    matches!(scheme.as_deref(), Some("http" | "https")) && url[url.find(':').unwrap_or(0)..].starts_with("://")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn questions() -> Ask {
        Ask {
            request_id: "r".into(),
            tool_name: "AskUserQuestion".into(),
            input: json!({ "questions": [
                { "question": "Which?", "header": "Pick", "options": [{ "label": "A" }, { "label": "B (Recommended)" }], "multiSelect": false },
                { "question": "Also?", "header": "More", "options": [{ "label": "X" }, { "label": "Y" }], "multiSelect": true },
            ] }),
            tool_use_id: None,
            suggestions: Value::Null,
            answer: None,
            agent: None,
        }
    }

    #[test]
    fn a_question_card_picks_steps_and_answers() {
        let ask = questions();
        let mut q = Question::default();
        assert_eq!(q.vars(&ask).get("q_confirm"), Some(&crate::timeline::Var::Text("Skip".into())));
        // One answer: it moves on.
        assert!(q.pick(&ask, "A"));
        assert!(q.advance(&ask).is_none());
        assert_eq!(q.step, 1);
        // Many: picks add up; typed words count too.
        assert!(!q.pick(&ask, "X"));
        assert!(q.set_typed(&ask, "and Z"));
        let answers = q.advance(&ask).expect("the last").expect("answers");
        assert_eq!(answers, json!({ "Which?": "A", "Also?": ["X", "and Z"] }));
    }

    #[test]
    fn a_question_answered_by_nothing_is_dismissed() {
        let ask = questions();
        let mut q = Question::default();
        q.go(&ask, 9);
        assert_eq!(q.step, 1);
        assert_eq!(q.advance(&ask), Some(None));
    }
}
