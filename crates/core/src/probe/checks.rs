//! The active checks: `Unauthenticated`, `CorsReflection` and
//! `SecurityHeaders`. Each consumes a built surface and a client and returns a
//! judged result plus the evidence it rests on. All three probe only the
//! read-only (GET/OPTIONS), non-templated endpoints the surface already saw.

use super::client::ProbeClient;
use super::model::{CheckKind, ProbeEvidence, ProbeOutcome, ProbeResult};
use super::Check;
use crate::surface::{EndpointKey, Surface};

/// Path words that name an area a tester checks first — used only to probe the
/// most interesting endpoints before the rest.
const SENSITIVE: &[&str] = &[
    "/admin",
    "/internal",
    "/debug",
    "/config",
    "/actuator",
    "/swagger",
    "/api-docs",
    "/metrics",
    "/console",
];

fn is_sensitive(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    SENSITIVE.iter().any(|w| lower.contains(w))
}

/// The endpoints every v1 check probes: GET/OPTIONS only (safe mode), and no
/// templated path (`:id`/`:hash`) since there is no concrete value to call.
/// Sensitive paths first; `sort_by_key` is stable, so the surface's own order
/// is kept within each group.
fn readable_targets(surface: &Surface) -> Vec<&EndpointKey> {
    let mut keys: Vec<&EndpointKey> = surface
        .endpoints
        .keys()
        .filter(|k| matches!(k.method.as_str(), "GET" | "OPTIONS"))
        .filter(|k| !k.path.contains(":id") && !k.path.contains(":hash"))
        .collect();
    keys.sort_by_key(|k| usize::from(!is_sensitive(&k.path)));
    keys
}

/// A response header by name, case-insensitively.
fn header<'a>(
    headers: &'a std::collections::BTreeMap<String, String>,
    name: &str,
) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// Re-send each observed GET/OPTIONS endpoint with no credentials. A GET
/// answered 2xx is a lead (reachable unauthenticated); 401/403 or a login
/// redirect is the protection working. An OPTIONS answered 2xx is *not* a
/// lead: a browser always sends the CORS preflight without credentials, so a
/// 200 there is the normal preflight and proves no unauthenticated data
/// access — the `CorsReflection` check judges OPTIONS on its own terms.
pub struct Unauthenticated;

impl Check for Unauthenticated {
    fn kind(&self) -> CheckKind {
        CheckKind::Unauthenticated
    }

    fn targets<'a>(&self, surface: &'a Surface) -> Vec<&'a EndpointKey> {
        readable_targets(surface)
    }

    fn run(
        &self,
        client: &ProbeClient,
        origin: &str,
        key: &EndpointKey,
    ) -> (ProbeResult, ProbeEvidence) {
        let url = format!("{}{}", origin.trim_end_matches('/'), key.path);
        let exchange = client.fetch(&key.method, &url);
        let (outcome, detail) = interpret_unauth(
            &key.method,
            exchange.status,
            exchange.evidence.error.as_deref(),
        );
        let result = ProbeResult {
            check: self.kind(),
            endpoint: key.clone(),
            outcome,
            detail,
            evidence_id: exchange.evidence.id.clone(),
        };
        (result, exchange.evidence)
    }
}

/// The foreign origin the CORS check announces. `.invalid` is reserved by RFC
/// 2606, so it can never be a real site the server legitimately allowlists.
const FOREIGN_ORIGIN: &str = "https://surfacewatch-probe.invalid";

/// Response headers a JSON/API response should carry. Page-level headers such
/// as CSP are judged on documents by the passive `flags`, not here.
const REQUIRED_RESPONSE_HEADERS: &[&str] = &["strict-transport-security", "x-content-type-options"];

/// Re-send with a foreign `Origin` and read the CORS response. An origin the
/// server reflects — worse still with credentials allowed — lets another site
/// read authenticated responses.
pub struct CorsReflection;

impl Check for CorsReflection {
    fn kind(&self) -> CheckKind {
        CheckKind::CorsReflection
    }

    fn targets<'a>(&self, surface: &'a Surface) -> Vec<&'a EndpointKey> {
        readable_targets(surface)
    }

    fn run(
        &self,
        client: &ProbeClient,
        origin: &str,
        key: &EndpointKey,
    ) -> (ProbeResult, ProbeEvidence) {
        let url = format!("{}{}", origin.trim_end_matches('/'), key.path);
        let exchange = client.fetch_with_origin(&key.method, &url, FOREIGN_ORIGIN);
        let (outcome, detail) = interpret_cors(
            &exchange.headers,
            exchange.status,
            exchange.evidence.error.as_deref(),
        );
        let result = ProbeResult {
            check: self.kind(),
            endpoint: key.clone(),
            outcome,
            detail,
            evidence_id: exchange.evidence.id.clone(),
        };
        (result, exchange.evidence)
    }
}

/// Confirm, on a live response, the security headers a passive capture may
/// have missed or shown stale.
pub struct SecurityHeaders;

impl Check for SecurityHeaders {
    fn kind(&self) -> CheckKind {
        CheckKind::SecurityHeaders
    }

    fn targets<'a>(&self, surface: &'a Surface) -> Vec<&'a EndpointKey> {
        readable_targets(surface)
    }

    fn run(
        &self,
        client: &ProbeClient,
        origin: &str,
        key: &EndpointKey,
    ) -> (ProbeResult, ProbeEvidence) {
        let url = format!("{}{}", origin.trim_end_matches('/'), key.path);
        let exchange = client.fetch(&key.method, &url);
        let (outcome, detail) = interpret_headers(
            &exchange.headers,
            exchange.status,
            exchange.evidence.error.as_deref(),
        );
        let result = ProbeResult {
            check: self.kind(),
            endpoint: key.clone(),
            outcome,
            detail,
            evidence_id: exchange.evidence.id.clone(),
        };
        (result, exchange.evidence)
    }
}

/// Judge an unauthenticated probe, aware of the method used. A 2xx to an
/// unauthenticated `OPTIONS` is a normal CORS preflight — the browser always
/// sends it without credentials, so it is never proof of unauthenticated data
/// access and must not be a finding. Every other case (any method, or a
/// non-2xx OPTIONS) is judged by [`interpret`] on status alone.
fn interpret_unauth(
    method: &str,
    status: Option<u16>,
    error: Option<&str>,
) -> (ProbeOutcome, String) {
    if method.eq_ignore_ascii_case("OPTIONS") {
        if let Some(s) = status {
            if (200..300).contains(&s) {
                return (
                    ProbeOutcome::Expected,
                    format!("answered {s} to an unauthenticated OPTIONS — a normal CORS preflight, not data access"),
                );
            }
        }
    }
    interpret(status, error)
}

fn interpret(status: Option<u16>, error: Option<&str>) -> (ProbeOutcome, String) {
    match status {
        Some(s) if (200..300).contains(&s) => (
            ProbeOutcome::Finding,
            format!("answered {s} with no credentials — reachable unauthenticated"),
        ),
        Some(s) if s == 401 || s == 403 => (
            ProbeOutcome::Expected,
            format!("answered {s} — refused the unauthenticated request"),
        ),
        Some(s) if (300..400).contains(&s) => (
            ProbeOutcome::Expected,
            format!("answered {s} — redirect, likely to a login"),
        ),
        Some(s) => (
            ProbeOutcome::Inconclusive,
            format!("answered {s} — not conclusive"),
        ),
        None => (
            ProbeOutcome::Inconclusive,
            error.unwrap_or("no response").to_string(),
        ),
    }
}

fn interpret_cors(
    headers: &std::collections::BTreeMap<String, String>,
    status: Option<u16>,
    error: Option<&str>,
) -> (ProbeOutcome, String) {
    if status.is_none() {
        return (
            ProbeOutcome::Inconclusive,
            error.unwrap_or("no response").to_string(),
        );
    }
    let acao = header(headers, "access-control-allow-origin");
    let credentials = header(headers, "access-control-allow-credentials")
        .map(|v| v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    match acao {
        Some(FOREIGN_ORIGIN) => {
            if credentials {
                (
                    ProbeOutcome::Finding,
                    "reflects an arbitrary Origin with credentials allowed — another site can read authenticated responses".to_string(),
                )
            } else {
                (
                    ProbeOutcome::Finding,
                    "reflects an arbitrary Origin (no credentials) — review whether cross-site reads are intended".to_string(),
                )
            }
        }
        Some("*") => {
            if credentials {
                (
                    ProbeOutcome::Finding,
                    "wildcard Access-Control-Allow-Origin with credentials — a misconfiguration"
                        .to_string(),
                )
            } else {
                (
                    ProbeOutcome::Expected,
                    "wildcard Access-Control-Allow-Origin, no credentials — a public endpoint"
                        .to_string(),
                )
            }
        }
        Some(other) => (
            ProbeOutcome::Expected,
            format!("allows a fixed origin ({other}), not the probe's"),
        ),
        None => (
            ProbeOutcome::Expected,
            "no Access-Control-Allow-Origin — not exposed cross-site".to_string(),
        ),
    }
}

fn interpret_headers(
    headers: &std::collections::BTreeMap<String, String>,
    status: Option<u16>,
    error: Option<&str>,
) -> (ProbeOutcome, String) {
    if status.is_none() {
        return (
            ProbeOutcome::Inconclusive,
            error.unwrap_or("no response").to_string(),
        );
    }
    let missing: Vec<&str> = REQUIRED_RESPONSE_HEADERS
        .iter()
        .copied()
        .filter(|h| header(headers, h).is_none())
        .collect();
    if missing.is_empty() {
        (
            ProbeOutcome::Expected,
            "carries the expected security response headers".to_string(),
        )
    } else {
        (
            ProbeOutcome::Finding,
            format!("missing security header(s): {}", missing.join(", ")),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_2xx_without_auth_is_a_finding() {
        let (o, _) = interpret(Some(200), None);
        assert_eq!(o, ProbeOutcome::Finding);
    }

    #[test]
    fn an_unauthenticated_options_200_is_a_preflight_not_a_finding() {
        // An OPTIONS answered 2xx with no credentials is a normal CORS
        // preflight, not evidence of unauthenticated data access.
        assert_eq!(
            interpret_unauth("OPTIONS", Some(200), None).0,
            ProbeOutcome::Expected
        );
        assert_eq!(
            interpret_unauth("OPTIONS", Some(204), None).0,
            ProbeOutcome::Expected
        );
        // A GET answered 2xx without auth is still a real lead.
        assert_eq!(
            interpret_unauth("GET", Some(200), None).0,
            ProbeOutcome::Finding
        );
        // A non-2xx OPTIONS falls through to the normal status interpretation.
        assert_eq!(
            interpret_unauth("OPTIONS", Some(401), None).0,
            ProbeOutcome::Expected
        );
        assert_eq!(
            interpret_unauth("OPTIONS", Some(404), None).0,
            ProbeOutcome::Inconclusive
        );
    }

    #[test]
    fn a_401_or_403_is_expected() {
        assert_eq!(interpret(Some(401), None).0, ProbeOutcome::Expected);
        assert_eq!(interpret(Some(403), None).0, ProbeOutcome::Expected);
    }

    #[test]
    fn a_redirect_is_expected_as_a_login() {
        assert_eq!(interpret(Some(302), None).0, ProbeOutcome::Expected);
    }

    #[test]
    fn a_404_or_error_is_inconclusive() {
        assert_eq!(interpret(Some(404), None).0, ProbeOutcome::Inconclusive);
        assert_eq!(
            interpret(None, Some("timed out")).0,
            ProbeOutcome::Inconclusive
        );
    }

    fn headers(pairs: &[(&str, &str)]) -> std::collections::BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    #[test]
    fn a_reflected_origin_with_credentials_is_a_finding() {
        let h = headers(&[
            ("access-control-allow-origin", FOREIGN_ORIGIN),
            ("access-control-allow-credentials", "true"),
        ]);
        assert_eq!(interpret_cors(&h, Some(200), None).0, ProbeOutcome::Finding);
    }

    #[test]
    fn a_reflected_origin_is_a_finding_even_without_credentials() {
        let h = headers(&[("access-control-allow-origin", FOREIGN_ORIGIN)]);
        assert_eq!(interpret_cors(&h, Some(200), None).0, ProbeOutcome::Finding);
    }

    #[test]
    fn a_public_wildcard_without_credentials_is_expected() {
        let h = headers(&[("access-control-allow-origin", "*")]);
        assert_eq!(
            interpret_cors(&h, Some(200), None).0,
            ProbeOutcome::Expected
        );
    }

    #[test]
    fn no_cors_header_is_expected() {
        assert_eq!(
            interpret_cors(&headers(&[]), Some(200), None).0,
            ProbeOutcome::Expected
        );
    }

    #[test]
    fn missing_security_headers_is_a_finding_present_ones_are_expected() {
        assert_eq!(
            interpret_headers(&headers(&[]), Some(200), None).0,
            ProbeOutcome::Finding
        );
        let full = headers(&[
            ("strict-transport-security", "max-age=63072000"),
            ("x-content-type-options", "nosniff"),
        ]);
        assert_eq!(
            interpret_headers(&full, Some(200), None).0,
            ProbeOutcome::Expected
        );
    }

    #[test]
    fn templated_and_writing_endpoints_are_not_probed() {
        let mut surface = Surface::default();
        for (m, p) in [
            ("GET", "/api/admin/users"),
            ("GET", "/api/link/:hash"),
            ("POST", "/api/user/signup-source"),
            ("OPTIONS", "/api/admin/stats"),
        ] {
            surface.endpoints.insert(
                EndpointKey {
                    method: m.to_string(),
                    path: p.to_string(),
                },
                crate::surface::Endpoint::default(),
            );
        }
        let picked: Vec<String> = Unauthenticated
            .targets(&surface)
            .iter()
            .map(|k| k.to_string())
            .collect();
        assert!(picked.contains(&"GET /api/admin/users".to_string()));
        assert!(picked.contains(&"OPTIONS /api/admin/stats".to_string()));
        assert!(!picked.iter().any(|k| k.contains(":hash")));
        assert!(!picked.iter().any(|k| k.starts_with("POST")));
        // Sensitive admin path comes before a non-sensitive one.
        assert_eq!(
            picked.first().map(String::as_str),
            Some("GET /api/admin/users")
        );
    }
}
