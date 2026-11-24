//! Reading the data volume through the image itself.
//!
//! The volume cannot be inspected from the host, so a short-lived helper
//! container mounts it read-only-in-effect and reports both the runtime's
//! `status.json` and the integrity of each restored component. This mirrors the
//! layout checks the image's own bootstrap performs before it reuses a database.

use crate::config::Config;
use crate::docker::Docker;
use crate::model::Probe;
use anyhow::Result;

/// Prints `{"status":..., "components":..., "free_bytes":...}` for `/data`.
///
/// Kept as Python because it executes inside the image, which ships Python; the
/// host binary never depends on it.
pub const SCRIPT: &str = r#"import json, pathlib, shutil, sys
major = sys.argv[1]
root = pathlib.Path("/data")
out = {"status": None, "components": {}, "free_bytes": None}
try:
    out["free_bytes"] = shutil.disk_usage(root).free
except OSError:
    pass
status_path = root / "status.json"
if status_path.is_file():
    try:
        out["status"] = json.loads(status_path.read_text())
    except ValueError:
        out["status"] = {"phase": "unknown", "message": "status file is unreadable"}
checks = {
    "zakura": ("state/v%s/mainnet" % major, ["CURRENT"], "MANIFEST-"),
    "lightwalletd": ("db/main", ["blocks", "lengths"], None),
}
for kind, (relative, required, prefix) in checks.items():
    base = root / kind
    marker = base / ".bootstrap.json"
    database = base / relative
    if base.is_dir():
        if prefix:
            valid = all((database / n).is_file() for n in required) and any(database.glob(prefix + "*"))
            detail = "database present" if valid else "database missing or incomplete"
        else:
            valid = all((database / n).is_file() and (database / n).stat().st_size > 0 for n in required)
            detail = "database present" if valid else "database missing or empty"
    else:
        valid = False
        detail = "not downloaded yet"
    out["components"][kind] = {"present": base.is_dir(), "marker": marker.is_file(),
                               "valid": valid, "detail": detail}
print(json.dumps(out))
"#;

/// Inspect the volume. Returns an empty probe when the image is not available,
/// so callers never trigger a pull just to look at a directory.
pub fn probe(docker: &Docker, config: &Config, image: &str) -> Result<Probe> {
    if image.is_empty() || !docker.image_present(image)? {
        return Ok(Probe::default());
    }
    let mount = format!("type=volume,src={},dst=/data", config.volume);
    let major = docker
        .image_env(image)?
        .get("ZAKURA_DB_MAJOR")
        .cloned()
        .unwrap_or_else(|| "30".to_string());
    let text = docker.helper(
        image,
        "python3",
        &["-c", SCRIPT, &major],
        &["--mount", &mount],
    )?;
    Ok(serde_json::from_str(&text).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_checks_the_same_layout_the_image_requires() {
        for needle in [
            "state/v%s/mainnet",
            "CURRENT",
            "MANIFEST-",
            "db/main",
            "blocks",
            "lengths",
        ] {
            assert!(SCRIPT.contains(needle), "probe script lost {needle}");
        }
    }

    #[test]
    fn probe_output_parses_both_components() {
        let text = r#"{"status":{"phase":"ready","completed_bytes":1,"total_bytes":2},
            "components":{"zakura":{"present":true,"marker":true,"valid":true,"detail":"database present"},
                          "lightwalletd":{"present":false,"marker":false,"valid":false,"detail":"not downloaded yet"}},
            "free_bytes":1024}"#;
        let probe: Probe = serde_json::from_str(text).unwrap();
        assert!(probe.component("zakura").valid);
        assert!(!probe.component("lightwalletd").valid);
        assert_eq!(probe.free_bytes, Some(1024));
    }
}
