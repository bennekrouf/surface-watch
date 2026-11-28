# Design — active checks for SurfaceWatch

Status: proposal · Scope: first read-only active-check layer · Audience: SurfaceWatch maintainers

## 1. Why

Today SurfaceWatch is **passive**: it observes an app's own traffic (REA crawls, HAR imports), normalises it into a `Surface`, and raises `Flag`s — *leads*, never verdicts (see `crates/core/src/flags.rs`). It never sends a request of its own.

That gap showed up concretely in the **api0** engagement. A connected HAR import on `gateway.api0.ai` surfaced 12 `/api/admin/*` endpoints carrying `Flag::SensitivePath` — "answered 2xx without any login in the crawl". But the HAR was recorded **while the operator was signed in as super-admin**, and `har.rs` strips header *values* on import (only names survive), so SurfaceWatch cannot see that each request carried an `Authorization` token. The flag is therefore a **false positive by construction**: the only way to tell whether `/api/admin/users` is truly reachable unauthenticated is to **send the request again without the token** and read the status.

That is an *active* test. This document proposes the first, deliberately narrow, active-check layer that turns specific passive leads into verdicts — without turning SurfaceWatch into a fuzzer.

## 2. Principles (non-negotiable)

1. **Read-only, non-destructive first.** The initial layer sends only `GET` and `OPTIONS`. No `POST`/`PUT`/`DELETE`, no parameter fuzzing, no payloads. Each check either observes a response to a benign request or re-sends an already-observed safe request with one dimension changed (auth removed, `Origin` swapped).
2. **Authorised, in-window.** Every active run reuses `Engagement::window_allows()` exactly as captures do (`watch.rs:330`, `discover.rs:172`). Out of window → refused. The engagement's `authorisation` string is shown before a run, like a capture.
3. **Never automatic.** Active checks run only when the operator triggers them, from the window or `surfacewatch-cli`. No run on open, no run on a timer, no run as a side effect of a capture.
4. **The MCP stays read-only.** `crates/core/src/mcp.rs` continues to only *read* — including the new active-check results (they become `Finding`s, which the MCP already serves). The MCP never *triggers* a run. This preserves the server's contract ("captures, retests and edits are done in the window or with surfacewatch-cli").
5. **Every result is citeable.** Like REA Evidence, each active request/response pair is stored verbatim (redacted) so a `Finding` can point at the bytes that justify it.

## 3. Where it fits in the pipeline

The `lib.rs` pipeline today:

```
rea / har → capture → surface → flags → diff → findings → mcp
```

Active checks are a **new branch** that consumes a built `Surface` (and its `Target`/`Engagement`) and produces `Finding` candidates:

```
surface ─┬─ flags ─ diff ─┐
         └─ probe ─────────┴─ findings → mcp (read)
```

New module: `crates/core/src/probe/` (sibling of `rea`, `har`). It owns the HTTP client, the check trait, the guardrails, and the stored evidence. It does **not** touch `surface.rs`/`flags.rs` (those stay purely observational).

## 4. Data model

A probe is **generated** traffic, not an observation of the app's own traffic, so it should *not* be folded into `CaptureSource`. Introduce a parallel record stored beside captures in the target folder.

```rust
// crates/core/src/probe/model.rs

/// One operator-triggered active-check run against a target.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeRun {
    pub id: String,                 // e.g. 20261128-141530
    pub target_id: String,
    pub started_at: DateTime<Utc>,
    pub checks: Vec<CheckKind>,     // which checks were enabled
    pub mode: ProbeMode,            // SafeReadOnly for now
    /// The surface capture the run was seeded from (endpoints to probe).
    pub seed_capture_id: String,
    /// One stored request/response artifact per probe, for citation.
    pub evidence: Vec<ProbeEvidenceRef>,
    pub results: Vec<ProbeResult>,
    pub toolchain: ProbeToolchain,  // client version, for the report
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProbeMode {
    /// GET/OPTIONS only, no payloads. The only mode in v1.
    SafeReadOnly,
    // Future, gated behind explicit per-run opt-in and a louder banner:
    // StateChanging,  // would allow replaying observed POST/PUT/DELETE
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeResult {
    pub check: CheckKind,
    pub endpoint: EndpointKey,      // reuse surface::EndpointKey (method+path)
    pub outcome: ProbeOutcome,      // Finding | Expected | Inconclusive
    pub detail: String,             // plain-words explanation, like Flag::explanation
    pub evidence_ref: ProbeEvidenceRef,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProbeOutcome {
    Finding,        // e.g. 200 with no auth on an admin path
    Expected,       // e.g. 401/403 as it should
    Inconclusive,   // network error, redirect to login, etc.
}
```

**Evidence.** Each probe stores the exact request line + sent headers (with `Authorization`/`Cookie` redacted to names) and the response status + headers + a bounded body prefix, in the target folder, with a content-hash id — mirroring how raw REA Evidence is kept immutable for citation (`model.rs` header comment). A `Finding` promoted from a probe cites that id in `evidence_ids`.

**Reuse `Finding`/`Check`.** A `Finding` promoted from a probe fits the existing type unchanged. The existing `Check::Endpoint { method, path, status }` is a natural **retest** for the auth check ("`GET /api/admin/users` answers 200") — but note the retest semantics differ: a *passive* retest confirms the endpoint appears in a later *capture*; an *active* retest would re-run the probe. v1 can set `check: None` on probe-born findings (status set by re-running the probe) and a later iteration can add a `Check::Unauthenticated { method, path, status }` variant that the probe layer evaluates.

## 5. The check trait and the first three checks

```rust
// crates/core/src/probe/mod.rs

pub trait Check {
    fn kind(&self) -> CheckKind;
    /// Which surface endpoints this check applies to (keeps runs bounded).
    fn targets<'a>(&self, surface: &'a Surface) -> Vec<&'a EndpointKey>;
    /// One benign, read-only request. Returns the result + evidence.
    async fn run(&self, client: &ProbeClient, origin: &str, key: &EndpointKey)
        -> Result<ProbeResult, ProbeError>;
}
```

**v1 checks:**

1. **`Unauthenticated`** — the motivating case. For each endpoint (prioritising those already carrying `Flag::SensitivePath`), re-send `GET`/`OPTIONS` to the same path **with no `Authorization` header and no cookies**. `200` → `Finding` ("reachable without authentication"); `401/403` → `Expected`; redirect-to-login → `Expected`. This is the definitive answer to the api0 `/api/admin/*` leads.
2. **`CorsReflection`** — re-send with `Origin: https://surfacewatch-probe.invalid` and read `Access-Control-Allow-Origin` + `Access-Control-Allow-Credentials`. Reflected origin **and** `allow-credentials: true` → `Finding` (authenticated responses become cross-site-readable). This is a pure read.
3. **`SecurityHeaders`** — on endpoints/pages already observed, assert presence of CSP/HSTS/`X-Content-Type-Options` etc. Mostly a promotion of what `flags.rs` already sees on documents, but confirmed by a live request rather than a stale capture.

Each check is one file under `crates/core/src/probe/checks/`, registered in a `fn registry() -> Vec<Box<dyn Check>>`. Adding a check later is one file + one registry line.

## 6. Guardrails (the core of the design)

| Guard | Mechanism |
|---|---|
| **Window** | `engagement.window_allows(now.date_naive())` at the entry of every probe run, same error text as `watch.rs:330`. |
| **Authorisation shown** | The run entry point returns the engagement `authorisation` string to the UI/CLI to display and confirm before the first request, mirroring captures. |
| **Origin lock** | Requests go only to `target.origin`. A redirect to a different origin is **not** followed; it is recorded as `Inconclusive`. |
| **Method allowlist** | `ProbeMode::SafeReadOnly` hard-limits the client to `GET`/`OPTIONS`. Any check returning another method is a programming error caught in tests. |
| **No payloads / no param mutation** | v1 checks never write a body and never invent parameter values. The `StateChanging` mode is defined but unimplemented, so the boundary is explicit in the type system. |
| **Rate limit** | A single shared limiter in `ProbeClient` (e.g. N requests/sec, small concurrency), configurable per run, conservative default. |
| **Identifiable UA** | `User-Agent: SurfaceWatch-probe/<version>` so the traffic is attributable in the target's logs. No PII, no engagement name in the UA. |
| **Redaction** | Stored evidence redacts credential header *values* (keeps names), consistent with `har.rs`. |

## 7. UI and CLI integration

**UI (`src/screens`, `src/components`).** On a target that has at least one capture, add a **"Run checks"** action next to "Capture now" / "Import HAR" / "Stability check". It opens a small panel: which checks to enable (default all three), the authorisation banner + confirm, a live progress list, then the results with "Promote to finding" on each `Finding` outcome — reusing the existing promote flow (`findings::promote`). Out of window → the action is disabled with the same "outside test window" treatment as capture.

**CLI (`crates/cli/src/main.rs`).** A new subcommand in the existing hand-rolled dispatch style:

```
surfacewatch-cli check <engagement> <target> [--checks unauth,cors,headers]
                                             [--seed <capture-id>] [--rate <n>] [--json]
```

It prints each endpoint, the check, and the outcome (or `--json` for scripting), and writes a `ProbeRun` into the target folder. Mirrors `cmd_capture` / `cmd_import` structure.

## 8. MCP (unchanged contract)

`crates/core/src/mcp.rs` gains **no new tool that triggers a probe**. Probe *results* reach the MCP only once promoted to `Finding`s, which `list_findings`/`get_finding` already serve. Optionally add a read-only `list_probe_runs` later, but never a `run_*`. The server instructions stay true: active runs happen in the window or the CLI.

## 9. Incremental plan

1. **`probe` module skeleton**: `ProbeClient` (reqwest, method-locked, rate-limited, redacting evidence writer), `Check` trait, `ProbeRun`/`ProbeResult` records + target-folder persistence. No checks yet.
2. **`Unauthenticated` check** end to end (core + CLI `check --checks unauth`), with the api0 `/api/admin/*` endpoints as the first real test. Unit tests: 200→Finding, 401/403→Expected, login-redirect→Expected.
3. **Window/authorisation guard + evidence storage + Promote-to-finding** wiring.
4. **`CorsReflection`** and **`SecurityHeaders`** checks.
5. **UI panel** ("Run checks") and results view.
6. (Later, separate proposal) retest-by-reprobe, and the gated `StateChanging` mode with a louder consent flow.

## 10. Open questions

- **Retest model**: should probe-born findings retest by re-probing (active) or stay manual? Leaning active, via a new `Check` variant evaluated by the probe layer — deferred past v1.
- **Auth material for the "non-privileged token" variant**: v1 does *no-auth* only. Testing "tenant A's token on tenant B's resource" (the isolation test) needs the operator to supply two tokens; design that as a later, explicitly-scoped check, not in v1.
- **Where evidence lives** vs. REA Evidence: same target folder, separate `probes/` subfolder, same immutability rule.
- **Licence gating**: is the active layer a Pro feature? Out of scope here; the hook point is the run entry in the UI/CLI.
