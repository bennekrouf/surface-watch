//! Records a probe run persists, and the stored request/response evidence.
//!
//! A probe is traffic SurfaceWatch *generates*, not traffic it observed, so it
//! is kept apart from `Capture` (see `model::Capture`). Each probe stores the
//! exact exchange it made — redacted the way HAR imports are — so a finding
//! promoted from a probe can still point at the bytes that justify it.

use crate::surface::EndpointKey;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Which active check produced a result. Kept small on purpose: only
/// `Unauthenticated` is implemented; the other two are defined so the enum,
/// the CLI and the stored records are forward-compatible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CheckKind {
    /// Re-send an observed GET/OPTIONS with no credentials; a 2xx is a lead.
    Unauthenticated,
    /// Re-send with a foreign `Origin` and read the CORS response headers.
    CorsReflection,
    /// Confirm security headers on a live response.
    SecurityHeaders,
}

impl CheckKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            CheckKind::Unauthenticated => "unauth",
            CheckKind::CorsReflection => "cors",
            CheckKind::SecurityHeaders => "headers",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "unauth" | "unauthenticated" => Some(CheckKind::Unauthenticated),
            "cors" | "cors-reflection" => Some(CheckKind::CorsReflection),
            "headers" | "security-headers" => Some(CheckKind::SecurityHeaders),
            _ => None,
        }
    }
}

/// How aggressive a run is allowed to be. Only `SafeReadOnly` exists today:
/// GET/OPTIONS, no payloads, no parameter mutation. A future state-changing
/// mode would be a new variant gated behind its own consent flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProbeMode {
    SafeReadOnly,
}

/// What a probe concluded about one endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProbeOutcome {
    /// Worth a tester's eyes — e.g. 2xx to an unauthenticated admin call.
    Finding,
    /// Behaved as a protected endpoint should — e.g. 401/403, login redirect.
    Expected,
    /// Could not tell — network error, 404, 429, 5xx.
    Inconclusive,
}

impl ProbeOutcome {
    pub fn label(&self) -> &'static str {
        match self {
            ProbeOutcome::Finding => "FINDING",
            ProbeOutcome::Expected => "expected",
            ProbeOutcome::Inconclusive => "inconclusive",
        }
    }

    pub fn is_finding(&self) -> bool {
        matches!(self, ProbeOutcome::Finding)
    }
}

/// The request half of a stored exchange. Values are never kept — only that a
/// credential header was, or was not, sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvRequest {
    pub method: String,
    pub url: String,
    /// Names of the headers SurfaceWatch sent (it sends no credentials).
    pub sent_header_names: Vec<String>,
    /// Whether an `Authorization` header was sent. Always false in v1.
    pub authorization_sent: bool,
}

/// The response half of a stored exchange. Credential-bearing header values
/// (`set-cookie`) are redacted to a marker; names are kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvResponse {
    pub status: u16,
    pub headers: std::collections::BTreeMap<String, String>,
    /// A bounded prefix of the body, for context. Never a full dump.
    pub body_prefix: String,
    pub body_truncated: bool,
}

/// One probe's request and response, stored verbatim (redacted) for citation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeEvidence {
    /// Content hash of the exchange, `pb_<hex>`.
    pub id: String,
    pub request: EvRequest,
    /// `None` when the request never got a response (network error, timeout).
    pub response: Option<EvResponse>,
    /// Set when the request failed before a response.
    #[serde(default)]
    pub error: Option<String>,
}

/// One endpoint's result within a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeResult {
    pub check: CheckKind,
    pub endpoint: EndpointKey,
    pub outcome: ProbeOutcome,
    /// Plain-words explanation a reader can judge without knowing the rule.
    pub detail: String,
    /// The stored `ProbeEvidence` this result rests on.
    pub evidence_id: String,
}

/// Versions behind a run, for the report.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeToolchain {
    pub probe: Option<String>,
}

/// One operator-triggered active-check run against a target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeRun {
    pub id: String,
    pub target_id: String,
    pub started_at: DateTime<Utc>,
    pub mode: ProbeMode,
    /// The capture whose surface seeded the list of endpoints to probe.
    pub seed_capture_id: String,
    pub checks: Vec<CheckKind>,
    pub results: Vec<ProbeResult>,
    pub toolchain: ProbeToolchain,
}

impl ProbeRun {
    /// How many results are worth a tester's attention.
    pub fn findings(&self) -> usize {
        self.results
            .iter()
            .filter(|r| r.outcome.is_finding())
            .count()
    }
}
