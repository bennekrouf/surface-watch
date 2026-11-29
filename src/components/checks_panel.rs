//! The "Run checks" panel: operator-triggered active checks on a target.
//!
//! It mirrors the capture flow — a button, a status notice, a result list —
//! but sends requests of its own (unauthenticated replay, CORS reflection,
//! security headers). Like a capture, it is refused outside the test window,
//! and it does nothing until the operator clicks. The heavy work runs on a
//! blocking task so the UI stays responsive.

use crate::components::help::Help;
use chrono::Utc;
use dioxus::prelude::*;
use surfacewatch_core::{
    model::{Engagement, Target},
    probe::{self, CheckKind, ProbeConfig, ProbeOutcome, ProbeRun},
    watch,
};

#[derive(Clone, PartialEq)]
enum State {
    Idle,
    Running,
    Done(ProbeRun),
    Failed(String),
}

/// Every check the panel runs. Kept in one place so the button and the run
/// agree on the set.
const KINDS: &[CheckKind] = &[
    CheckKind::Unauthenticated,
    CheckKind::CorsReflection,
    CheckKind::SecurityHeaders,
];

#[component]
pub fn ChecksPanel(engagement: Engagement, target: Target) -> Element {
    let mut state = use_signal(|| State::Idle);
    let window_open = engagement.window_allows(Utc::now().date_naive());
    let running = matches!(state(), State::Running);

    let run_checks = {
        let engagement = engagement.clone();
        let target = target.clone();
        move |_| {
            let engagement = engagement.clone();
            let target = target.clone();
            state.set(State::Running);
            spawn(async move {
                let res = tokio::task::spawn_blocking(move || {
                    let dir = watch::target_dir(&engagement.id, &target.id);
                    let (surface, used) = watch::merged_surface(&dir, &target.origin)?;
                    let seed = used.last().map(|c| c.id.clone()).ok_or_else(|| {
                        "No capture to seed from. Capture or import one first.".to_string()
                    })?;
                    probe::run_checks(
                        &engagement,
                        &target,
                        &surface,
                        &seed,
                        KINDS,
                        &ProbeConfig::default(),
                    )
                })
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r);
                match res {
                    Ok(run) => state.set(State::Done(run)),
                    Err(e) => state.set(State::Failed(e)),
                }
            });
        }
    };

    rsx! {
        div { class: "checks",
            div { class: "hd",
                div { class: "titles",
                    h3 { "Active checks" }
                    span { class: "muted small",
                        "Sends GET/OPTIONS of its own to settle the passive leads: unauthenticated replay, CORS reflection, security headers."
                    }
                }
                div { class: "row",
                    button {
                        class: "btn",
                        disabled: running || !window_open,
                        title: if window_open {
                            "Re-send observed read-only endpoints under controlled conditions"
                        } else {
                            "Active checks are refused outside the engagement's test window"
                        },
                        onclick: run_checks,
                        if running {
                            "Running…"
                        } else {
                            "Run checks"
                        }
                    }
                    Help {
                        why: "A capture only records traffic. It cannot tell if an endpoint is actually protected. These checks send a few requests to settle that.",
                        how: "Click Run checks. It replays read-only endpoints with no auth, from a foreign origin, and inspects security headers. Findings are leads to confirm, not verdicts. Runs only inside the test window.",
                    }
                }
            }

            p { class: "muted small", "Authorised by: {engagement.authorisation}" }

            match state() {
                State::Idle => rsx! {},
                State::Running => rsx! {
                    div { class: "notice", "Probing read-only endpoints… this makes live requests to {target.origin}." }
                },
                State::Failed(err) => rsx! {
                    div { class: "notice bad-notice",
                        strong { "That did not work. " }
                        "{err}"
                    }
                },
                State::Done(run) => rsx! {
                    ResultList { run }
                },
            }
        }
    }
}

#[component]
fn ResultList(run: ProbeRun) -> Element {
    let findings = run.findings();
    // Findings first, then the rest in the order they were probed.
    let mut rows = run.results.clone();
    rows.sort_by_key(|r| match r.outcome {
        ProbeOutcome::Finding => 0,
        ProbeOutcome::Inconclusive => 1,
        ProbeOutcome::Expected => 2,
    });

    rsx! {
        div { class: "diff",
            div { class: "summary",
                span { class: "big", "{findings}" }
                span {
                    " finding{plural(findings)} · {run.results.len()} endpoint{plural(run.results.len())} probed"
                }
            }
            if run.results.is_empty() {
                div { class: "nochange",
                    span { class: "pill ok", "nothing to probe" }
                    span { class: "muted",
                        "No read-only endpoint in this target's surface. Import a connected HAR first."
                    }
                }
            }
            for r in rows {
                div { class: "li", key: "{r.check.as_str()} {r.endpoint}",
                    span { class: "pill {tone(r.outcome)}", "{r.outcome.label()}" }
                    div { class: "w",
                        span { class: "mono", "{r.endpoint.method} {r.endpoint.path}" }
                        span { class: "note", "{r.check.as_str()} — {r.detail}" }
                    }
                }
            }
        }
    }
}

fn tone(outcome: ProbeOutcome) -> &'static str {
    match outcome {
        ProbeOutcome::Finding => "bad",
        ProbeOutcome::Inconclusive => "warn",
        ProbeOutcome::Expected => "ok",
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}
