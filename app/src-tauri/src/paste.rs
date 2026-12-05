//! "Copy for AutoLogin" paste from the Cirrus dashboard.
//! Format and signing are specified in `docs/cirrus-paste-format.md`.
//!
//! The clipboard holds a signed envelope `{autologin, kid, payload, sig}`;
//! `payload` is base64url JSON with one account object or an array of them.
//! Only pastes signed by a key in `TRUSTED_PASTE_KEYS` are accepted.
//!
//! Only fields marked `from_cirrus` in the broker manifest are kept, plus the
//! account's `account_tag` (the user's name for it, e.g. "Pratik D"). Anything
//! else, including any secret that slipped into the copy, is dropped and only
//! its *name* is reported back. `tenant` must be a tenant id from the broker
//! manifest, so a paste can never point logins at an unlisted server. Users
//! add passwords, PINs and TOTP secrets in AutoLogin itself.

use std::collections::BTreeMap;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::broker::manifest::Availability;
use crate::broker::registry::ManifestBundle;
use crate::store::validate;

pub const FORMAT_VERSION: u64 = 1;

/// Cirrus paste-signing public keys as `(kid, hex-encoded ed25519 key)`.
/// The private keys live only on the Cirrus backend (AUTOLOGIN_SIGNING_KEY,
/// named by AUTOLOGIN_SIGNING_KEY_ID). To rotate, ship the new key here
/// before the backend switches to it.
pub const TRUSTED_PASTE_KEYS: &[(&str, &str)] = &[
    // Cirrus production, created 2026-10-07.
    ("cirrus-202610", "742c4b5870b8f0b543018f2c9ea40cf73e8fbb3d868c290bbbf55815b3552517"),
];
const MAX_PASTE_BYTES: usize = 256 * 1024;
const MAX_ACCOUNTS: usize = 500;
const MAX_VALUE_CHARS: usize = 256;
/// Keys that describe the paste itself, not an account field.
const ENVELOPE_KEYS: &[&str] = &["autologin", "broker", "tenant"];
/// The account's name in Cirrus ("Account Tag"); omitted when empty.
const TAG_KEY: &str = "account_tag";

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PasteError {
    #[error("Clipboard is empty.")]
    Empty,
    #[error("Clipboard text is too large to be a Cirrus account copy.")]
    TooLarge,
    #[error("This doesn't look like a Cirrus account copy (expected JSON).")]
    NotJson,
    #[error("This copy is from a newer Cirrus format ({0}); update AutoLogin.")]
    UnsupportedVersion(u64),
    #[error("Too many accounts in one paste (max {MAX_ACCOUNTS}).")]
    TooManyAccounts,
    #[error("This copy isn't signed by Cirrus. Use the \"Copy for AutoLogin\" button in Cirrus.")]
    Unsigned,
    #[error("This copy comes from a Cirrus server this version of AutoLogin doesn't recognise. Update AutoLogin and try again.")]
    UnknownKey,
    #[error("This copy was changed after Cirrus created it, so it can't be trusted.")]
    BadSignature,
    #[error("This copy has expired. Copy the accounts from Cirrus again.")]
    Expired,
    #[error("This is a Cirrus login link, not an account copy. Use the \"Copy for AutoLogin\" button in Cirrus.")]
    WrongKind,
}

#[derive(Deserialize)]
struct Envelope {
    autologin: u64,
    kid: String,
    payload: String,
    sig: String,
}

/// One account parsed from the paste, ready to prefill the Add form.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PastedAccount {
    pub tenant_id: String,
    pub broker_id: String,
    pub fields: BTreeMap<String, String>,
    /// Cirrus's "Account Tag", to prefill the account's name.
    pub tag: Option<String>,
    /// Names of keys that were present but not accepted.
    pub ignored: Vec<String>,
    pub coming_soon: bool,
    /// Already in AutoLogin (same workspace, broker and client ID); adding
    /// it again only fills values it is missing. Set by the command, which
    /// can see the accounts.
    pub already_added: bool,
    /// Labels of saved values the paste has differently. They are kept (a
    /// paste never replaces e.g. an API key); shown so the user can edit.
    pub kept_values: Vec<String>,
}

/// An entry that could not be used, with a user-facing reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PasteProblem {
    pub position: usize,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PasteResult {
    pub accounts: Vec<PastedAccount>,
    pub problems: Vec<PasteProblem>,
    /// Cirrus username the copy was made for (signed copies only). Shown
    /// before adding, so a copy someone else made is obvious.
    pub issued_to: Option<String>,
}

/// Signed payload: who the copy is for, when it was made and when it expires.
#[derive(Deserialize)]
struct SignedPayload {
    /// What the signed text is for. Account copies never carry it; any
    /// payload that does (e.g. a `"run"` login link) is refused here, so other
    /// signed text from Cirrus can never be imported as accounts.
    #[serde(default)]
    kind: Option<String>,
    issued_to: String,
    iat: u64,
    exp: u64,
    accounts: Vec<Value>,
}

/// Tolerated clock difference between Cirrus and this computer.
const CLOCK_SKEW_SECONDS: u64 = 5 * 60;

pub(crate) fn now_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

/// Development builds also accept an unsigned paste (the plain payload JSON)
/// so the flow can be tested before Cirrus signs copies. Release builds never do.
pub const ALLOW_UNSIGNED: bool = cfg!(debug_assertions);

pub fn parse(text: &str, bundle: &ManifestBundle) -> Result<PasteResult, PasteError> {
    parse_with(text, bundle, TRUSTED_PASTE_KEYS, ALLOW_UNSIGNED)
}

/// Strict parse: only correctly signed pastes.
pub fn parse_with_keys(
    text: &str,
    bundle: &ManifestBundle,
    trusted: &[(&str, &str)],
) -> Result<PasteResult, PasteError> {
    parse_with(text, bundle, trusted, false)
}

fn parse_with(
    text: &str,
    bundle: &ManifestBundle,
    trusted: &[(&str, &str)],
    allow_unsigned: bool,
) -> Result<PasteResult, PasteError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(PasteError::Empty);
    }
    if text.len() > MAX_PASTE_BYTES {
        return Err(PasteError::TooLarge);
    }
    let outer: Value = serde_json::from_str(text).map_err(|_| PasteError::NotJson)?;
    let is_envelope = outer.get("payload").is_some();
    let (entries, issued_to) = match (is_envelope, outer) {
        (true, outer) => {
            let payload = open_envelope(outer, trusted, IMPORT_CONTEXT)?;
            let signed: SignedPayload = serde_json::from_slice(&payload).map_err(|_| PasteError::NotJson)?;
            if signed.kind.is_some() {
                return Err(PasteError::WrongKind);
            }
            let now = now_seconds();
            if signed.exp + CLOCK_SKEW_SECONDS < now || signed.iat > now + CLOCK_SKEW_SECONDS {
                return Err(PasteError::Expired);
            }
            (signed.accounts, Some(signed.issued_to))
        }
        (false, plain @ (Value::Object(_) | Value::Array(_))) if allow_unsigned => {
            tracing::warn!("accepting an unsigned paste (development build)");
            let entries = match plain {
                Value::Array(items) => items,
                single => vec![single],
            };
            (entries, None)
        }
        (false, Value::Object(_) | Value::Array(_)) => return Err(PasteError::Unsigned),
        (false, _) => return Err(PasteError::NotJson),
    };
    if entries.len() > MAX_ACCOUNTS {
        return Err(PasteError::TooManyAccounts);
    }

    let mut result = PasteResult { issued_to, ..PasteResult::default() };
    for (index, entry) in entries.iter().enumerate() {
        let position = index + 1;
        match parse_entry(entry, bundle)? {
            Ok(account) => result.accounts.push(account),
            Err(reason) => result.problems.push(PasteProblem { position, reason }),
        }
    }
    Ok(result)
}

/// Signature context of account copies: none, the signature covers the
/// payload string alone (format v1).
pub(crate) const IMPORT_CONTEXT: &[u8] = b"";

/// Verify signed text (the envelope JSON) and return the decoded payload
/// bytes. Shared with `autologin://run` links, which use the same envelope
/// but sign `context + payload` so their signatures never verify as a copy's
/// (domain separation).
pub(crate) fn verify_signed_text(
    text: &str,
    trusted: &[(&str, &str)],
    context: &[u8],
) -> Result<Vec<u8>, PasteError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(PasteError::Empty);
    }
    if text.len() > MAX_PASTE_BYTES {
        return Err(PasteError::TooLarge);
    }
    let outer: Value = serde_json::from_str(text).map_err(|_| PasteError::NotJson)?;
    if outer.get("payload").is_none() {
        return Err(PasteError::Unsigned);
    }
    open_envelope(outer, trusted, context)
}

fn open_envelope(outer: Value, trusted: &[(&str, &str)], context: &[u8]) -> Result<Vec<u8>, PasteError> {
    let envelope: Envelope = serde_json::from_value(outer).map_err(|_| PasteError::Unsigned)?;
    if envelope.autologin > FORMAT_VERSION {
        return Err(PasteError::UnsupportedVersion(envelope.autologin));
    }
    verify(&envelope, trusted, context)
}

/// Check the signature over `context` + the raw payload string bytes and
/// return the payload decoded.
fn verify(envelope: &Envelope, trusted: &[(&str, &str)], context: &[u8]) -> Result<Vec<u8>, PasteError> {
    let key_hex = trusted.iter().find(|(kid, _)| *kid == envelope.kid).map(|(_, key)| *key).ok_or(PasteError::UnknownKey)?;
    let key_bytes: [u8; 32] = hex::decode(key_hex)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or(PasteError::UnknownKey)?;
    let key = VerifyingKey::from_bytes(&key_bytes).map_err(|_| PasteError::UnknownKey)?;
    let sig_bytes: [u8; 64] = URL_SAFE_NO_PAD
        .decode(envelope.sig.trim_end_matches('='))
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or(PasteError::BadSignature)?;
    let signed = [context, envelope.payload.as_bytes()].concat();
    key.verify_strict(&signed, &Signature::from_bytes(&sig_bytes))
        .map_err(|_| PasteError::BadSignature)?;
    URL_SAFE_NO_PAD.decode(envelope.payload.trim_end_matches('=')).map_err(|_| PasteError::NotJson)
}

/// Outer `Err` aborts the whole paste; inner `Err` skips just this entry.
fn parse_entry(entry: &Value, bundle: &ManifestBundle) -> Result<Result<PastedAccount, String>, PasteError> {
    let Some(object) = entry.as_object() else {
        return Ok(Err("not an account object".to_string()));
    };
    if let Some(version) = object.get("autologin").and_then(Value::as_u64) {
        if version > FORMAT_VERSION {
            return Err(PasteError::UnsupportedVersion(version));
        }
    }
    let tenant_id = match object.get("tenant").and_then(Value::as_str) {
        Some(id) if bundle.has_tenant(id) => id.to_string(),
        Some(id) => return Ok(Err(format!("unknown Cirrus workspace \"{id}\""))),
        None => bundle.default_tenant().to_string(),
    };
    let Some(broker_name) = object.get("broker").and_then(Value::as_str) else {
        return Ok(Err("missing \"broker\"".to_string()));
    };
    let Some(manifest) = bundle.resolve_alias(broker_name) else {
        return Ok(Err(format!("AutoLogin doesn't support \"{broker_name}\" yet")));
    };

    let mut fields = BTreeMap::new();
    let mut ignored = Vec::new();
    let mut tag = None;
    for (key, value) in object {
        if ENVELOPE_KEYS.contains(&key.as_str()) {
            continue;
        }
        if key == TAG_KEY {
            // A tag that isn't valid is dropped (and named), never the account.
            match value.as_str().map(|text| validate::normalize_tag(Some(text))) {
                Some(Ok(valid)) => tag = valid,
                _ => ignored.push(key.clone()),
            }
            continue;
        }
        let accepted = manifest.field(key).filter(|f| f.from_cirrus);
        match (accepted, scalar_text(value)) {
            (Some(_), Some(text)) if !text.is_empty() && text.chars().count() <= MAX_VALUE_CHARS => {
                fields.insert(key.clone(), text);
            }
            _ => ignored.push(key.clone()),
        }
    }
    if !fields.contains_key("client_id") {
        return Ok(Err(format!("{}: missing client_id", manifest.name)));
    }
    Ok(Ok(PastedAccount {
        tenant_id,
        broker_id: manifest.id.clone(),
        fields,
        tag,
        ignored,
        coming_soon: manifest.availability == Availability::ComingSoon,
        already_added: false,
        kept_values: Vec::new(),
    }))
}

fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Signing helpers for tests here and in `run_link`, with a fixed test key.
#[cfg(test)]
pub(crate) mod testing {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    use ed25519_dalek::{Signer, SigningKey};
    use serde_json::Value;

    pub const KID: &str = "test-1";

    pub fn signing_key() -> SigningKey {
        SigningKey::from_bytes(&[7u8; 32])
    }

    pub fn trusted() -> Vec<(&'static str, &'static str)> {
        let public = hex::encode(signing_key().verifying_key().to_bytes());
        vec![(KID, Box::leak(public.into_boxed_str()))]
    }

    /// Sign a payload object exactly as broker-auth-backend's export does.
    pub fn sign_payload(payload: &Value) -> String {
        sign_payload_with_context(payload, b"")
    }

    /// Sign `context + base64url(payload)`, as the backend signs run links.
    pub fn sign_payload_with_context(payload: &Value, context: &[u8]) -> String {
        let payload = URL_SAFE_NO_PAD.encode(payload.to_string());
        let signed = [context, payload.as_bytes()].concat();
        let sig = URL_SAFE_NO_PAD.encode(signing_key().sign(&signed).to_bytes());
        serde_json::json!({ "autologin": 1, "kid": KID, "payload": payload, "sig": sig }).to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{sign_payload, trusted};
    use super::*;

    #[test]
    fn trusted_keys_are_valid_and_uniquely_named() {
        assert!(!TRUSTED_PASTE_KEYS.is_empty(), "release builds need at least one Cirrus paste key");
        for (kid, key_hex) in TRUSTED_PASTE_KEYS {
            let bytes: [u8; 32] = hex::decode(key_hex).ok().and_then(|b| b.try_into().ok()).unwrap_or_else(|| {
                panic!("{kid}: not 32 bytes of hex");
            });
            assert!(VerifyingKey::from_bytes(&bytes).is_ok(), "{kid}: not an ed25519 public key");
        }
        let mut kids: Vec<_> = TRUSTED_PASTE_KEYS.iter().map(|(kid, _)| kid).collect();
        kids.sort();
        kids.dedup();
        assert_eq!(kids.len(), TRUSTED_PASTE_KEYS.len(), "duplicate key ids");
    }

    fn bundle() -> ManifestBundle {
        ManifestBundle::bundled().unwrap()
    }

    /// Wrap account JSON (one object or a list) the way the Cirrus backend will.
    fn signed(json: &str) -> String {
        let accounts = match serde_json::from_str::<Value>(json).unwrap() {
            Value::Array(items) => items,
            single => vec![single],
        };
        let now = now_seconds();
        sign_payload(&serde_json::json!({
            "issued_to": "test_user", "iat": now, "exp": now + 900, "accounts": accounts
        }))
    }

    fn parse_signed(json: &str) -> Result<PasteResult, PasteError> {
        parse_with_keys(&signed(json), &bundle(), &trusted())
    }

    #[test]
    fn keeps_only_fields_allowed_from_cirrus() {
        let paste = r#"{"autologin":1,"broker":"Zerodha","client_id":" AB1234 ","api_key":"kite123",
                        "api_secret":"SHOULD-NOT-BE-KEPT","password":"nope"}"#;
        let result = parse_signed(paste).unwrap();
        let account = &result.accounts[0];
        assert_eq!(account.broker_id, "zerodha");
        assert_eq!(
            account.fields,
            BTreeMap::from([("api_key".into(), "kite123".into()), ("client_id".into(), "AB1234".into())])
        );
        assert_eq!(account.ignored, vec!["api_secret".to_string(), "password".to_string()]);
    }

    #[test]
    fn ignored_report_never_contains_values() {
        let paste = r#"{"broker":"upstox","client_id":"U1","api_secret":"TOPSECRET"}"#;
        let result = parse_signed(paste).unwrap();
        let json = serde_json::to_string(&result).unwrap();
        assert!(!json.contains("TOPSECRET"), "{json}");
    }

    #[test]
    fn accepts_array_and_reports_bad_entries_separately() {
        let paste = r#"[{"broker":"pocketful","client_id":"P1"},
                        {"broker":"unknownbroker","client_id":"X"},
                        {"broker":"upstox"},
                        "oops"]"#;
        let result = parse_signed(paste).unwrap();
        assert_eq!(result.accounts.len(), 1);
        let positions: Vec<usize> = result.problems.iter().map(|p| p.position).collect();
        assert_eq!(positions, vec![2, 3, 4]);
        assert!(result.problems[0].reason.contains("unknownbroker"));
    }

    #[test]
    fn tenant_defaults_to_cirrus_and_must_be_known() {
        let result = parse_signed(
            r#"[{"broker":"zerodha","client_id":"A"},
                {"tenant":"pocketful","broker":"zerodha","client_id":"A"},
                {"tenant":"evil","broker":"zerodha","client_id":"A"}]"#,
        )
        .unwrap();
        let tenants: Vec<&str> = result.accounts.iter().map(|a| a.tenant_id.as_str()).collect();
        assert_eq!(tenants, vec!["cirrus", "pocketful"]);
        assert!(result.problems[0].reason.contains("unknown Cirrus workspace"));
    }

    #[test]
    fn flags_coming_soon_brokers() {
        let mut bundle = bundle();
        bundle.brokers.get_mut("fyers").unwrap().availability = Availability::ComingSoon;
        let result = parse_with_keys(&signed(r#"{"broker":"fyers","client_id":"XA1"}"#), &bundle, &trusted()).unwrap();
        assert!(result.accounts[0].coming_soon);
        assert!(!parse_signed(r#"{"broker":"zerodha","client_id":"XA1"}"#).unwrap().accounts[0].coming_soon);
    }

    #[test]
    fn rejects_non_json_newer_version_and_oversized_input() {
        assert_eq!(parse("  ", &bundle()), Err(PasteError::Empty));
        assert_eq!(parse("hello", &bundle()), Err(PasteError::NotJson));
        assert_eq!(parse("42", &bundle()), Err(PasteError::NotJson));
        assert_eq!(parse(&"x".repeat(MAX_PASTE_BYTES + 1), &bundle()), Err(PasteError::TooLarge));
        let newer = signed("{}").replace("\"autologin\":1", "\"autologin\":2");
        assert_eq!(parse_with_keys(&newer, &bundle(), &trusted()), Err(PasteError::UnsupportedVersion(2)));
    }

    /// Signed by Python exactly as broker-auth-backend's autologin_export.py
    /// does, with the same test key (`[7u8; 32]`): the formats interoperate.
    const PYTHON_SIGNED: &str = r#"{"autologin":1,"kid":"test-1","payload":"eyJpc3N1ZWRfdG8iOiJ0ZXN0X3VzZXIiLCJpYXQiOjE3MDAwMDAwMDAsImV4cCI6NDEwMjQ0NDgwMCwiYWNjb3VudHMiOlt7ImF1dG9sb2dpbiI6MSwidGVuYW50IjoiY2lycnVzIiwiYnJva2VyIjoiemVyb2RoYSIsImNsaWVudF9pZCI6IkFCMTIzNCIsImFwaV9rZXkiOiJraXRlMTIzIiwiYXBpX3NlY3JldCI6IngifV19","sig":"QRrYrKScAWNizIq1Y3oJcNLne8OM-bTJyXqu-JFF8b1tlikRRy6M_-tDkM2v0E1xqaXPiSJdxHv1x_1bW_qyCA"}"#;

    #[test]
    fn accepts_paste_signed_by_python_backend_recipe() {
        let result = parse_with_keys(PYTHON_SIGNED, &bundle(), &trusted()).unwrap();
        let account = &result.accounts[0];
        assert_eq!(account.fields["client_id"], "AB1234");
        assert_eq!(account.fields["api_key"], "kite123");
        assert_eq!(account.ignored, vec!["api_secret".to_string()]);
    }

    #[test]
    fn development_builds_may_accept_unsigned_but_release_logic_does_not() {
        let plain = r#"{"autologin":1,"tenant":"cirrus","broker":"pocketful","client_id":"PK1"}"#;
        let accepted = parse_with(plain, &bundle(), &[], true).unwrap();
        assert_eq!(accepted.accounts[0].fields["client_id"], "PK1");
        assert_eq!(parse_with(plain, &bundle(), &[], false), Err(PasteError::Unsigned));
        // A forged "signed" envelope is still verified even when unsigned is allowed.
        let forged = r#"{"autologin":1,"kid":"x","payload":"e30","sig":"AAAA"}"#;
        assert_eq!(parse_with(forged, &bundle(), &trusted(), true), Err(PasteError::UnknownKey));
    }

    #[test]
    fn release_builds_reject_unsigned() {
        // Guards the cfg: this constant must be false whenever tests run in release mode.
        assert_eq!(ALLOW_UNSIGNED, cfg!(debug_assertions));
    }

    #[test]
    fn shows_who_a_signed_copy_is_from() {
        let result = parse_signed(r#"{"broker":"pocketful","client_id":"P1"}"#).unwrap();
        assert_eq!(result.issued_to.as_deref(), Some("test_user"));
    }

    #[test]
    fn rejects_expired_and_future_dated_copies() {
        let now = now_seconds();
        let account = serde_json::json!([{"broker": "pocketful", "client_id": "P1"}]);
        let expired = sign_payload(&serde_json::json!({
            "issued_to": "u", "iat": now - 7_200, "exp": now - 3_600, "accounts": account
        }));
        assert_eq!(parse_with_keys(&expired, &bundle(), &trusted()), Err(PasteError::Expired));
        let future = sign_payload(&serde_json::json!({
            "issued_to": "u", "iat": now + 7_200, "exp": now + 8_100, "accounts": account
        }));
        assert_eq!(parse_with_keys(&future, &bundle(), &trusted()), Err(PasteError::Expired));
    }

    #[test]
    fn import_refuses_signed_text_of_another_kind() {
        let now = now_seconds();
        let accounts = serde_json::json!([{"broker": "pocketful", "client_id": "P1"}]);
        let run_payload = serde_json::json!({
            "kind": "run", "issued_to": "u", "iat": now, "exp": now + 300, "nonce": "n1", "accounts": accounts
        });
        // A real run link is signed with the run context: its signature
        // doesn't verify as an account copy at all.
        let run = super::testing::sign_payload_with_context(&run_payload, crate::run_link::RUN_SIGNING_CONTEXT);
        assert_eq!(parse_with_keys(&run, &bundle(), &trusted()), Err(PasteError::BadSignature));
        // Even signed like a copy, a run payload is refused by its kind.
        let run = sign_payload(&run_payload);
        assert_eq!(parse_with_keys(&run, &bundle(), &trusted()), Err(PasteError::WrongKind));
        // Any `kind` at all is refused: export payloads never carry one.
        let named = sign_payload(&serde_json::json!({
            "kind": "import", "issued_to": "u", "iat": now, "exp": now + 900, "accounts": accounts
        }));
        assert_eq!(parse_with_keys(&named, &bundle(), &trusted()), Err(PasteError::WrongKind));
    }

    #[test]
    fn signed_copy_without_expiry_fields_is_rejected() {
        // The old list-only payload is no longer accepted once signed.
        let legacy = sign_payload(&serde_json::json!([{"broker": "pocketful", "client_id": "P1"}]));
        assert_eq!(parse_with_keys(&legacy, &bundle(), &trusted()), Err(PasteError::NotJson));
    }

    #[test]
    fn rejects_unsigned_paste() {
        let plain = r#"{"autologin":1,"tenant":"cirrus","broker":"zerodha","client_id":"AB1234"}"#;
        assert_eq!(parse_with_keys(plain, &bundle(), &trusted()), Err(PasteError::Unsigned));
    }

    #[test]
    fn rejects_edited_payload() {
        let original = signed(r#"{"tenant":"cirrus","broker":"zerodha","client_id":"AB1234"}"#);
        let mut envelope: Value = serde_json::from_str(&original).unwrap();
        let forged = URL_SAFE_NO_PAD.encode(r#"{"tenant":"pocketful","broker":"zerodha","client_id":"AB1234"}"#);
        envelope["payload"] = Value::String(forged);
        let result = parse_with_keys(&envelope.to_string(), &bundle(), &trusted());
        assert_eq!(result, Err(PasteError::BadSignature));
    }

    #[test]
    fn rejects_unknown_key_and_default_build_trusts_nothing_yet() {
        let paste = signed(r#"{"broker":"zerodha","client_id":"A"}"#);
        assert_eq!(parse_with_keys(&paste, &bundle(), &[]), Err(PasteError::UnknownKey));
        assert_eq!(parse(&paste, &bundle()), Err(PasteError::UnknownKey));
    }

    #[test]
    fn carries_the_account_tag() {
        let result = parse_signed(
            r#"[{"broker":"zerodha","client_id":"AB1","account_tag":"  Pratik D "},
                {"broker":"zerodha","client_id":"AB2"},
                {"broker":"zerodha","client_id":"AB3","account_tag":"line\nbreak"},
                {"broker":"zerodha","client_id":"AB4","account_tag":42}]"#,
        )
        .unwrap();
        let tags: Vec<Option<&str>> = result.accounts.iter().map(|a| a.tag.as_deref()).collect();
        assert_eq!(tags, vec![Some("Pratik D"), None, None, None]);
        assert!(result.accounts[0].ignored.is_empty(), "account_tag is a known key");
        assert!(!result.accounts[0].fields.contains_key("account_tag"), "the tag isn't a broker field");
        assert_eq!(result.accounts[2].ignored, vec!["account_tag".to_string()]);
        assert_eq!(result.accounts[3].ignored, vec!["account_tag".to_string()]);
    }

    #[test]
    fn overlong_tags_are_dropped_but_the_account_kept() {
        let long = "x".repeat(validate::MAX_TAG_CHARS + 1);
        let result = parse_signed(&format!(r#"{{"broker":"zerodha","client_id":"AB1","account_tag":"{long}"}}"#)).unwrap();
        assert_eq!(result.accounts[0].tag, None);
        assert_eq!(result.accounts[0].fields["client_id"], "AB1");
    }

    #[test]
    fn numeric_client_ids_are_accepted() {
        let result = parse_signed(r#"{"broker":"motilal","client_id":12345}"#).unwrap();
        assert_eq!(result.accounts[0].fields["client_id"], "12345");
    }
}
