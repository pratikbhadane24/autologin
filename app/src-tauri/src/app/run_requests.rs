//! Handles `autologin://run` links: verify, match saved accounts, then log
//! them in quietly in the background (see `run_link.rs` for the rules).

use tauri::{AppHandle, Manager};

use super::run_control::{self, Selection};
use super::settings;
use super::state::AppState;
use crate::paste::{now_seconds, TRUSTED_PASTE_KEYS};
use crate::run_link::{self, Decision, RunLinkError, SeenNonces};
use crate::runner::Trigger;
use crate::store::accounts::Accounts;
use crate::store::settings as kv;

/// Settings key of the used-nonce set (persisted for the retention window).
const NONCES_KEY: &str = "run_link_nonces";

/// Handle the signed text of a login link. Never shows the window; the user
/// hears back through a notification.
pub fn handle(app: &AppHandle, text: &str) {
    match start(app, text) {
        Ok(count) => tracing::info!(count, "login link from Cirrus started a run"),
        Err(message) => {
            tracing::info!(reason = %message, "login link from Cirrus did not start a run");
            super::notify(app, "AutoLogin", &message);
        }
    }
}

fn start(app: &AppHandle, text: &str) -> Result<usize, String> {
    let now = now_seconds();
    let request = run_link::parse_run(text, TRUSTED_PASTE_KEYS, now).map_err(|e| e.to_string())?;
    let state = app.state::<AppState>();
    remember_nonce(&state, &request.nonce, now).map_err(|e| e.to_string())?;
    let matched = matching_ids(&state, &request.accounts)?;
    let decision = {
        let mut guard = state.run_links.lock().map_err(|_| "AutoLogin is busy.")?;
        guard.decide(matched, state.is_running(), now)
    };
    let Decision::Start(ids) = decision else {
        return Err(decision.message().unwrap_or_default().to_string());
    };
    let headless = {
        let conn = state.conn.lock().map_err(|_| "database is busy")?;
        settings::load(&conn).schedule.headless
    };
    run_control::start(app, &Selection::Ids(ids), Trigger::Link, headless)
}

/// Mark the nonce used (in memory and in the database) or refuse a replay.
fn remember_nonce(state: &AppState, nonce: &str, now: u64) -> Result<(), RunLinkError> {
    let mut guard = state.run_links.lock().map_err(|_| RunLinkError::Replayed)?;
    let conn = state.conn.lock().map_err(|_| RunLinkError::Replayed)?;
    if !guard.loaded {
        let stored: SeenNonces = kv::get(&conn, NONCES_KEY).ok().flatten().unwrap_or_default();
        guard.nonces = stored.pruned(now);
        guard.loaded = true;
    }
    guard.nonces.remember(nonce, now)?;
    if let Err(error) = kv::set(&conn, NONCES_KEY, &guard.nonces) {
        // Still single-use for this session (kept in memory).
        tracing::warn!(%error, "could not save used login-link nonces");
    }
    Ok(())
}

fn matching_ids(state: &AppState, requested: &[run_link::RequestedAccount]) -> Result<Vec<i64>, String> {
    let bundle = state.bundle();
    let conn = state.conn.lock().map_err(|_| "database is busy")?;
    let saved = Accounts::new(&conn, state.secrets.as_ref(), &bundle).list().map_err(|e| e.to_string())?;
    let keys = saved.iter().map(|a| (a.id, a.tenant_id.as_str(), a.broker_id.as_str(), a.client_id.as_str()));
    Ok(run_link::match_accounts(requested, keys, &bundle))
}
