//! Boot service units: launchd on macOS, a systemd user unit on Linux.
//!
//! The unit runs `zovereign agent`, which reconciles the container every
//! thirty seconds. It never deletes data.

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    MacOs,
    Linux,
}

pub const LAUNCHD_LABEL: &str = "dev.zovereign.agent";

pub fn platform() -> Result<Platform> {
    #[cfg(target_os = "macos")]
    {
        Ok(Platform::MacOs)
    }
    #[cfg(target_os = "linux")]
    {
        Ok(Platform::Linux)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        bail!("Automatic start is supported on macOS (launchd) and Linux (systemd).")
    }
}

/// The unit body. Pure, so the content is testable without a service manager.
pub fn unit(platform: Platform, executable: &Path) -> String {
    let exe = executable.display();
    match platform {
        Platform::MacOs => format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
             <plist version=\"1.0\">\n\
             <dict>\n\
             \x20 <key>Label</key><string>{LAUNCHD_LABEL}</string>\n\
             \x20 <key>ProgramArguments</key>\n\
             \x20 <array>\n\
             \x20   <string>{exe}</string>\n\
             \x20   <string>agent</string>\n\
             \x20 </array>\n\
             \x20 <key>RunAtLoad</key><true/>\n\
             \x20 <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>\n\
             \x20 <key>ThrottleInterval</key><integer>30</integer>\n\
             </dict>\n\
             </plist>\n"
        ),
        Platform::Linux => format!(
            "[Unit]\n\
             Description=Zovereign status and update monitor\n\
             Wants=network-online.target\n\
             After=network-online.target docker.service\n\
             \n\
             [Service]\n\
             Type=simple\n\
             ExecStart={exe} agent\n\
             Restart=always\n\
             RestartSec=30\n\
             \n\
             [Install]\n\
             WantedBy=default.target\n"
        ),
    }
}

/// Where the unit is written. `base` is overridable so tests never touch the
/// user's real service manager directory.
pub fn unit_path(platform: Platform, base: &Path) -> PathBuf {
    match platform {
        Platform::MacOs => base.join("dev.zovereign.agent.plist"),
        Platform::Linux => base.join("zovereign-monitor.service"),
    }
}

fn base_dir(platform: Platform) -> Result<PathBuf> {
    let override_var = match platform {
        Platform::MacOs => "ZOVEREIGN_LAUNCHD_DIR",
        Platform::Linux => "ZOVEREIGN_SYSTEMD_DIR",
    };
    if let Some(value) = std::env::var_os(override_var) {
        return Ok(PathBuf::from(value));
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is not set")?;
    Ok(match platform {
        Platform::MacOs => home.join("Library").join("LaunchAgents"),
        Platform::Linux => home.join(".config").join("systemd").join("user"),
    })
}

pub fn install(executable: &Path) -> Result<PathBuf> {
    let platform = platform()?;
    let path = unit_path(platform, &base_dir(platform)?);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    std::fs::write(&path, unit(platform, executable))
        .with_context(|| format!("cannot write {}", path.display()))?;
    match platform {
        Platform::MacOs => {
            let _ = Command::new("launchctl").arg("unload").arg(&path).output();
            let output = Command::new("launchctl")
                .args(["load", "-w"])
                .arg(&path)
                .output()
                .context("cannot run launchctl")?;
            if !output.status.success() {
                bail!(
                    "launchctl reported: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
        }
        Platform::Linux => {
            let _ = Command::new("systemctl")
                .args(["--user", "daemon-reload"])
                .output();
            let output = Command::new("systemctl")
                .args(["--user", "enable", "--now", "zovereign-monitor.service"])
                .output()
                .context("cannot run systemctl")?;
            if !output.status.success() {
                bail!(
                    "systemctl reported: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
        }
    }
    Ok(path)
}

pub fn uninstall() -> Result<Option<PathBuf>> {
    let platform = platform()?;
    let path = unit_path(platform, &base_dir(platform)?);
    if !path.is_file() {
        return Ok(None);
    }
    match platform {
        Platform::MacOs => {
            let _ = Command::new("launchctl")
                .args(["unload", "-w"])
                .arg(&path)
                .output();
        }
        Platform::Linux => {
            let _ = Command::new("systemctl")
                .args(["--user", "disable", "--now", "zovereign-monitor.service"])
                .output();
        }
    }
    std::fs::remove_file(&path).ok();
    Ok(Some(path))
}

pub fn enabled() -> bool {
    let Ok(platform) = platform() else {
        return false;
    };
    match platform {
        Platform::MacOs => Command::new("launchctl")
            .args(["list", LAUNCHD_LABEL])
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false),
        Platform::Linux => Command::new("systemctl")
            .args(["--user", "is-enabled", "zovereign-monitor.service"])
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launchd_unit_runs_the_agent_and_restarts_it() {
        let body = unit(Platform::MacOs, Path::new("/usr/local/bin/zovereign"));
        assert!(body.contains("<string>agent</string>"));
        assert!(body.contains("dev.zovereign.agent"));
        assert!(body.contains("KeepAlive"));
        assert!(body.contains("RunAtLoad"));
        assert!(body.contains("/usr/local/bin/zovereign"));
    }

    #[test]
    fn systemd_unit_runs_the_agent_and_restarts_it() {
        let body = unit(Platform::Linux, Path::new("/usr/local/bin/zovereign"));
        assert!(body.contains("ExecStart=/usr/local/bin/zovereign agent"));
        assert!(body.contains("Restart=always"));
        assert!(body.contains("WantedBy=default.target"));
    }

    #[test]
    fn unit_names_differ_per_platform() {
        let base = Path::new("/tmp/base");
        assert_eq!(
            unit_path(Platform::MacOs, base),
            base.join("dev.zovereign.agent.plist")
        );
        assert_eq!(
            unit_path(Platform::Linux, base),
            base.join("zovereign-monitor.service")
        );
    }
}
