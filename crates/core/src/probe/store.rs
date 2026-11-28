//! Where a probe run is persisted, beside the target's captures.
//!
//! ```text
//! targets/<target-id>/probes/<run-id>/probe.json             the ProbeRun record
//! targets/<target-id>/probes/<run-id>/evidence/<id>.json     one stored exchange
//! ```
//!
//! Runs live under their own `probes/` folder rather than `captures/`: a probe
//! is traffic SurfaceWatch generated, not an observation of the app, so it
//! must never be mistaken for a capture that seeds a surface.

use super::model::ProbeRun;
use crate::watch::target_dir;
use chrono::{DateTime, Utc};
use std::path::{Path, PathBuf};

/// The folder holding every probe run of one target.
pub fn probes_dir(engagement_id: &str, target_id: &str) -> PathBuf {
    target_dir(engagement_id, target_id).join("probes")
}

/// The folder holding one run: its record and evidence.
pub fn run_dir(engagement_id: &str, target_id: &str, run_id: &str) -> PathBuf {
    probes_dir(engagement_id, target_id).join(run_id)
}

/// A run id from the clock, made unique against runs already on disk so two
/// runs in the same second never collide.
pub fn new_run_id(engagement_id: &str, target_id: &str, now: DateTime<Utc>) -> String {
    let base = now.format("%Y%m%d-%H%M%S").to_string();
    let mut id = base.clone();
    let mut n = 2;
    while run_dir(engagement_id, target_id, &id).exists() {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

pub fn save_run(dir: &Path, run: &ProbeRun) -> Result<(), String> {
    let json = serde_json::to_string_pretty(run).map_err(|e| e.to_string())?;
    crate::store::write_private(&dir.join("probe.json"), &json).map_err(|e| e.to_string())
}

/// Every probe run of the target, oldest first. Unreadable records are skipped.
pub fn list_runs(engagement_id: &str, target_id: &str) -> Vec<ProbeRun> {
    let Ok(entries) = std::fs::read_dir(probes_dir(engagement_id, target_id)) else {
        return vec![];
    };
    let mut out: Vec<ProbeRun> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| std::fs::read_to_string(e.path().join("probe.json")).ok())
        .filter_map(|text| serde_json::from_str(&text).ok())
        .collect();
    out.sort_by(|a, b| (a.started_at, &a.id).cmp(&(b.started_at, &b.id)));
    out
}
