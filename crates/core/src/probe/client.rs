//! The HTTP client every active check goes through.
//!
//! It is the one place that touches the network, so every guardrail lives
//! here: a method allowlist (GET/OPTIONS only), no redirect following, a rate
//! limiter, an identifiable user agent, and redaction of credential-bearing
//! response headers. Checks never build their own client.

use super::model::{EvRequest, EvResponse, ProbeEvidence};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Most of a response body SurfaceWatch keeps, for context in the report.
const MAX_BODY: usize = 2000;

/// How an active run may behave. Conservative defaults; the UI/CLI may lower
/// the rate but cannot widen the method allowlist (that is compiled in).
#[derive(Debug, Clone)]
pub struct ProbeConfig {
    pub rate_per_sec: u32,
    pub timeout_ms: u64,
    pub user_agent: String,
}

impl Default for ProbeConfig {
    fn default() -> Self {
        ProbeConfig {
            rate_per_sec: 3,
            timeout_ms: 10_000,
            user_agent: format!("SurfaceWatch-probe/{}", env!("CARGO_PKG_VERSION")),
        }
    }
}

/// One request's captured result: its evidence, plus the bits a check reads to
/// decide an outcome. `status` is `None` when no response arrived.
pub struct Exchange {
    pub evidence: ProbeEvidence,
    pub status: Option<u16>,
    pub headers: BTreeMap<String, String>,
}

pub struct ProbeClient {
    http: reqwest::blocking::Client,
    min_interval: Duration,
    last: Mutex<Option<Instant>>,
}

impl ProbeClient {
    pub fn new(cfg: &ProbeConfig) -> Result<Self, String> {
        let http = reqwest::blocking::Client::builder()
            // An active check reports whether an endpoint is reachable, not
            // where it redirects: follow nothing, so a 302-to-login reads as
            // the protection it is rather than as the login page's 200.
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(cfg.user_agent.clone())
            .timeout(Duration::from_millis(cfg.timeout_ms))
            .build()
            .map_err(|e| e.to_string())?;
        let min_interval = if cfg.rate_per_sec == 0 {
            Duration::ZERO
        } else {
            Duration::from_millis(1000 / u64::from(cfg.rate_per_sec))
        };
        Ok(ProbeClient {
            http,
            min_interval,
            last: Mutex::new(None),
        })
    }

    /// Sleep so requests stay under the configured rate.
    fn throttle(&self) {
        if self.min_interval.is_zero() {
            return;
        }
        // A poisoned lock only means a probe panicked mid-wait; the timing
        // state behind it is advisory, so recovering beats propagating.
        let mut guard = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(prev) = *guard {
            let elapsed = prev.elapsed();
            if elapsed < self.min_interval {
                std::thread::sleep(self.min_interval - elapsed);
            }
        }
        *guard = Some(Instant::now());
    }

    /// Send one benign request. `method` must be GET or OPTIONS; anything else
    /// is refused here, not at the call site, so the safe-mode boundary holds
    /// even if a future check passes the wrong verb.
    pub fn fetch(&self, method: &str, url: &str) -> Exchange {
        self.send(method, url, None)
    }

    /// Like [`ProbeClient::fetch`], but sends an `Origin` header — the CORS
    /// check uses it to see whether the server reflects an arbitrary origin.
    pub fn fetch_with_origin(&self, method: &str, url: &str, origin: &str) -> Exchange {
        self.send(method, url, Some(origin))
    }

    fn send(&self, method: &str, url: &str, origin: Option<&str>) -> Exchange {
        let mut sent_header_names = vec!["user-agent".to_string()];
        if origin.is_some() {
            sent_header_names.push("origin".to_string());
        }
        let request = EvRequest {
            method: method.to_string(),
            url: url.to_string(),
            sent_header_names,
            authorization_sent: false,
        };

        if !matches!(method, "GET" | "OPTIONS") {
            return error_exchange(request, "method not allowed in safe mode");
        }
        let verb = match reqwest::Method::from_bytes(method.as_bytes()) {
            Ok(m) => m,
            Err(e) => return error_exchange(request, &e.to_string()),
        };

        self.throttle();

        let mut builder = self.http.request(verb, url);
        if let Some(o) = origin {
            builder = builder.header(reqwest::header::ORIGIN, o);
        }
        match builder.send() {
            Ok(resp) => {
                let status = resp.status().as_u16();
                let mut headers = BTreeMap::new();
                for (name, value) in resp.headers().iter() {
                    let n = name.as_str().to_string();
                    // Keep header names, redact credential-bearing values.
                    let v = if n.eq_ignore_ascii_case("set-cookie")
                        || n.eq_ignore_ascii_case("authorization")
                    {
                        "<redacted>".to_string()
                    } else {
                        value.to_str().unwrap_or("<binary>").to_string()
                    };
                    headers.insert(n, v);
                }
                let (body_prefix, body_truncated) = match resp.text() {
                    Ok(body) => {
                        let prefix: String = body.chars().take(MAX_BODY).collect();
                        let truncated = prefix.len() < body.len();
                        (prefix, truncated)
                    }
                    Err(_) => (String::new(), false),
                };
                let response = EvResponse {
                    status,
                    headers: headers.clone(),
                    body_prefix,
                    body_truncated,
                };
                Exchange {
                    evidence: finish(request, Some(response), None),
                    status: Some(status),
                    headers,
                }
            }
            Err(e) => error_exchange(request, &e.to_string()),
        }
    }
}

fn error_exchange(request: EvRequest, error: &str) -> Exchange {
    Exchange {
        evidence: finish(request, None, Some(error.to_string())),
        status: None,
        headers: BTreeMap::new(),
    }
}

/// Seal an exchange into evidence, giving it a content-hash id so a finding
/// can cite the exact bytes.
fn finish(
    request: EvRequest,
    response: Option<EvResponse>,
    error: Option<String>,
) -> ProbeEvidence {
    let status = response.as_ref().map(|r| r.status).unwrap_or(0);
    let body = response
        .as_ref()
        .map(|r| r.body_prefix.as_str())
        .unwrap_or("");
    let canonical = format!(
        "{} {}|{}|{}|{}",
        request.method,
        request.url,
        status,
        error.as_deref().unwrap_or(""),
        body
    );
    ProbeEvidence {
        id: hash_id(&canonical),
        request,
        response,
        error,
    }
}

fn hash_id(canonical: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(canonical.as_bytes());
    let digest = hasher.finalize();
    let mut id = String::from("pb_");
    for byte in digest {
        id.push_str(&format!("{byte:02x}"));
    }
    id
}
