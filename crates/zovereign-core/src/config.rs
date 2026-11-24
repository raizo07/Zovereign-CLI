//! Persistent configuration and installation state.
//!
//! State lives in `$ZOVEREIGN_CONFIG_DIR`, else `$XDG_CONFIG_HOME/zovereign`,
//! else `~/.config/zovereign`, matching the upstream CLI layout.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const SCHEMA: u32 = 1;
pub const INSTALLATION_FILE: &str = "installation.json";

/// User-facing settings for one installation.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub image: String,
    pub container: String,
    pub volume: String,
    pub p2p_port: u16,
    pub grpc_port: u16,
    pub download_workers: u16,
    pub download_chunk_mib: u16,
    pub disk_reserve_gib: u64,
    /// Refuse a fresh install below this much free space.
    pub min_free_gb: u64,
    /// Named Docker context, when the engine is remote.
    pub context: Option<String>,
    /// Alternative Zakura snapshot catalog, forwarded to the container.
    pub zakura_manifest: Option<String>,
    /// Alternative lightwalletd snapshot catalog, forwarded to the container.
    pub lightwalletd_manifest: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            image: "ghcr.io/zcashlabs/zovereign:latest".to_string(),
            container: "zovereign".to_string(),
            volume: "zovereign-data".to_string(),
            p2p_port: 8233,
            grpc_port: 9067,
            download_workers: 6,
            download_chunk_mib: 256,
            disk_reserve_gib: 20,
            min_free_gb: 500,
            context: None,
            zakura_manifest: None,
            lightwalletd_manifest: None,
        }
    }
}

/// What was installed, and what it claims to run.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Runtime {
    pub image: String,
    pub image_id: Option<String>,
    pub digest: Option<String>,
    pub db_major: Option<String>,
    pub zakura_version: Option<String>,
    pub lightwalletd_version: Option<String>,
    /// Image that `update --rollback` returns to.
    pub previous_image: Option<String>,
}

/// The whole persisted document: settings plus the last known installation.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Installation {
    pub schema: u32,
    pub config: Config,
    pub runtime: Runtime,
    pub installed_at: Option<u64>,
    /// Docker engine identity, so a moved context cannot be mutated by accident.
    pub engine_id: Option<String>,
    pub health: Option<String>,
    pub attention: Option<String>,
    pub desired_running: bool,
    pub last_update_check: Option<u64>,
}

impl Default for Installation {
    fn default() -> Self {
        Self {
            schema: SCHEMA,
            config: Config::default(),
            runtime: Runtime::default(),
            installed_at: None,
            engine_id: None,
            health: None,
            attention: None,
            desired_running: true,
            last_update_check: None,
        }
    }
}

/// Location of the state directory and its files.
#[derive(Clone, Debug)]
pub struct Paths {
    pub dir: PathBuf,
}

impl Paths {
    /// Resolve from `--config-dir`, then the environment, then the XDG default.
    pub fn resolve(flag: Option<PathBuf>) -> Result<Self> {
        let dir = if let Some(path) = flag {
            path
        } else if let Some(value) = std::env::var_os("ZOVEREIGN_CONFIG_DIR") {
            PathBuf::from(value)
        } else if let Some(value) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            PathBuf::from(value).join("zovereign")
        } else {
            home()?.join(".config").join("zovereign")
        };
        let dir = if dir.is_absolute() {
            dir
        } else {
            std::env::current_dir()?.join(dir)
        };
        Ok(Self { dir })
    }

    pub fn installation_file(&self) -> PathBuf {
        self.dir.join(INSTALLATION_FILE)
    }

    pub fn log_file(&self) -> PathBuf {
        self.dir.join("zovereign.log")
    }

    pub fn ensure_dir(&self) -> Result<()> {
        std::fs::create_dir_all(&self.dir)
            .with_context(|| format!("cannot create {}", self.dir.display()))
    }

    /// Read the installation, or the defaults when nothing is recorded.
    pub fn load_installation(&self) -> Installation {
        std::fs::read_to_string(self.installation_file())
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    /// Write atomically, so an interrupted write cannot corrupt the state.
    pub fn save_installation(&self, value: &Installation) -> Result<()> {
        self.ensure_dir()?;
        let path = self.installation_file();
        let temporary = path.with_extension("json.tmp");
        let body = serde_json::to_string_pretty(value)?;
        std::fs::write(&temporary, format!("{body}\n"))
            .with_context(|| format!("cannot write {}", temporary.display()))?;
        std::fs::rename(&temporary, &path)
            .with_context(|| format!("cannot replace {}", path.display()))?;
        Ok(())
    }

    pub fn append_log(&self, message: &str) {
        let _ = self.ensure_dir();
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.log_file())
        {
            use std::io::Write;
            let _ = writeln!(file, "{stamp} {message}");
        }
    }
}

fn home() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .context("HOME is not set; pass --config-dir")
}

/// Whether a path looks like a directory this tool owns.
pub fn is_state_dir(path: &Path) -> bool {
    path.join(INSTALLATION_FILE).is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_target_the_published_image() {
        let config = Config::default();
        assert_eq!(config.image, "ghcr.io/zcashlabs/zovereign:latest");
        assert_eq!(config.volume, "zovereign-data");
        assert_eq!(config.grpc_port, 9067);
    }

    #[test]
    fn installation_round_trips_through_disk() {
        let dir = std::env::temp_dir().join(format!("zov-config-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = Paths { dir: dir.clone() };
        let mut installation = Installation::default();
        installation.runtime.image = "example:1".into();
        installation.config.container = "custom".into();
        paths.save_installation(&installation).unwrap();
        let loaded = paths.load_installation();
        assert_eq!(loaded.runtime.image, "example:1");
        assert_eq!(loaded.config.container, "custom");
        assert_eq!(loaded.schema, SCHEMA);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_state_yields_defaults() {
        let paths = Paths {
            dir: std::env::temp_dir().join("zov-definitely-absent"),
        };
        let loaded = paths.load_installation();
        assert!(loaded.installed_at.is_none());
        assert_eq!(loaded.config.image, Config::default().image);
    }

    #[test]
    fn relative_config_dir_is_made_absolute() {
        let paths = Paths::resolve(Some(PathBuf::from("relative-state"))).unwrap();
        assert!(paths.dir.is_absolute());
    }
}
