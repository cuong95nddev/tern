//! Workspace Status widget (part `workspace_status`, template of the same
//! name): one line with what changed in the workspace's repos (files, lines
//! added and removed) and the services that run there with their ports.
//! The numbers come from the workspace's [`ChangesView`] and [`ServicesView`].

use gpui_kit::*;

use crate::changes_view::{ChangeSummary, ChangesView};
use crate::services_view::{ServiceRow, ServicesView};
use crate::template::{self, Framed};

/// What a click on the widget asks of its workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusEvent {
    /// Show the Changes panel.
    OpenChanges,
    /// Show the Services panel.
    OpenServices,
}

pub struct WorkspaceStatusView {
    changes: Entity<ChangesView>,
    services: Entity<ServicesView>,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

impl EventEmitter<StatusEvent> for WorkspaceStatusView {}

impl Focusable for WorkspaceStatusView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl WorkspaceStatusView {
    pub fn new(changes: Entity<ChangesView>, services: Entity<ServicesView>, cx: &mut Context<Self>) -> Self {
        let subs = vec![cx.observe(&changes, |_, _, cx| cx.notify()), cx.observe(&services, |_, _, cx| cx.notify())];
        Self { changes, services, focus: cx.focus_handle(), _subs: subs }
    }
}

/// The widget's values: `has_repo`, `files`, `clean`, `added`, `removed`,
/// `services` (how many run), `services_on`, and list `ports` (`port`).
pub fn status_scope(sum: &ChangeSummary, running: &[&ServiceRow]) -> template::Scope {
    let ports: Vec<template::Scope> = running
        .iter()
        .flat_map(|r| r.ports.iter())
        .enumerate()
        .map(|(i, p)| template::Scope::new(format!("workspace-status-port-{p}")).var("port", p.to_string()).at(i))
        .collect();
    template::Scope::new("workspace_status")
        .var("has_repo", sum.repos > 0)
        .var("files", sum.files.to_string())
        .var("clean", sum.files == 0)
        .var("added", sum.added as f64)
        .var("removed", sum.removed as f64)
        .var("services", running.len().to_string())
        .var("services_on", !running.is_empty())
        .numbered("ports", ports)
}

impl Render for WorkspaceStatusView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sum = self.changes.read(cx).summary();
        let services = self.services.read(cx);
        let running: Vec<&ServiceRow> = services.running().collect();
        let ports: Vec<u16> = running.iter().flat_map(|r| r.ports.iter().copied()).collect();
        let scope = status_scope(&sum, &running);
        let focus = &self.focus;
        let me = cx.entity().downgrade();
        template::render(
            "workspace_status",
            scope,
            &mut |name, ix, f| match (name, f) {
                ("panel", Framed::Box(d)) => d.track_focus(focus).into_any_element(),
                ("changes" | "services", Framed::Box(d)) => {
                    let event = if name == "changes" { StatusEvent::OpenChanges } else { StatusEvent::OpenServices };
                    let me = me.clone();
                    d.id(SharedString::from(format!("workspace-status-{name}")))
                        .cursor_pointer()
                        .on_click(move |_, _, cx| {
                            let _ = me.update(cx, |_, cx| cx.emit(event.clone()));
                        })
                        .into_any_element()
                },
                ("port", Framed::Box(d)) => match ix.and_then(|i| ports.get(i)).copied() {
                    Some(port) => d
                        .id(SharedString::from(format!("workspace-status-port-{port}")))
                        .cursor_pointer()
                        .on_click(move |ev, window, cx| {
                            // Not the services row's click under it.
                            cx.stop_propagation();
                            crate::browser::open(
                                &format!("http://localhost:{port}"),
                                crate::browser::system_held(&ev.modifiers()),
                                window,
                                cx,
                            );
                        })
                        .into_any_element(),
                    None => d.into_any_element(),
                },
                (_, f) => f.into_any_element(),
            },
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    use tern_mux::proto::ServiceSpec;

    use super::{ChangeSummary, ServiceRow, status_scope, template};

    fn row(ports: &[u16]) -> ServiceRow {
        ServiceRow { id: 1, pid: 1, spec: ServiceSpec::default(), exited: false, exit_code: None, ports: ports.to_vec() }
    }

    #[test]
    fn status_scope_sums_changes_and_lists_ports() {
        let sum = ChangeSummary { repos: 1, files: 5, added: 412, removed: 188 };
        let (a, b) = (row(&[5173]), row(&[8080, 8081]));
        let s = status_scope(&sum, &[&a, &b]);
        assert_eq!(s.text_var("files").as_deref(), Some("5"));
        assert_eq!(s.text_var("services").as_deref(), Some("2"));
        assert_eq!(s.list_texts("ports", "port"), ["5173", "8080", "8081"]);
        let on = |s: &template::Scope, v: &str| s.text_var(v).as_deref() == Some("true");
        assert!(on(&s, "has_repo") && on(&s, "services_on") && !on(&s, "clean"));
        let none = status_scope(&ChangeSummary::default(), &[]);
        assert!(!on(&none, "has_repo") && on(&none, "clean") && !on(&none, "services_on"));
    }
}
