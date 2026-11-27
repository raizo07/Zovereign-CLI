//! Replace this CLI with a newer signed release.
//!
//! The installer is compiled into the binary, so the signature and checksum
//! that verified this executable also verify its replacement. Nothing is
//! fetched to decide how to verify.
//!
//! A source build has no release version, so it cannot compare itself with the
//! registry; it reports that instead of guessing.

use anyhow::{bail, Context, Result};
use serde_json::{json, Map, Value};
use std::path::Path;
use std::process::Command;

const REPO_OWNER: &str = "raizo07";
const REPO_NAME: &str = "Zovereign-CLI";
const RELEASE_VERSION: Option<&str> = option_env!("ZOVEREIGN_RELEASE_VERSION");
const INSTALLER: &str = include_str!("../../../scripts/install-cli.sh");

/// `(major, minor, patch)` from `v1.2.3` or `1.2.3`.
pub fn parse(version: &str) -> Option<(u64, u64, u64)> {
    let digits = version.strip_prefix('v').unwrap_or(version);
    if digits.is_empty()
        || !digits
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.')
    {
        return None;
    }
    let mut parts = digits.split('.').map(|part| part.parse::<u64>().ok());
    let version = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(version)
}

/// Whether `latest` is strictly newer than `current`. Unparsable input is never newer.
pub fn is_newer(latest: &str, current: &str) -> bool {
    match (parse(latest), parse(current)) {
        (Some(latest), Some(current)) => latest > current,
        _ => false,
    }
}

/// The outcome of comparing this binary with the latest published release.
#[derive(Clone, Debug)]
pub struct Check {
    pub current: Option<String>,
    pub latest: Option<String>,
    /// Why a comparison was impossible, when it was.
    pub note: Option<String>,
}

impl Check {
    /// The tag to install when it is newer than this binary.
    pub fn available(&self) -> Option<&str> {
        let latest = self.latest.as_deref()?;
        let current = self.current.as_deref()?;
        is_newer(latest, current).then_some(latest)
    }

    /// A short, human-readable state.
    pub fn state(&self) -> String {
        if self.available().is_some() {
            return "available".to_string();
        }
        match (&self.current, &self.latest) {
            (None, _) => "unavailable for source builds; rebuild or use the installer".to_string(),
            (Some(_), None) => self
                .note
                .clone()
                .unwrap_or_else(|| "no release published".to_string()),
            (Some(current), Some(latest)) => format!("up to date ({current}, latest {latest})"),
        }
    }

    /// Fields for `--json` output.
    pub fn fields(&self) -> Map<String, Value> {
        let mut fields = Map::new();
        fields.insert(
            "version".into(),
            json!(self
                .current
                .clone()
                .unwrap_or_else(|| env!("CARGO_PKG_VERSION").into())),
        );
        if let Some(latest) = &self.latest {
            fields.insert("latest".into(), json!(latest));
        }
        fields.insert("state".into(), json!(self.state()));
        fields.insert("available".into(), json!(self.available().is_some()));
        fields
    }
}

/// Look up the latest release tag. A missing release is not an error.
fn latest_tag() -> Result<Option<String>> {
    let url = format!("https://github.com/{REPO_OWNER}/{REPO_NAME}/releases/latest");
    let output = Command::new("curl")
        .args(["-fsSL", "-o", "/dev/null", "-w", "%{url_effective}", &url])
        .output()
        .context("curl is required to check for CLI releases")?;
    if !output.status.success() {
        return Ok(None);
    }
    let effective = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let tag = effective.rsplit('/').next().unwrap_or("").to_string();
    Ok(parse(&tag).map(|_| tag))
}

/// Compare this binary with the latest release. Never fails: a lookup problem is
/// reported in `note` so a runtime update can still proceed.
pub fn check() -> Check {
    let current = RELEASE_VERSION.map(str::to_string);
    if current.is_none() {
        return Check {
            current,
            latest: None,
            note: None,
        };
    }
    match latest_tag() {
        Ok(Some(tag)) => Check {
            current,
            latest: Some(tag),
            note: None,
        },
        Ok(None) => Check {
            current,
            latest: None,
            note: Some("no release published".into()),
        },
        Err(error) => Check {
            current,
            latest: None,
            note: Some(format!("{error:#}")),
        },
    }
}

/// Install `tag` by running the embedded installer.
pub fn apply(tag: &str, dir: Option<&Path>) -> Result<()> {
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(INSTALLER)
        .arg("zovereign-installer")
        .arg("--version")
        .arg(tag);
    if let Some(dir) = dir {
        command.arg("--dir").arg(dir);
    }
    let status = command
        .status()
        .context("cannot run the embedded installer")?;
    if !status.success() {
        bail!("the installer exited with {status}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_parse_only_three_numeric_parts() {
        assert_eq!(parse("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse("1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse("v1.2"), None);
        assert_eq!(parse("v1.2.3.4"), None);
        assert_eq!(parse("v1.2.3-rc1"), None);
        assert_eq!(parse(""), None);
    }

    #[test]
    fn newer_compares_semantically_not_lexically() {
        assert!(is_newer("v1.10.0", "v1.9.9"));
        assert!(is_newer("v2.0.0", "v1.99.99"));
        assert!(!is_newer("v1.0.0", "v1.0.0"));
        assert!(!is_newer("v0.9.0", "v1.0.0"));
        assert!(!is_newer("garbage", "v1.0.0"));
    }

    #[test]
    fn a_source_build_reports_itself_as_unavailable() {
        let check = Check {
            current: None,
            latest: None,
            note: None,
        };
        assert_eq!(check.available(), None);
        assert!(check.state().contains("source builds"));
        assert_eq!(check.fields()["available"], json!(false));
    }

    #[test]
    fn an_available_release_is_reported_with_its_tag() {
        let check = Check {
            current: Some("v1.0.0".into()),
            latest: Some("v1.1.0".into()),
            note: None,
        };
        assert_eq!(check.available(), Some("v1.1.0"));
        assert_eq!(check.state(), "available");
        assert_eq!(check.fields()["latest"], json!("v1.1.0"));
    }

    #[test]
    fn a_missing_release_explains_itself() {
        let check = Check {
            current: Some("v1.0.0".into()),
            latest: None,
            note: Some("no release published".into()),
        };
        assert_eq!(check.available(), None);
        assert_eq!(check.state(), "no release published");
    }

    #[test]
    fn the_installer_is_embedded() {
        assert!(
            INSTALLER.contains("verify-blob"),
            "installer lost signature verification"
        );
        assert!(
            INSTALLER.contains("checksums.txt"),
            "installer lost the checksum step"
        );
        assert!(
            INSTALLER.contains(REPO_NAME),
            "installer lost the repository name"
        );
    }
}
