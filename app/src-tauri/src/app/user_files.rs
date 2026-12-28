//! Files the user picks in the system file dialog (import and export).
//!
//! On Android the dialog returns a `content://` URI, not a path. Only the
//! system's content resolver can open it, so `std::fs` fails on it with "No
//! such file or directory". The fs plugin opens both kinds.
//!
//! Opening a URI waits for the Android side, so commands that call this must
//! be `#[tauri::command(async)]` to stay off the main thread.

use std::fs::File;
use std::io::{self, Read, Write};

use tauri::{AppHandle, Runtime};
use tauri_plugin_fs::{FilePath, FsExt, OpenOptions};

/// Largest file accepted for import (backups are a few KB per account).
const MAX_IMPORT_BYTES: u64 = 10 * 1024 * 1024;

pub fn read_import<R: Runtime>(app: &AppHandle<R>, file: &FilePath) -> Result<String, String> {
    let mut options = OpenOptions::new();
    options.read(true);
    let opened = app.fs().open(file.clone(), options).map_err(|e| format!("Could not open the file: {e}"))?;
    read_limited(opened, MAX_IMPORT_BYTES)
}

/// Counts the bytes instead of asking for the size: files that come from a
/// cloud app such as Google Drive can be streams that report no size.
fn read_limited(reader: impl Read, max: u64) -> Result<String, String> {
    let mut bytes = Vec::new();
    reader.take(max + 1).read_to_end(&mut bytes).map_err(|e| format!("Could not read the file: {e}"))?;
    if bytes.len() as u64 > max {
        return Err("This file is too large to be an AutoLogin backup.".into());
    }
    String::from_utf8(bytes).map_err(|_| "Could not read the file: it is not a text file.".into())
}

/// Write a file readable only by the current user where the OS supports it.
pub fn write_private<R: Runtime>(app: &AppHandle<R>, file: &FilePath, text: &str) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    let mut opened = app.fs().open(file.clone(), options)?;
    // Files behind a URI belong to another app, which controls their access.
    if matches!(file, FilePath::Path(_)) {
        restrict_to_user(&opened)?;
    }
    opened.write_all(text.as_bytes())?;
    opened.flush()
}

#[cfg(unix)]
fn restrict_to_user(file: &File) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn restrict_to_user(_file: &File) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_up_to_the_limit_without_knowing_the_size() {
        assert_eq!(read_limited(&b"12345"[..], 5).unwrap(), "12345");
        assert!(read_limited(&b"123456"[..], 5).unwrap_err().contains("too large"));
    }

    #[test]
    fn rejects_files_that_are_not_text() {
        assert!(read_limited(&[0xff, 0xfe, 0x00][..], 10).unwrap_err().contains("not a text file"));
    }

    /// What the dialog sends must be recognised as a URI, or it is opened as a
    /// path and fails with "No such file or directory".
    #[test]
    fn picked_android_files_are_uris_and_desktop_files_are_paths() {
        let parse = |s: &str| serde_json::from_value::<FilePath>(serde_json::json!(s)).unwrap();
        assert!(matches!(parse("content://com.android.providers.downloads.documents/document/msf%3A42"), FilePath::Url(_)));
        assert!(matches!(parse("/Users/me/backup.autologin"), FilePath::Path(_)));
        assert!(matches!(parse(r"C:\Users\me\backup.autologin"), FilePath::Path(_)));
    }
}
