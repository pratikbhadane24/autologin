//! `autologin://run` links: Cirrus asks AutoLogin to log in accounts the user
//! already saved ("Log in again" next to a logged-out broker account).
//!
//! The link carries the same signed envelope as "Copy for AutoLogin"
//! (`paste.rs`), with a payload of
//! `{kind: "run", issued_to, accounts: [{tenant, broker, client_id}], iat, exp, nonce}`.
//! It holds no secrets and can never add an account: it only selects saved
//! ones. This module is the pure part (verify, match, decide); the app wiring
//! is `app/run_requests.rs`.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::broker::registry::ManifestBundle;
use crate::paste::{self, PasteError};

/// `kind` of a login link's payload. Account copies never carry a `kind`
/// (and `paste::parse` refuses any payload that does).
pub const RUN_KIND: &str = "run";
/// Run links are signed over this prefix + the envelope's payload string, so
/// a run signature can never verify as an account copy's (and vice versa).
pub const RUN_SIGNING_CONTEXT: &[u8] = b"autologin-run\n";
/// Tolerated clock difference between Cirrus and this computer.
pub const CLOCK_SKEW_SECONDS: u64 = 30;
/// Cirrus issues links valid for 5 minutes; anything longer is refused, so a
/// nonce is always remembered for longer than its link can be used.
pub const MAX_LIFETIME_SECONDS: u64 = 5 * 60;
/// How long a used nonce is remembered (longer than lifetime + skew).
pub const NONCE_RETENTION_SECONDS: u64 = 10 * 60;
/// The same set of accounts is not run again from a link within this time.
pub const COOLDOWN_SECONDS: u64 = 2 * 60;
// A used nonce must be remembered for longer than its link can be used.
const _: () = assert!(NONCE_RETENTION_SECONDS > MAX_LIFETIME_SECONDS + 2 * CLOCK_SKEW_SECONDS);
const MAX_ACCOUNTS: usize = 500;
const MAX_NONCE_CHARS: usize = 128;
const MAX_REMEMBERED_NONCES: usize = 1_000;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum RunLinkError {
    #[error("{0}")]
    Envelope(PasteError),
    #[error("This link isn't a Cirrus login link.")]
    WrongKind,
    #[error("This login link has expired. Click \"Log in again\" in Cirrus.")]
    Expired,
    #[error("This login link was already used. Click \"Log in again\" in Cirrus.")]
    Replayed,
    #[error("This login link is not valid.")]
    Invalid,
}

impl From<PasteError> for RunLinkError {
    fn from(error: PasteError) -> Self {
        Self::Envelope(error)
    }
}

/// One account Cirrus asks to log in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestedAccount {
    /// Workspace id; Cirrus's default workspace when the link omits it.
    pub tenant: Option<String>,
    pub broker: String,
    pub client_id: String,
}

/// A verified, unexpired login request (nonce not yet checked).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRequest {
    pub issued_to: String,
    pub nonce: String,
    pub accounts: Vec<RequestedAccount>,
}

#[derive(Deserialize)]
struct RunPayload {
    #[serde(default)]
    kind: Option<String>,
    issued_to: String,
    iat: u64,
    exp: u64,
    nonce: String,
    accounts: Vec<Value>,
}

/// Verify the signed text of a login link at time `now` (Unix seconds).
pub fn parse_run(text: &str, trusted: &[(&str, &str)], now: u64) -> Result<RunRequest, RunLinkError> {
    let bytes = paste::verify_signed_text(text, trusted, RUN_SIGNING_CONTEXT)?;
    let kind = serde_json::from_slice::<Value>(&bytes).map_err(|_| RunLinkError::Invalid)?;
    if kind.get("kind").and_then(Value::as_str) != Some(RUN_KIND) {
        return Err(RunLinkError::WrongKind);
    }
    let payload: RunPayload = serde_json::from_slice(&bytes).map_err(|_| RunLinkError::Invalid)?;
    debug_assert_eq!(payload.kind.as_deref(), Some(RUN_KIND));
    check_times(payload.iat, payload.exp, now)?;
    let nonce = payload.nonce.trim();
    if nonce.is_empty() || nonce.chars().count() > MAX_NONCE_CHARS {
        return Err(RunLinkError::Invalid);
    }
    if payload.accounts.len() > MAX_ACCOUNTS || payload.issued_to.trim().is_empty() {
        return Err(RunLinkError::Invalid);
    }
    Ok(RunRequest {
        issued_to: payload.issued_to,
        nonce: nonce.to_string(),
        accounts: payload.accounts.iter().filter_map(requested_account).collect(),
    })
}

fn check_times(iat: u64, exp: u64, now: u64) -> Result<(), RunLinkError> {
    if exp < iat || exp - iat > MAX_LIFETIME_SECONDS {
        return Err(RunLinkError::Invalid);
    }
    if exp + CLOCK_SKEW_SECONDS < now || iat > now + CLOCK_SKEW_SECONDS {
        return Err(RunLinkError::Expired);
    }
    Ok(())
}

/// `{tenant?, broker, client_id}`; malformed entries are skipped.
fn requested_account(entry: &Value) -> Option<RequestedAccount> {
    let tenant = match entry.get("tenant") {
        None | Some(Value::Null) => None,
        Some(value) => Some(value.as_str()?.trim().to_string()),
    };
    let broker = entry.get("broker")?.as_str()?.trim();
    let client_id = match entry.get("client_id")? {
        Value::String(text) => text.trim().to_string(),
        Value::Number(number) => number.to_string(),
        _ => return None,
    };
    (!broker.is_empty() && !client_id.is_empty())
        .then(|| RequestedAccount { tenant, broker: broker.to_string(), client_id })
}

/// A saved account's identity: `(id, tenant_id, broker_id, client_id)`.
pub type SavedKey<'a> = (i64, &'a str, &'a str, &'a str);

/// Ids of saved accounts that the request names, matched on workspace +
/// broker + client ID (client ID ignoring case). Accounts AutoLogin doesn't
/// hold, and unknown workspaces or brokers, are ignored: a login link never
/// adds anything.
pub fn match_accounts<'a>(
    requested: &[RequestedAccount],
    saved: impl IntoIterator<Item = SavedKey<'a>>,
    bundle: &ManifestBundle,
) -> Vec<i64> {
    let wanted: BTreeSet<(String, String, String)> = requested
        .iter()
        .filter_map(|account| {
            let tenant = account.tenant.as_deref().unwrap_or_else(|| bundle.default_tenant());
            if !bundle.has_tenant(tenant) {
                return None;
            }
            let broker = bundle.resolve_alias(&account.broker)?;
            Some((tenant.to_string(), broker.id.clone(), account.client_id.to_ascii_uppercase()))
        })
        .collect();
    let ids: BTreeSet<i64> = saved
        .into_iter()
        .filter(|(_, tenant_id, broker_id, client_id)| {
            let key = (tenant_id.to_string(), broker_id.to_string(), client_id.trim().to_ascii_uppercase());
            wanted.contains(&key)
        })
        .map(|(id, _, _, _)| id)
        .collect();
    ids.into_iter().collect()
}

/// Nonces of links already used, with when they were seen. Persisted so a
/// link can't be replayed after a restart.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeenNonces(BTreeMap<String, u64>);

impl SeenNonces {
    /// Forget nonces older than the retention window.
    pub fn pruned(self, now: u64) -> Self {
        Self(self.0.into_iter().filter(|(_, seen)| seen + NONCE_RETENTION_SECONDS >= now).collect())
    }

    /// Record `nonce`; `Err(Replayed)` if it was already used.
    pub fn remember(&mut self, nonce: &str, now: u64) -> Result<(), RunLinkError> {
        *self = std::mem::take(self).pruned(now);
        if self.0.contains_key(nonce) {
            return Err(RunLinkError::Replayed);
        }
        if self.0.len() >= MAX_REMEMBERED_NONCES {
            // Links are short-lived; refuse rather than forget a live nonce.
            return Err(RunLinkError::Replayed);
        }
        self.0.insert(nonce.to_string(), now);
        Ok(())
    }
}

/// What to do with a verified login link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Start(Vec<i64>),
    NoneMatched,
    AlreadyRunning,
    CoolingDown,
}

impl Decision {
    /// Notification text for links that don't start a run.
    pub fn message(&self) -> Option<&'static str> {
        match self {
            Self::Start(_) => None,
            Self::NoneMatched => Some("None of these accounts are in AutoLogin."),
            Self::AlreadyRunning => Some("AutoLogin is already logging in."),
            Self::CoolingDown => Some("These accounts were logged in moments ago. Try again in a couple of minutes."),
        }
    }
}

/// Single-use and cooldown bookkeeping for login links.
#[derive(Debug, Default)]
pub struct RunLinkGuard {
    pub nonces: SeenNonces,
    /// Whether `nonces` was loaded from the database yet.
    pub loaded: bool,
    /// Account set (sorted ids) -> when a link last started it.
    recent: HashMap<Vec<i64>, u64>,
}

impl RunLinkGuard {
    /// Decide whether matched accounts may run now; records the start.
    pub fn decide(&mut self, matched: Vec<i64>, is_running: bool, now: u64) -> Decision {
        if matched.is_empty() {
            return Decision::NoneMatched;
        }
        if is_running {
            return Decision::AlreadyRunning;
        }
        self.recent.retain(|_, started| *started + COOLDOWN_SECONDS > now);
        if self.recent.contains_key(&matched) {
            return Decision::CoolingDown;
        }
        self.recent.insert(matched.clone(), now);
        Decision::Start(matched)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paste::testing::{sign_payload, sign_payload_with_context, trusted};

    /// Sign as the backend signs run links (with the run context).
    fn sign_run(payload: &Value) -> String {
        sign_payload_with_context(payload, RUN_SIGNING_CONTEXT)
    }
    use serde_json::json;

    const NOW: u64 = 1_800_000_000;

    fn bundle() -> ManifestBundle {
        ManifestBundle::bundled().unwrap()
    }

    fn link(overrides: Value) -> String {
        let mut payload = json!({
            "kind": "run", "issued_to": "test_user", "iat": NOW, "exp": NOW + 300, "nonce": "n-1",
            "accounts": [{"tenant": "cirrus", "broker": "zerodha", "client_id": "AB1234"}]
        });
        for (key, value) in overrides.as_object().unwrap() {
            payload[key] = value.clone();
        }
        sign_run(&payload)
    }

    fn parse_at(text: &str, now: u64) -> Result<RunRequest, RunLinkError> {
        parse_run(text, &trusted(), now)
    }

    #[test]
    fn accepts_a_signed_run_link() {
        let request = parse_at(&link(json!({})), NOW).unwrap();
        assert_eq!(request.issued_to, "test_user");
        assert_eq!(request.nonce, "n-1");
        let expected = RequestedAccount { tenant: Some("cirrus".into()), broker: "zerodha".into(), client_id: "AB1234".into() };
        assert_eq!(request.accounts, vec![expected]);
    }

    #[test]
    fn rejects_import_copies_and_missing_kind() {
        assert_eq!(parse_at(&link(json!({"kind": "import"})), NOW), Err(RunLinkError::WrongKind));
        // An account copy (no kind, 15-minute expiry) is never a login link.
        let copy = json!({"issued_to": "u", "iat": NOW, "exp": NOW + 900, "accounts": []});
        assert_eq!(parse_at(&sign_run(&copy), NOW), Err(RunLinkError::WrongKind));
        let mut no_kind = json!({"issued_to": "u", "iat": NOW, "exp": NOW + 300, "nonce": "n", "accounts": []});
        assert_eq!(parse_at(&sign_run(&no_kind), NOW), Err(RunLinkError::WrongKind));
        no_kind["kind"] = json!(7);
        assert_eq!(parse_at(&sign_run(&no_kind), NOW), Err(RunLinkError::WrongKind));
    }

    #[test]
    fn export_signatures_never_verify_as_run_links() {
        // A real export envelope (no prefix) fails run verification, and so
        // does a run payload signed without the run context.
        let copy = json!({"issued_to": "u", "iat": NOW, "exp": NOW + 900, "accounts": []});
        assert_eq!(parse_at(&sign_payload(&copy), NOW), Err(RunLinkError::Envelope(PasteError::BadSignature)));
        let run = json!({"kind": "run", "issued_to": "u", "iat": NOW, "exp": NOW + 300, "nonce": "n", "accounts": []});
        assert_eq!(parse_at(&sign_payload(&run), NOW), Err(RunLinkError::Envelope(PasteError::BadSignature)));
        assert!(parse_at(&sign_run(&run), NOW).is_ok());
    }

    #[test]
    fn run_context_is_the_agreed_fourteen_bytes() {
        assert_eq!(RUN_SIGNING_CONTEXT, b"autologin-run\x0a");
        assert_eq!(RUN_SIGNING_CONTEXT.len(), 14);
    }

    #[test]
    fn rejects_unsigned_and_edited_links() {
        let plain = json!({"kind": "run", "issued_to": "u", "iat": NOW, "exp": NOW + 300, "nonce": "n", "accounts": []});
        assert_eq!(parse_at(&plain.to_string(), NOW), Err(RunLinkError::Envelope(PasteError::Unsigned)));
        let signed = link(json!({}));
        assert_eq!(parse_run(&signed, &[], NOW), Err(RunLinkError::Envelope(PasteError::UnknownKey)));
        let mut envelope: Value = serde_json::from_str(&signed).unwrap();
        envelope["payload"] = json!("e30");
        assert_eq!(parse_at(&envelope.to_string(), NOW), Err(RunLinkError::Envelope(PasteError::BadSignature)));
    }

    #[test]
    fn expiry_allows_thirty_seconds_of_clock_skew() {
        let text = link(json!({}));
        assert!(parse_at(&text, NOW + 300 + CLOCK_SKEW_SECONDS).is_ok());
        assert_eq!(parse_at(&text, NOW + 300 + CLOCK_SKEW_SECONDS + 1), Err(RunLinkError::Expired));
        assert!(parse_at(&text, NOW - CLOCK_SKEW_SECONDS).is_ok());
        assert_eq!(parse_at(&text, NOW - CLOCK_SKEW_SECONDS - 1), Err(RunLinkError::Expired));
    }

    #[test]
    fn rejects_long_lived_or_inverted_links() {
        assert_eq!(parse_at(&link(json!({"exp": NOW + 301})), NOW), Err(RunLinkError::Invalid));
        assert_eq!(parse_at(&link(json!({"exp": NOW - 1})), NOW), Err(RunLinkError::Invalid));
    }

    #[test]
    fn rejects_missing_or_oversized_nonce() {
        assert_eq!(parse_at(&link(json!({"nonce": "  "})), NOW), Err(RunLinkError::Invalid));
        assert_eq!(parse_at(&link(json!({"nonce": "x".repeat(MAX_NONCE_CHARS + 1)})), NOW), Err(RunLinkError::Invalid));
        let mut payload: Value = json!({"kind": "run", "issued_to": "u", "iat": NOW, "exp": NOW + 300, "accounts": []});
        assert_eq!(parse_at(&sign_run(&payload), NOW), Err(RunLinkError::Invalid));
        payload["nonce"] = json!("ok");
        assert!(parse_at(&sign_run(&payload), NOW).is_ok());
    }

    #[test]
    fn skips_malformed_account_entries() {
        let accounts = json!([
            {"broker": "upstox", "client_id": 42}, {"broker": "upstox"}, "x", {"client_id": "A"},
            {"tenant": 5, "broker": "upstox", "client_id": "B"}
        ]);
        let request = parse_at(&link(json!({ "accounts": accounts })), NOW).unwrap();
        assert_eq!(request.accounts, vec![RequestedAccount { tenant: None, broker: "upstox".into(), client_id: "42".into() }]);
    }

    #[test]
    fn nonces_are_single_use_and_forgotten_after_retention() {
        let mut seen = SeenNonces::default();
        assert_eq!(seen.remember("a", NOW), Ok(()));
        assert_eq!(seen.remember("a", NOW + 60), Err(RunLinkError::Replayed));
        assert_eq!(seen.remember("b", NOW + 60), Ok(()));
        assert_eq!(seen.remember("a", NOW + NONCE_RETENTION_SECONDS + 1), Ok(()));
        let round_trip: SeenNonces = serde_json::from_str(&serde_json::to_string(&seen).unwrap()).unwrap();
        assert_eq!(round_trip, seen);
    }

    fn wanted(tenant: Option<&str>, broker: &str, client_id: &str) -> RequestedAccount {
        RequestedAccount { tenant: tenant.map(str::to_string), broker: broker.into(), client_id: client_id.into() }
    }

    #[test]
    fn matches_saved_accounts_by_workspace_broker_and_client_id() {
        let requested = vec![
            wanted(Some("cirrus"), "zerodha", "ab1234"),
            wanted(Some("cirrus"), "upstox", "NOT-SAVED"),
            wanted(Some("cirrus"), "nosuchbroker", "X"),
            wanted(Some("evil"), "pocketful", "P2"),
            wanted(None, "pocketful", "P1"),
        ];
        let saved = [
            (3, "cirrus", "zerodha", "AB1234"),
            (9, "pocketful", "zerodha", "AB1234"), // same client, other workspace: not asked for
            (4, "cirrus", "upstox", "AB1234"),     // other broker, same id
            (5, "cirrus", "pocketful", "P1"),      // no tenant in link = default workspace
            (6, "cirrus", "pocketful", "P2"),
        ];
        assert_eq!(match_accounts(&requested, saved, &bundle()), vec![3, 5]);
        assert!(match_accounts(&requested[1..4], saved, &bundle()).is_empty());
    }

    #[test]
    fn rejects_blank_issued_to() {
        assert_eq!(parse_at(&link(json!({"issued_to": " "})), NOW), Err(RunLinkError::Invalid));
    }

    #[test]
    fn decide_reports_no_match_and_running() {
        let mut guard = RunLinkGuard::default();
        assert_eq!(guard.decide(vec![], false, NOW), Decision::NoneMatched);
        assert_eq!(guard.decide(vec![1], true, NOW), Decision::AlreadyRunning);
        assert_eq!(guard.decide(vec![1], false, NOW), Decision::Start(vec![1]));
        assert_eq!(Decision::NoneMatched.message(), Some("None of these accounts are in AutoLogin."));
        assert_eq!(Decision::AlreadyRunning.message(), Some("AutoLogin is already logging in."));
    }

    #[test]
    fn same_account_set_waits_out_the_cooldown() {
        let mut guard = RunLinkGuard::default();
        assert_eq!(guard.decide(vec![1, 2], false, NOW), Decision::Start(vec![1, 2]));
        assert_eq!(guard.decide(vec![1, 2], false, NOW + COOLDOWN_SECONDS - 1), Decision::CoolingDown);
        assert_eq!(guard.decide(vec![1], false, NOW + 10), Decision::Start(vec![1]));
        assert_eq!(guard.decide(vec![1, 2], false, NOW + COOLDOWN_SECONDS), Decision::Start(vec![1, 2]));
    }
}
