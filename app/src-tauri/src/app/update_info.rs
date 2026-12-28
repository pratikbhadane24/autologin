//! What desktop and phone updates share.

use serde::Serialize;

pub const UPDATE_EVENT: &str = "update-status";

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum UpdateStatus {
    UpToDate,
    Available { version: String, notes: Option<String> },
    Downloading { percent: Option<u8> },
    Failed { message: String },
}

/// Plain `MAJOR.MINOR.PATCH` only: published releases are never pre-releases,
/// and the version becomes part of a download address and a file name.
fn parse_version(version: &str) -> Option<[u32; 3]> {
    let numbers: Vec<u32> = version.split('.').map(|part| part.parse().ok()).collect::<Option<_>>()?;
    numbers.try_into().ok()
}

/// Is `offered` a well-formed release newer than `installed`? A pre-release
/// (`2.4.0-beta.1`) is older than its final release.
pub fn is_newer(offered: &str, installed: &str) -> bool {
    let (base, is_prerelease) = match installed.split_once('-') {
        Some((base, _)) => (base, true),
        None => (installed, false),
    };
    match (parse_version(offered), parse_version(base)) {
        (Some(offered), Some(installed)) => offered > installed || (is_prerelease && offered == installed),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions_by_number() {
        assert!(is_newer("2.10.0", "2.9.9"));
        assert!(!is_newer("2.4.0", "2.4.0"));
        assert!(!is_newer("2.3.9", "2.4.0"));
        assert!(is_newer("2.4.0", "2.4.0-beta.1"));
        assert!(!is_newer("2.3.0", "2.4.0-beta.1"));
    }

    #[test]
    fn ignores_anything_that_is_not_a_plain_version() {
        for bad in ["", "2.5", "2.5.0.1", "9.0.0/../../x", "3.0.0-beta.1", "v3.0.0"] {
            assert!(!is_newer(bad, "2.4.0"), "{bad}");
        }
    }
}
