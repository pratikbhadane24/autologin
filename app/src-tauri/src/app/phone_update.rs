//! App updates on Android phones. The APK comes from the latest GitHub
//! release; AppUpdates.kt installs it. Android only accepts an APK signed with
//! the same key as the installed app, so no other signature check is needed.
//!
//! Automatic updates download on Wi-Fi and install while the phone is idle.
//! "Install now" works on any connection and installs straight away.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Serialize};
use tauri::plugin::{Builder, PluginHandle, TauriPlugin};
use tauri::{AppHandle, Emitter, Manager, Wry};
use tokio::io::AsyncWriteExt;

use super::state::AppState;
use super::update_info::{is_newer, UpdateStatus, UPDATE_EVENT};
use super::{phone_schedule, settings};

const RELEASES: &str = "https://github.com/pratikbhadane24/autologin/releases";
const FIRST_CHECK_AFTER: Duration = Duration::from_secs(20);
/// Phones suspend timers, so compare the clock often instead of sleeping long.
const TICK: Duration = Duration::from_secs(60);
const CHECK_EVERY_MINUTES: i64 = 6 * 60;
/// An update is out but couldn't be fetched yet (no Wi-Fi, no permission).
const RECHECK_WAITING_MINUTES: i64 = 15;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const READ_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_APK_BYTES: u64 = 200 * 1024 * 1024;

static PLUGIN: OnceLock<PluginHandle<Wry>> = OnceLock::new();
/// The background check and "Install now" must not write the same file.
static DOWNLOADING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub fn init() -> TauriPlugin<Wry> {
    Builder::new("app-update")
        .setup(|_app, api| {
            #[cfg(target_os = "android")]
            {
                let handle = api.register_android_plugin("trade.autologin.autologin", "AppUpdatePlugin")?;
                let _ = PLUGIN.set(handle);
            }
            #[cfg(not(target_os = "android"))]
            let _ = api;
            Ok(())
        })
        .build()
}

async fn call<T: DeserializeOwned>(command: &str, payload: impl Serialize) -> Result<T, String> {
    let plugin = PLUGIN.get().ok_or("Updates aren't available on this phone.")?;
    plugin.run_mobile_plugin_async(command, payload).await.map_err(|e| e.to_string())
}

#[derive(Serialize)]
struct Apk<'a> {
    path: &'a Path,
}

pub fn spawn(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST_CHECK_AFTER).await;
        let mut next_check: DateTime<Utc> = Utc::now();
        loop {
            if Utc::now() >= next_check {
                let wait = match check_in_background(&app).await {
                    Ok(Progress::Done) => CHECK_EVERY_MINUTES,
                    Ok(Progress::Waiting) => RECHECK_WAITING_MINUTES,
                    Err(message) => {
                        tracing::warn!(%message, "update check failed");
                        CHECK_EVERY_MINUTES
                    }
                };
                next_check = Utc::now() + chrono::Duration::minutes(wait);
            }
            tokio::time::sleep(TICK).await;
        }
    });
}

enum Progress {
    Done,
    Waiting,
}

async fn check_in_background(app: &AppHandle) -> Result<Progress, String> {
    let Some(version) = newer_version(app).await? else { return Ok(Progress::Done) };
    emit(app, &available(&version));
    if !auto_update(app) {
        return Ok(Progress::Done);
    }
    let phone = phone_schedule::status().await?;
    if !(phone.install_updates && phone.silent_updates) || is_metered().await? {
        return Ok(Progress::Waiting);
    }
    let apk = download(app, &version, |_| {}).await?;
    // It may have been turned off while downloading.
    if auto_update(app) {
        call::<IgnoredAny>("scheduleInstall", Apk { path: &apk }).await?;
        tracing::info!(%version, "update downloaded; installs while the phone is idle");
    }
    Ok(Progress::Done)
}

/// "Check for updates" and "Install now". When it installs, Android closes the
/// app, so this only returns if there is nothing to install or it failed.
pub async fn install_now(app: &AppHandle) -> Result<UpdateStatus, String> {
    let Some(version) = newer_version(app).await? else {
        emit(app, &UpdateStatus::UpToDate);
        return Ok(UpdateStatus::UpToDate);
    };
    emit(app, &available(&version));
    if !phone_schedule::status().await?.install_updates {
        phone_schedule::open_setting("installUpdates").await?;
        return Err("Allow AutoLogin to install its updates, then come back and tap Install now.".into());
    }
    let result = download_and_install(app, &version).await;
    // Back to the banner with its button, so the user can try again.
    emit(app, &available(&version));
    result.map(|()| available(&version))
}

async fn download_and_install(app: &AppHandle, version: &str) -> Result<(), String> {
    emit(app, &UpdateStatus::Downloading { percent: None });
    let apk = download(app, version, |percent| emit(app, &UpdateStatus::Downloading { percent })).await?;
    if app.state::<AppState>().is_running() {
        return Err("A login started. Install the update when it has finished.".into());
    }
    call::<IgnoredAny>("installNow", Apk { path: &apk }).await.map(|_| ())
}

/// Settings were saved: a waiting install must not outlive the switch.
pub fn on_settings_saved(auto_update: bool) {
    if auto_update {
        return;
    }
    tauri::async_runtime::spawn(async {
        if let Err(error) = call::<IgnoredAny>("cancelInstall", ()).await {
            tracing::warn!(%error, "could not cancel the waiting update");
        }
    });
}

fn available(version: &str) -> UpdateStatus {
    UpdateStatus::Available { version: version.to_string(), notes: None }
}

fn emit(app: &AppHandle, status: &UpdateStatus) {
    if let Err(error) = app.emit(UPDATE_EVENT, status) {
        tracing::debug!(%error, "could not emit update status");
    }
}

fn auto_update(app: &AppHandle) -> bool {
    let state = app.state::<AppState>();
    let Ok(conn) = state.conn.lock() else { return false };
    settings::load(&conn).auto_update
}

async fn is_metered() -> Result<bool, String> {
    #[derive(Deserialize)]
    struct Value {
        value: bool,
    }
    call::<Value>("isMetered", ()).await.map(|v| v.value)
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder().connect_timeout(CONNECT_TIMEOUT).read_timeout(READ_TIMEOUT).build().map_err(network)
}

fn network(error: reqwest::Error) -> String {
    format!("Could not download the update: {}", error.without_url())
}

/// The latest published version, if it is newer than this app.
async fn newer_version(app: &AppHandle) -> Result<Option<String>, String> {
    #[derive(Deserialize)]
    struct Latest {
        version: String,
    }
    let url = format!("{RELEASES}/latest/download/latest.json");
    let response = client()?.get(url).send().await.and_then(|r| r.error_for_status()).map_err(network)?;
    let latest: Latest = response.json().await.map_err(network)?;
    let installed = app.package_info().version.to_string();
    Ok(is_newer(&latest.version, &installed).then_some(latest.version))
}

/// Downloads the APK unless it's already here. Older downloads are removed.
async fn download(app: &AppHandle, version: &str, mut progress: impl FnMut(Option<u8>)) -> Result<PathBuf, String> {
    let _one_at_a_time = DOWNLOADING.lock().await;
    let disk = |error: std::io::Error| format!("Could not save the update: {error}");
    let dir = app.path().app_cache_dir().map_err(|e| e.to_string())?.join("updates");
    let name = format!("AutoLogin_{version}_android.apk");
    let apk = dir.join(&name);
    if apk.is_file() {
        return Ok(apk);
    }
    if dir.exists() {
        tokio::fs::remove_dir_all(&dir).await.map_err(disk)?;
    }
    tokio::fs::create_dir_all(&dir).await.map_err(disk)?;

    let url = format!("{RELEASES}/download/v{version}/{name}");
    let mut response = client()?.get(url).send().await.and_then(|r| r.error_for_status()).map_err(network)?;
    let total = response.content_length();
    let partial = dir.join("download.part");
    let mut file = tokio::fs::File::create(&partial).await.map_err(disk)?;
    let mut received: u64 = 0;
    let mut last_percent = None;
    while let Some(chunk) = response.chunk().await.map_err(network)? {
        received += chunk.len() as u64;
        if received > MAX_APK_BYTES {
            return Err("The update is larger than expected.".into());
        }
        file.write_all(&chunk).await.map_err(disk)?;
        let percent = total.map(|t| (received * 100 / t.max(1)).min(100) as u8);
        if percent != last_percent {
            last_percent = percent;
            progress(percent);
        }
    }
    file.sync_all().await.map_err(disk)?;
    drop(file);
    tokio::fs::rename(&partial, &apk).await.map_err(disk)?;
    Ok(apk)
}
