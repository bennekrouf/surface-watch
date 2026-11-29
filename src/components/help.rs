//! A small "?" affordance that reveals why a feature exists and how to use it.
//!
//! One per use case, placed beside its title. Clicking toggles a short popover
//! anchored to the button; clicking again dismisses it. The copy stays terse on
//! purpose: two lines, why then how, short sentences.

use dioxus::prelude::*;

#[component]
pub fn Help(why: &'static str, how: &'static str) -> Element {
    let mut open = use_signal(|| false);
    rsx! {
        span { class: "help-wrap",
            button {
                class: "help-btn",
                r#type: "button",
                title: "Why this is here and how to use it",
                onclick: move |_| open.set(!open()),
                "?"
            }
            if open() {
                div { class: "help-pop",
                    p { class: "help-line",
                        span { class: "help-k", "Why — " }
                        "{why}"
                    }
                    p { class: "help-line",
                        span { class: "help-k", "How — " }
                        "{how}"
                    }
                }
            }
        }
    }
}
