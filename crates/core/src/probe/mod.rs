//! Active checks: operator-triggered requests that turn a passive lead into a
//! verdict, without becoming a fuzzer.
//!
//! The passive pipeline (`rea`/`har` → `surface` → `flags` → `diff`) only ever
//! observes the app's own traffic. A flag like `SensitivePath` therefore says
//! "an admin path answered 2xx *in the capture*" — which, for a HAR recorded
//! while signed in, cannot tell an authenticated 200 from an open one. This
//! module sends the request again, under controlled conditions, to settle it.
//!
//! Design and safety model: `docs/active-checks-design.md`.
//!
//! Boundaries (enforced here and in [`client`]):
//! * read-only — GET/OPTIONS only, no payloads, no parameter mutation;
//! * authorised — refused outside the engagement's test window, exactly as a
//!   capture is;
//! * operator-triggered — nothing here runs on its own; the MCP never calls it.

mod checks;
mod client;
mod model;
mod store;

pub use client::{Exchange, ProbeClient, ProbeConfig};
pub use model::{
    CheckKind, EvRequest, EvResponse, ProbeEvidence, ProbeMode, ProbeOutcome, ProbeResult,
    ProbeRun, ProbeToolchain,
};
pub use store::{list_runs, probes_dir, run_dir};

use crate::model::{Engagement, Target};
use crate::surface::{EndpointKey, Surface};
use chrono::Utc;

/// One active check: which endpoints of a surface it applies to, and how it
/// judges one of them. Object-safe so checks can be held as `Box<dyn Check>`.
pub trait Check {
    fn kind(&self) -> CheckKind;
    /// The endpoints of `surface` this check should probe, best first.
    fn targets<'a>(&self, surface: &'a Surface) -> Vec<&'a EndpointKey>;
    /// Probe one endpoint, returning the judged result and its evidence.
    fn run(
        &self,
        client: &ProbeClient,
        origin: &str,
        key: &EndpointKey,
    ) -> (ProbeResult, ProbeEvidence);
}

/// The check behind a kind, or `None` when it is defined but not yet built.
fn check_for(kind: CheckKind) -> Option<Box<dyn Check>> {
    match kind {
        CheckKind::Unauthenticated => Some(Box::new(checks::Unauthenticated)),
        CheckKind::CorsReflection => Some(Box::new(checks::CorsReflection)),
        CheckKind::SecurityHeaders => Some(Box::new(checks::SecurityHeaders)),
    }
}

/// Run the given checks against `target`, seeded from `surface`, and persist a
/// [`ProbeRun`] with its evidence. Blocking and rate-limited.
///
/// Refused outside the engagement's test window, with the same wording as a
/// capture (`watch::capture_target`), so scope is enforced in one voice.
pub fn run_checks(
    engagement: &Engagement,
    target: &Target,
    surface: &Surface,
    seed_capture_id: &str,
    kinds: &[CheckKind],
    config: &ProbeConfig,
) -> Result<ProbeRun, String> {
    let now = Utc::now();
    if !engagement.window_allows(now.date_naive()) {
        return Err(format!(
            "{} is outside the test window of {}",
            now.date_naive(),
            engagement.name
        ));
    }

    let client = ProbeClient::new(config)?;
    let run_id = store::new_run_id(&engagement.id, &target.id, now);
    let dir = store::run_dir(&engagement.id, &target.id, &run_id);

    let mut results = vec![];
    for kind in kinds {
        let check = check_for(*kind)
            .ok_or_else(|| format!("check {:?} is not implemented yet", kind.as_str()))?;
        for key in check.targets(surface) {
            let (result, evidence) = check.run(&client, &target.origin, key);
            let json = serde_json::to_string_pretty(&evidence).map_err(|e| e.to_string())?;
            let path = dir.join("evidence").join(format!("{}.json", evidence.id));
            crate::store::write_private(&path, &json).map_err(|e| e.to_string())?;
            results.push(result);
        }
    }

    let run = ProbeRun {
        id: run_id,
        target_id: target.id.clone(),
        started_at: now,
        mode: ProbeMode::SafeReadOnly,
        seed_capture_id: seed_capture_id.to_string(),
        checks: kinds.to_vec(),
        results,
        toolchain: ProbeToolchain {
            probe: Some(env!("CARGO_PKG_VERSION").to_string()),
        },
    };
    store::save_run(&dir, &run)?;
    Ok(run)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn engagement(end: &str) -> Engagement {
        Engagement {
            id: "e".into(),
            client: "c".into(),
            name: "E".into(),
            window_start: None,
            window_end: NaiveDate::parse_from_str(end, "%Y-%m-%d").ok(),
            authorisation: "owner".into(),
            targets: vec![],
        }
    }

    fn target() -> Target {
        Target {
            id: "t".into(),
            origin: "https://example.test".into(),
            label: "T".into(),
            profile: crate::model::CaptureProfile::default(),
        }
    }

    #[test]
    fn a_run_outside_the_window_is_refused_before_any_request() {
        let e = engagement("2000-01-01");
        let err = run_checks(
            &e,
            &target(),
            &Surface::default(),
            "cap",
            &[CheckKind::Unauthenticated],
            &ProbeConfig::default(),
        )
        .unwrap_err();
        assert!(err.contains("outside the test window"), "got {err}");
    }

    #[test]
    fn every_defined_check_is_wired() {
        assert!(check_for(CheckKind::Unauthenticated).is_some());
        assert!(check_for(CheckKind::CorsReflection).is_some());
        assert!(check_for(CheckKind::SecurityHeaders).is_some());
    }
}
