//! Lifecycle decisions: preflight, install, status, diagnosis, repair, update.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::net::TcpListener;
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::config::{Config, Installation, Paths, Runtime};
use crate::docker::Docker;
use crate::model::{Action, Check, ComponentState, Finding, Level, Probe, Progress};
use crate::probe;
use crate::report::{render_checks, Reporter};

pub const LABEL: &str = "dev.zovereign.managed";
pub const RECOMMENDED_FREE_GB: u64 = 1000;
pub const MIN_RAM_GIB: u64 = 6;
pub const RECOMMENDED_RAM_GIB: u64 = 16;
pub const MIN_CPUS: u64 = 2;
pub const RECOMMENDED_CPUS: u64 = 4;

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or(0)
}

#[derive(Clone, Debug, Default)]
pub struct InstallOptions {
    pub dry_run: bool,
    pub local_image: bool,
    pub build: bool,
    pub min_free_gb: Option<u64>,
    pub timeout: Option<u64>,
}

#[derive(Clone, Debug, Default)]
pub struct RepairOptions {
    pub action: Option<Action>,
    pub dry_run: bool,
    pub timeout: Option<u64>,
}

#[derive(Clone, Debug, Default)]
pub struct UpdateOptions {
    pub check: bool,
    pub rollback: bool,
    pub local_image: bool,
    pub timeout: Option<u64>,
}

/// How a flow that waits for readiness ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Healthy and serving.
    Ready,
    /// Still bootstrapping when the wait window closed.
    Running,
    /// Stopped or reported an error.
    Failed,
    /// Nothing was changed.
    DryRun,
}

/// A container as the CLI cares about it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ContainerSummary {
    pub name: String,
    pub running: bool,
    pub status: String,
    pub health: String,
    pub image: String,
    pub restarts: u64,
    pub started_at: Option<String>,
    pub labels: BTreeMap<String, String>,
}

impl ContainerSummary {
    pub fn from_inspect(value: &Value) -> Self {
        let labels = value["Config"]["Labels"]
            .as_object()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|(key, item)| {
                        item.as_str().map(|text| (key.clone(), text.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            name: value["Name"]
                .as_str()
                .unwrap_or("")
                .trim_start_matches('/')
                .to_string(),
            running: value["State"]["Running"].as_bool().unwrap_or(false),
            status: value["State"]["Status"]
                .as_str()
                .unwrap_or("unknown")
                .to_string(),
            health: value["State"]["Health"]["Status"]
                .as_str()
                .unwrap_or("none")
                .to_string(),
            image: value["Config"]["Image"].as_str().unwrap_or("").to_string(),
            restarts: value["RestartCount"].as_u64().unwrap_or(0),
            started_at: value["State"]["StartedAt"].as_str().map(str::to_string),
            labels,
        }
    }

    pub fn managed(&self) -> bool {
        self.labels.get(LABEL).map(String::as_str) == Some("1")
    }
}

/// What `status` reports.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StatusReport {
    pub installed: bool,
    pub container: Option<ContainerSummary>,
    pub progress: Option<Progress>,
    pub components: BTreeMap<String, ComponentState>,
    pub volume_bytes: Option<u64>,
    pub free_bytes: Option<u64>,
    pub findings: Vec<Finding>,
}

/// The result of comparing the configured image with the registry.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RuntimeCheck {
    /// `None` when the registry digest could not be determined.
    pub available: Option<bool>,
    pub local_digest: Option<String>,
    pub remote_digest: Option<String>,
    pub detail: String,
}

/// What `doctor` reports.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DoctorReport {
    pub checks: Vec<Check>,
    pub findings: Vec<Finding>,
    pub components: BTreeMap<String, ComponentState>,
}

pub struct Manager {
    pub docker: Docker,
    pub paths: Paths,
    pub cfg: Config,
}

impl Manager {
    pub fn load(paths: Paths, image: Option<String>, context: Option<String>) -> Result<Self> {
        let installation = paths.load_installation();
        let mut cfg = installation.config.clone();
        if let Some(image) = image {
            cfg.image = image;
        }
        if let Some(context) = context {
            cfg.context = Some(context);
        }
        if cfg.zakura_manifest.is_none() {
            cfg.zakura_manifest = std::env::var("ZAKURA_SNAPSHOT_MANIFEST").ok();
        }
        if cfg.lightwalletd_manifest.is_none() {
            cfg.lightwalletd_manifest = std::env::var("LIGHTWALLETD_SNAPSHOT_MANIFEST").ok();
        }
        let docker = Docker::new(cfg.context.clone());
        Ok(Self { docker, paths, cfg })
    }

    pub fn installation(&self) -> Installation {
        self.paths.load_installation()
    }

    fn save(&self, persist_config: bool, update: impl FnOnce(&mut Installation)) -> Result<()> {
        let mut installation = self.paths.load_installation();
        if persist_config {
            installation.config = self.cfg.clone();
        }
        update(&mut installation);
        self.paths.save_installation(&installation)
    }

    pub fn container(&self) -> Result<Option<ContainerSummary>> {
        Ok(self
            .docker
            .container(&self.cfg.container)?
            .map(|value| ContainerSummary::from_inspect(&value)))
    }

    /// The Docker engine identity, used to detect a moved context.
    pub fn engine_id(&self) -> Result<String> {
        self.docker.engine_id()
    }

    pub fn probe(&self, image: &str) -> Result<Probe> {
        probe::probe(&self.docker, &self.cfg, image)
    }

    fn image_for(&self, container: &ContainerSummary) -> String {
        if container.image.is_empty() {
            self.cfg.image.clone()
        } else {
            container.image.clone()
        }
    }

    fn stored_image(&self) -> String {
        let stored = self.installation().runtime.image;
        if stored.is_empty() {
            self.cfg.image.clone()
        } else {
            stored
        }
    }

    // ----------------------------------------------------------------- checks

    /// Free space where the Docker host keeps its data, in GiB.
    pub fn free_gb(&self) -> Result<f64> {
        let home = std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| "/".into());
        let output = Command::new("df")
            .arg("-k")
            .arg(&home)
            .output()
            .context("cannot run df")?;
        let text = String::from_utf8_lossy(&output.stdout);
        let line = text.lines().last().unwrap_or("");
        let available = line.split_whitespace().nth(3).unwrap_or("0");
        Ok(available.parse::<f64>().unwrap_or(0.0) / 1024.0 / 1024.0)
    }

    pub fn preflight(&self, fresh: bool) -> Result<Vec<Check>> {
        let mut checks = Vec::new();
        let engine = match self.docker.engine() {
            Ok(engine) => engine,
            Err(_) => {
                checks.push(
                    Check::fail("docker", "Docker engine is not reachable")
                        .hint("Install Docker Desktop or Docker Engine, then start it."),
                );
                return Ok(checks);
            }
        };
        let version = self.docker.version().unwrap_or_else(|_| "?".into());
        let arch = engine["Architecture"]
            .as_str()
            .unwrap_or("unknown")
            .to_string();
        checks.push(Check::ok(
            "docker",
            format!("Docker {version} running ({arch})"),
        ));

        if matches!(arch.as_str(), "x86_64" | "amd64" | "aarch64" | "arm64") {
            let flavour = if arch.contains("arm") || arch.contains("aarch") {
                "arm64"
            } else {
                "amd64"
            };
            checks.push(Check::ok(
                "architecture",
                format!("Linux {flavour} image available"),
            ));
        } else {
            checks.push(
                Check::fail(
                    "architecture",
                    format!("unsupported CPU architecture: {arch}"),
                )
                .hint("Zovereign publishes Linux amd64 and arm64 images only."),
            );
        }

        let cpus = engine["NCPU"].as_u64().unwrap_or(1);
        checks.push(if cpus >= RECOMMENDED_CPUS {
            Check::ok("cpu", format!("{cpus} CPU cores"))
        } else if cpus >= MIN_CPUS {
            Check::warn("cpu", format!("{cpus} CPU cores"))
                .hint("Four cores are recommended for the restore and the node.")
        } else {
            Check::fail("cpu", format!("{cpus} CPU cores"))
                .hint("Allocate at least 4 CPUs to Docker.")
        });

        let memory_gib = engine["MemTotal"].as_u64().unwrap_or(0) / 1024_u64.pow(3);
        checks.push(if memory_gib >= RECOMMENDED_RAM_GIB {
            Check::ok(
                "memory",
                format!("{memory_gib} GiB RAM available to Docker"),
            )
        } else if memory_gib >= MIN_RAM_GIB {
            Check::warn(
                "memory",
                format!("{memory_gib} GiB RAM available to Docker"),
            )
            .hint("Allocate 16 GiB to Docker's VM (Docker Desktop > Settings > Resources).")
        } else {
            Check::fail(
                "memory",
                format!("{memory_gib} GiB RAM available to Docker"),
            )
            .hint("Allocate 16 GiB to Docker's VM (Docker Desktop > Settings > Resources).")
        });

        let free_gb = self.free_gb().unwrap_or(0.0);
        let (level, detail, hint) = check_storage(free_gb, self.cfg.min_free_gb, fresh);
        let detail = if fresh {
            detail
        } else {
            format!("existing data volume is reused; {detail}")
        };
        checks.push(Check::new("storage", level, detail).hint(hint));

        let busy = self
            .container()?
            .map(|state| state.running)
            .unwrap_or(false);
        for (label, port) in [
            ("p2p port", self.cfg.p2p_port),
            ("grpc port", self.cfg.grpc_port),
        ] {
            if !busy && !port_free(port) {
                checks.push(
                    Check::warn(label, format!("port {port} is already in use"))
                        .hint("Stop the other service or choose another port."),
                );
            } else {
                checks.push(Check::ok(label, format!("port {port} available")));
            }
        }
        Ok(checks)
    }

    /// Start Docker Desktop when the engine is down, if the user agrees.
    pub fn ensure_engine(&self, reporter: &mut dyn Reporter, assume_yes: bool) -> Result<()> {
        if self.docker.engine().is_ok() {
            return Ok(());
        }
        if cfg!(target_os = "macos")
            && reporter.confirm(
                "Docker is not running. Start Docker Desktop now?",
                true,
                assume_yes,
            )
        {
            let _ = Command::new("open").arg("-a").arg("Docker").output();
            reporter.info("Starting Docker Desktop ...");
            for _ in 0..60 {
                if self.docker.engine().is_ok() {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_secs(2));
            }
        }
        bail!("Docker engine is not reachable. Start Docker, or install it if it is missing.")
    }

    // ---------------------------------------------------------------- install

    pub fn install(
        &self,
        options: &InstallOptions,
        reporter: &mut dyn Reporter,
        assume_yes: bool,
    ) -> Result<Outcome> {
        if self.container()?.is_some() {
            bail!("Zovereign is already installed. Use `zovereign status` or `zovereign update`.");
        }
        self.ensure_engine(reporter, assume_yes)?;

        let fresh = !self.volume_exists()?;
        let checks = self.preflight(fresh)?;
        render_checks(reporter, &checks);
        if checks.iter().any(|check| check.level == Level::Fail) {
            bail!("This machine cannot run zovereign yet. Nothing was changed.");
        }

        reporter.line("");
        if fresh {
            reporter.info("First start downloads about 300 GB, then restores two databases.");
        } else {
            reporter
                .info("An existing data volume will be reused; no snapshot is downloaded again.");
        }
        reporter.info("Expect a few hours on a fast connection; later starts take seconds.");
        if !reporter.confirm("Continue?", true, assume_yes) {
            bail!("Cancelled. Nothing was changed.");
        }
        if options.dry_run {
            return Ok(Outcome::DryRun);
        }

        reporter.step(2, 5, "Preparing the image");
        let image = self.cfg.image.clone();
        if options.build {
            let repo = std::env::current_dir()?;
            if !repo.join("Dockerfile").is_file() {
                bail!("--build needs a checkout containing a Dockerfile.");
            }
            let repo_path = repo.display().to_string();
            reporter.info(&format!("Building {image} from {repo_path}"));
            self.docker.text(&["build", "-t", &image, &repo_path])?;
            reporter.ok("Image built");
        } else if options.local_image {
            if !self.docker.image_present(&image)? {
                bail!("--local-image was given but {image} is not present on this engine.");
            }
            reporter.ok(&format!("Using local image {image}"));
        } else {
            reporter.info(&format!("Pulling {image}"));
            self.docker.pull(&image)?;
            reporter.ok("Image pulled");
        }

        let env = self.docker.image_env(&image)?;
        let runtime = Runtime {
            image: image.clone(),
            image_id: self.docker.image_id(&image)?,
            digest: self.docker.image_digest(&image)?,
            db_major: env.get("ZAKURA_DB_MAJOR").cloned(),
            zakura_version: env.get("ZAKURA_VERSION").cloned(),
            lightwalletd_version: env.get("LIGHTWALLETD_VERSION").cloned(),
            previous_image: None,
        };

        reporter.step(3, 5, "Preparing the data volume");
        if fresh {
            let label = format!("{LABEL}=1");
            self.docker
                .text(&["volume", "create", "--label", &label, &self.cfg.volume])?;
            reporter.ok(&format!(
                "Created {}; it survives restarts and updates",
                self.cfg.volume
            ));
        } else {
            let probe = self.probe(&image)?;
            let restored: Vec<&str> = probe
                .components
                .iter()
                .filter(|(_, state)| state.valid)
                .map(|(kind, _)| kind.as_str())
                .collect();
            let suffix = if restored.is_empty() {
                String::new()
            } else {
                format!(" ({} already restored)", restored.join(", "))
            };
            reporter.ok(&format!("Reusing {}{suffix}", self.cfg.volume));
        }

        reporter.step(4, 5, "Starting the container");
        let args = run_args(&self.cfg, &image, runtime.digest.as_deref().unwrap_or(""));
        self.docker.text(&as_args(&args))?;
        reporter.ok(&format!("Container {} is running", self.cfg.container));

        let engine_id = self.docker.engine_id().ok();
        self.save(true, |installation| {
            installation.runtime = runtime.clone();
            installation.installed_at = Some(now());
            installation.engine_id = engine_id;
            installation.desired_running = true;
            installation.health = Some("starting".into());
            installation.attention = None;
        })?;

        reporter.info("Bootstrap continues in the background; Ctrl-C does not stop it.");
        let live = reporter.interactive();
        let outcome = self.wait_ready(options.timeout, reporter, live)?;
        let health = match outcome {
            Outcome::Ready => "healthy",
            Outcome::Running => "starting",
            _ => "failed",
        };
        self.save(false, |installation| {
            installation.health = Some(health.into());
        })?;
        Ok(outcome)
    }

    /// Take ownership of a container installed by hand, without touching it.
    pub fn adopt(&self, name: &str, reporter: &mut dyn Reporter) -> Result<()> {
        let Some(value) = self.docker.container(name)? else {
            bail!("No container named {name} on this engine.");
        };
        let state = ContainerSummary::from_inspect(&value);
        let value_mounts = value["Mounts"].as_array().cloned().unwrap_or_default();
        let volume = value_mounts
            .iter()
            .find(|mount| mount["Destination"] == "/data")
            .and_then(|mount| mount["Name"].as_str())
            .map(str::to_string);
        let Some(volume) = volume else {
            bail!("Container {name} has no /data volume; it is not a zovereign runtime.");
        };
        let env = self.docker.image_env(&state.image)?;
        let Some(db_major) = env.get("ZAKURA_DB_MAJOR").cloned() else {
            bail!("Container {name} does not run a supported image (missing ZAKURA_DB_MAJOR).");
        };

        let image = state.image.clone();
        self.save(true, |installation| {
            installation.config.container = name.to_string();
            installation.config.volume = volume.clone();
            installation.runtime = Runtime {
                image: image.clone(),
                image_id: self.docker.image_id(&image).ok().flatten(),
                digest: self.docker.image_digest(&image).ok().flatten(),
                db_major: Some(db_major),
                zakura_version: env.get("ZAKURA_VERSION").cloned(),
                lightwalletd_version: env.get("LIGHTWALLETD_VERSION").cloned(),
                previous_image: None,
            };
            installation.installed_at = Some(now());
            installation.engine_id = self.docker.engine_id().ok();
            installation.desired_running = state.running;
            installation.health = Some(state.health.clone());
        })?;
        reporter.ok(&format!(
            "Adopted {name} (volume {volume}); it was not modified."
        ));
        Ok(())
    }

    fn volume_exists(&self) -> Result<bool> {
        Ok(self
            .docker
            .text_or_none(&["volume", "inspect", &self.cfg.volume])
            .is_some())
    }

    // ----------------------------------------------------------------- status

    pub fn status(&self) -> Result<StatusReport> {
        let Some(container) = self.container()? else {
            return Ok(StatusReport::default());
        };
        let image = self.image_for(&container);
        let probe = self.probe(&image)?;
        let logs = self
            .docker
            .logs(&self.cfg.container, 120)
            .unwrap_or_default();
        let findings = diagnose(
            Some(&container),
            container.managed(),
            &probe,
            &logs,
            container.image == self.cfg.image,
        );
        Ok(StatusReport {
            installed: true,
            progress: probe.status.clone(),
            components: probe.components.clone(),
            volume_bytes: self.volume_bytes(),
            free_bytes: probe.free_bytes,
            findings,
            container: Some(container),
        })
    }

    pub fn doctor(&self) -> Result<DoctorReport> {
        let container = self.container()?;
        let checks = self.preflight(container.is_none())?;
        let Some(container) = container else {
            return Ok(DoctorReport {
                checks,
                findings: Vec::new(),
                components: BTreeMap::new(),
            });
        };
        let image = self.image_for(&container);
        let probe = self.probe(&image)?;
        let logs = self
            .docker
            .logs(&self.cfg.container, 200)
            .unwrap_or_default();
        let findings = diagnose(
            Some(&container),
            container.managed(),
            &probe,
            &logs,
            container.image == self.cfg.image,
        );
        Ok(DoctorReport {
            checks,
            findings,
            components: probe.components,
        })
    }

    /// Ask the registry for the platform digest without downloading the image.
    pub fn check_runtime(&self) -> Result<RuntimeCheck> {
        if !self.docker.image_present(&self.cfg.image)? {
            return Ok(RuntimeCheck {
                available: Some(true),
                local_digest: None,
                remote_digest: None,
                detail: format!("{} is not present locally", self.cfg.image),
            });
        }
        let local = self.docker.repo_digest(&self.cfg.image);
        let arch = self.engine_arch()?;
        let remote = self.registry_digest(&self.cfg.image, &arch);
        let available = match (&local, &remote) {
            (Some(local), Some(remote)) => Some(local != remote),
            _ => None,
        };
        let detail = match (&local, &remote) {
            (Some(_), Some(_)) => format!("registry digest for linux/{arch}"),
            (None, _) => "the local image has no registry digest (built or loaded locally)".into(),
            _ => "the registry digest is unavailable (private or unsupported registry)".into(),
        };
        Ok(RuntimeCheck {
            available,
            local_digest: local,
            remote_digest: remote,
            detail,
        })
    }

    fn engine_arch(&self) -> Result<String> {
        let arch = self.docker.engine()?["Architecture"]
            .as_str()
            .unwrap_or("")
            .to_ascii_lowercase();
        Ok(match arch.as_str() {
            "aarch64" | "arm64" => "arm64".to_string(),
            "x86_64" | "amd64" => "amd64".to_string(),
            other => other.to_string(),
        })
    }

    fn registry_digest(&self, image: &str, arch: &str) -> Option<String> {
        let index = self.docker.json_or_none(&["manifest", "inspect", image])?;
        for entry in index.get("manifests")?.as_array()? {
            let platform = &entry["platform"];
            if platform["os"] == "linux" && platform["architecture"] == arch {
                return entry["digest"].as_str().map(str::to_string);
            }
        }
        None
    }

    fn volume_bytes(&self) -> Option<u64> {
        let value = self
            .docker
            .json_or_none(&["system", "df", "-v", "--format", "{{json .}}"])?;
        for volume in value.get("Volumes")?.as_array()? {
            let name = volume["Name"]
                .as_str()
                .or_else(|| volume["VolumeName"].as_str())?;
            if name == self.cfg.volume {
                return parse_size(volume["Size"].as_str()?);
            }
        }
        None
    }

    // ----------------------------------------------------------------- repair

    pub fn repair(
        &self,
        options: &RepairOptions,
        reporter: &mut dyn Reporter,
        assume_yes: bool,
    ) -> Result<Outcome> {
        let Some(container) = self.container()? else {
            if !self.volume_exists()? {
                bail!("Nothing to repair: zovereign is not installed.");
            }
            if options.dry_run {
                reporter.info("Dry run: would recreate the container from the existing volume.");
                return Ok(Outcome::DryRun);
            }
            reporter.info("Recreating the container from the existing data volume.");
            let image = self.stored_image();
            self.run_existing_image(&image)?;
            return self.wait_ready(options.timeout, reporter, false);
        };

        let image = self.image_for(&container);
        let probe = self.probe(&image)?;
        let logs = self
            .docker
            .logs(&self.cfg.container, 200)
            .unwrap_or_default();
        let findings = diagnose(
            Some(&container),
            container.managed(),
            &probe,
            &logs,
            container.image == self.cfg.image,
        );

        let chosen = match options.action {
            Some(action) if action != Action::None => action,
            _ => {
                let Some(finding) = findings
                    .iter()
                    .find(|finding| finding.action != Action::None)
                else {
                    reporter.ok("Everything looks healthy; nothing to repair.");
                    return Ok(Outcome::Ready);
                };
                reporter.line(&finding.title);
                if !finding.advice.is_empty() {
                    reporter.info(&finding.advice);
                }
                finding.action
            }
        };

        if options.dry_run {
            reporter.info(&format!("Dry run: would apply {}.", chosen.as_str()));
            return Ok(Outcome::DryRun);
        }

        self.apply(chosen, &image, reporter, assume_yes)?;
        if chosen == Action::FreeDisk {
            return Ok(Outcome::Ready);
        }
        reporter.info("Waiting for the stack to come back ...");
        let outcome = self.wait_ready(options.timeout, reporter, false)?;
        if outcome == Outcome::Ready {
            self.save(false, |installation| {
                installation.health = Some("healthy".into());
                installation.attention = None;
            })?;
        }
        Ok(outcome)
    }

    fn apply(
        &self,
        action: Action,
        image: &str,
        reporter: &mut dyn Reporter,
        assume_yes: bool,
    ) -> Result<()> {
        match action {
            Action::None => Ok(()),
            Action::Start => {
                reporter.info("Starting the existing container. The data volume is untouched.");
                self.docker.text(&["start", &self.cfg.container])?;
                Ok(())
            }
            Action::Restart => {
                reporter.info("Restarting the container. The data volume is untouched.");
                self.docker
                    .text(&["restart", "-t", "120", &self.cfg.container])?;
                Ok(())
            }
            Action::Recreate => {
                if !self.docker.image_present(image)? {
                    bail!(
                        "Image {image} is not available locally, so the container was left untouched. \
                         Run `zovereign update` to fetch it."
                    );
                }
                reporter.info("Recreating the container from the same data volume. Nothing is downloaded again.");
                let _ = self.docker.text_or_none(&["rm", "-f", &self.cfg.container]);
                self.run_existing_image(image)
            }
            Action::ResetZakura | Action::ResetLightwalletd => {
                let kind = action.component().unwrap_or("zakura");
                let size = if kind == "zakura" {
                    "about 275 GB"
                } else {
                    "about 25 GB"
                };
                reporter.line("");
                reporter.line(&format!(
                    "This deletes /data/{kind} and downloads it again ({size})."
                ));
                reporter.line(&format!(
                    "The other component is kept, and the {} volume is never removed.",
                    self.cfg.volume
                ));
                if !reporter.confirm(
                    &format!("Delete and re-download the {kind} snapshot?"),
                    false,
                    assume_yes,
                ) {
                    reporter.warn("Cancelled; nothing was deleted.");
                    return Ok(());
                }
                let _ = self
                    .docker
                    .text_or_none(&["stop", "-t", "120", &self.cfg.container]);
                let args = reset_args(&self.cfg, image, kind)?;
                self.docker.text(&as_args(&args))?;
                let _ = self.docker.text_or_none(&["start", &self.cfg.container]);
                self.save(false, |installation| {
                    installation.attention = Some(format!("reset {kind}"));
                })?;
                Ok(())
            }
            Action::FreeDisk => {
                reporter.warn("Free space before restarting; a reset would fail the same way.");
                reporter.info("docker system prune removes unused images, never your data volume.");
                Ok(())
            }
            Action::InstallDocker => {
                reporter.fail("Install Docker, then run `zovereign doctor` again.");
                Ok(())
            }
        }
    }

    fn run_existing_image(&self, image: &str) -> Result<()> {
        if !self.docker.image_present(image)? {
            bail!("Image {image} is not available locally. Run `zovereign install` or `zovereign update`.");
        }
        let digest = self.docker.image_digest(image)?.unwrap_or_default();
        let args = run_args(&self.cfg, image, &digest);
        self.docker.text(&as_args(&args))?;
        Ok(())
    }

    pub fn wait_ready(
        &self,
        timeout: Option<u64>,
        reporter: &mut dyn Reporter,
        interactive: bool,
    ) -> Result<Outcome> {
        let started = std::time::Instant::now();
        let mut seen_phase = String::new();
        loop {
            let Some(container) = self.container()? else {
                reporter.fail("The container disappeared.");
                return Ok(Outcome::Failed);
            };
            if !container.running {
                reporter.fail(&format!(
                    "The container exited (status {}).",
                    container.status
                ));
                let tail = self
                    .docker
                    .logs(&self.cfg.container, 40)
                    .unwrap_or_default();
                let lines: Vec<&str> = tail.lines().collect();
                for line in lines.iter().skip(lines.len().saturating_sub(12)) {
                    reporter.info(line);
                }
                return Ok(Outcome::Failed);
            }
            let image = self.image_for(&container);
            let probe = self.probe(&image)?;
            if let Some(progress) = &probe.status {
                if let Some(error) = progress.current_error(now()) {
                    reporter.fail(&format!("The bootstrap reported an error: {error}"));
                    return Ok(Outcome::Failed);
                }
                if interactive {
                    reporter.progress(&progress_line(progress));
                } else {
                    let phase = progress.phase.clone().unwrap_or_else(|| "starting".into());
                    if phase != seen_phase {
                        seen_phase = phase.clone();
                        reporter.info(&format!(
                            "{phase}: {}",
                            progress.message.clone().unwrap_or_default()
                        ));
                    }
                }
            }
            if container.health == "healthy" {
                reporter.ok("The stack is healthy and serving block data.");
                return Ok(Outcome::Ready);
            }
            if let Some(limit) = timeout {
                if started.elapsed().as_secs() >= limit {
                    reporter.warn(&format!(
                        "Still working after {}. It continues in the background.",
                        crate::format::duration(limit)
                    ));
                    reporter.info("Check progress with `zovereign status`.");
                    return Ok(Outcome::Running);
                }
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    }

    // ----------------------------------------------------------------- update

    pub fn update(
        &self,
        options: &UpdateOptions,
        reporter: &mut dyn Reporter,
        assume_yes: bool,
    ) -> Result<Outcome> {
        let Some(container) = self.container()? else {
            bail!("Zovereign is not installed yet. Run `zovereign install`.");
        };
        let current_image = self.image_for(&container);

        if options.rollback {
            let previous = self.installation().runtime.previous_image.clone();
            let Some(previous) = previous else {
                bail!("There is no previous image recorded to roll back to.");
            };
            if !reporter.confirm(&format!("Return to {previous}?"), true, assume_yes) {
                bail!("Cancelled. The current container is untouched.");
            }
            reporter.info("Rolling back; the data volume is preserved.");
            let _ = self.docker.text_or_none(&["rm", "-f", &self.cfg.container]);
            self.run_existing_image(&previous)?;
            let current = current_image.clone();
            self.save(false, |installation| {
                installation.runtime.image = previous.clone();
                installation.runtime.previous_image = Some(current.clone());
            })?;
            return self.wait_ready(options.timeout, reporter, false);
        }

        let old_digest = self.docker.image_digest(&current_image)?;
        let old_major = self
            .docker
            .image_env(&current_image)?
            .get("ZAKURA_DB_MAJOR")
            .cloned();
        reporter.field("current", &current_image);

        if !options.check && !options.local_image {
            reporter.info(&format!(
                "Checking the registry for a newer {}.",
                self.cfg.image
            ));
            self.docker.pull(&self.cfg.image)?;
        }
        if !self.docker.image_present(&self.cfg.image)? {
            bail!("Image {} is not available locally.", self.cfg.image);
        }
        let new_digest = self.docker.image_digest(&self.cfg.image)?;
        self.save(false, |installation| {
            installation.last_update_check = Some(now())
        })?;

        if old_digest.is_some() && old_digest == new_digest {
            let short: String = new_digest.unwrap_or_default().chars().take(19).collect();
            reporter.ok(&format!("Already up to date ({short})."));
            return Ok(Outcome::Ready);
        }
        if options.check {
            reporter.warn("A different image is available; run `zovereign update` to apply it.");
            return Ok(Outcome::DryRun);
        }

        let new_major = self
            .docker
            .image_env(&self.cfg.image)?
            .get("ZAKURA_DB_MAJOR")
            .cloned();
        let short: String = new_digest
            .clone()
            .unwrap_or_default()
            .chars()
            .take(19)
            .collect();
        reporter.line("");
        reporter.warn(&format!("update available: {short}"));

        let major_change = matches!((&old_major, &new_major), (Some(old), Some(new)) if old != new);
        if major_change {
            reporter.line("");
            reporter.fail(&format!(
                "This image changes the database major version ({} -> {}).",
                old_major.clone().unwrap_or_default(),
                new_major.clone().unwrap_or_default()
            ));
            reporter.info("An existing database cannot be opened by the new version, so updating");
            reporter.info("means a full restore: about 300 GB downloaded again.");
            if !reporter.confirm_typed(
                "This will re-download both snapshots.",
                "UPDATE",
                assume_yes,
            ) {
                bail!("Cancelled. The current container is untouched.");
            }
        } else if !reporter.confirm(
            "Update now? Your data volume is preserved.",
            true,
            assume_yes,
        ) {
            bail!("Cancelled. The current container is untouched.");
        }

        reporter.step(1, 2, "Replacing the container");
        let _ = self.docker.text_or_none(&["rm", "-f", &self.cfg.container]);
        self.run_existing_image(&self.cfg.image)?;
        reporter.ok("Container recreated on the same data volume");

        reporter.step(2, 2, "Waiting for the stack");
        let outcome = self.wait_ready(options.timeout, reporter, false)?;
        if outcome == Outcome::Failed && current_image != self.cfg.image {
            reporter.warn("The updated image did not become healthy. Rolling back.");
            let _ = self.docker.text_or_none(&["rm", "-f", &self.cfg.container]);
            if self.run_existing_image(&current_image).is_ok() {
                reporter.warn("Rolled back to the previous image; the data volume is untouched.");
            }
            return Ok(Outcome::Failed);
        }

        let image = self.cfg.image.clone();
        let image_id = self.docker.image_id(&image).ok().flatten();
        let health = if outcome == Outcome::Ready {
            "healthy"
        } else {
            "starting"
        };
        self.save(false, |installation| {
            installation.runtime.image = image.clone();
            installation.runtime.image_id = image_id.clone();
            installation.runtime.digest = new_digest.clone();
            installation.runtime.db_major = new_major.clone();
            installation.runtime.previous_image = Some(current_image.clone());
            installation.health = Some(health.into());
        })?;
        Ok(outcome)
    }

    // -------------------------------------------------------------- lifecycle

    pub fn simple(&self, action: &str) -> Result<()> {
        if self.container()?.is_none() {
            bail!("Zovereign is not installed. Run `zovereign install`.");
        }
        match action {
            "start" => self
                .docker
                .text(&["start", &self.cfg.container])
                .map(|_| ()),
            "stop" => self
                .docker
                .text(&["stop", "-t", "120", &self.cfg.container])
                .map(|_| ()),
            "restart" => self
                .docker
                .text(&["restart", "-t", "120", &self.cfg.container])
                .map(|_| ()),
            other => bail!("unknown lifecycle action {other}"),
        }
    }

    pub fn uninstall(
        &self,
        purge: bool,
        reporter: &mut dyn Reporter,
        assume_yes: bool,
    ) -> Result<()> {
        reporter.line(&format!(
            "This removes the container {}.",
            self.cfg.container
        ));
        if purge {
            reporter.fail(&format!(
                "--purge also deletes the volume {}: about 300 GB of restored data.",
                self.cfg.volume
            ));
        } else {
            reporter.ok(&format!(
                "The data volume {} is kept; reinstalling reuses it.",
                self.cfg.volume
            ));
        }
        if !reporter.confirm("Uninstall zovereign?", false, assume_yes) {
            bail!("Cancelled. Nothing was changed.");
        }
        let _ = self.docker.text_or_none(&["rm", "-f", &self.cfg.container]);
        reporter.ok("Container removed");
        if purge {
            if !reporter.confirm_typed(
                "Last chance: delete the data volume permanently.",
                &self.cfg.volume,
                assume_yes,
            ) {
                reporter.warn("Volume kept. Everything is still there.");
                return Ok(());
            }
            let _ = self
                .docker
                .text_or_none(&["volume", "rm", &self.cfg.volume]);
            reporter.ok(&format!("Volume {} deleted", self.cfg.volume));
        }
        let _ = crate::service::uninstall();
        Ok(())
    }

    /// One reconcile pass for the boot service. Never destructive: anything that
    /// needs a decision is recorded in `attention` for the next interactive run.
    pub fn reconcile_once(&self) -> Result<Option<String>> {
        if self.docker.engine().is_err() {
            return Ok(Some("docker unavailable".into()));
        }
        let Some(container) = self.container()? else {
            if self.docker.image_present(&self.cfg.image)? {
                self.run_existing_image(&self.cfg.image)?;
                return Ok(Some("container recreated".into()));
            }
            return Ok(Some("container missing and image unavailable".into()));
        };
        if !container.running {
            let _ = self.docker.text_or_none(&["start", &self.cfg.container]);
        }
        let image = self.image_for(&container);
        let probe = self.probe(&image)?;
        let logs = self
            .docker
            .logs(&self.cfg.container, 80)
            .unwrap_or_default();
        let findings = diagnose(
            Some(&container),
            container.managed(),
            &probe,
            &logs,
            container.image == self.cfg.image,
        );
        let attention = findings
            .iter()
            .find(|finding| finding.action != Action::None)
            .map(|finding| finding.title.clone());
        self.save(false, |installation| {
            installation.health = Some(container.health.clone());
            installation.attention = attention.clone();
        })?;
        Ok(attention)
    }
}

fn as_args(items: &[String]) -> Vec<&str> {
    items.iter().map(String::as_str).collect()
}

fn parse_size(text: &str) -> Option<u64> {
    let text = text.trim();
    let split = text.find(|c: char| !c.is_ascii_digit() && c != '.')?;
    let number: f64 = text[..split].parse().ok()?;
    let scale = match text[split..].trim().to_ascii_lowercase().as_str() {
        "b" => 1.0,
        "kb" => 1e3,
        "mb" => 1e6,
        "gb" => 1e9,
        "tb" => 1e12,
        "kib" => 1024.0,
        "mib" => 1024.0_f64.powi(2),
        "gib" => 1024.0_f64.powi(3),
        "tib" => 1024.0_f64.powi(4),
        _ => return None,
    };
    Some((number * scale) as u64)
}

fn port_free(port: u16) -> bool {
    TcpListener::bind(("127.0.0.1", port)).is_ok()
}

/// Storage policy, kept pure so the thresholds are testable.
pub fn check_storage(free_gb: f64, require_gb: u64, fresh: bool) -> (Level, String, String) {
    let free = crate::format::bytes((free_gb * 1024.0 * 1024.0 * 1024.0) as u64);
    if !fresh {
        if free_gb < 5.0 {
            return (
                Level::Fail,
                format!("only {free} free where Docker stores its data"),
                "Free space before continuing: the node needs room to flush its databases.".into(),
            );
        }
        return (
            Level::Ok,
            format!("{free} free"),
            "Existing data is reused; no download is required.".into(),
        );
    }
    if free_gb < require_gb as f64 {
        return (
            Level::Fail,
            format!("{free} free, need about {require_gb} GB for the first sync"),
            "Free up space, move Docker's disk image to a larger drive, or pass --min-free-gb."
                .into(),
        );
    }
    if free_gb < RECOMMENDED_FREE_GB as f64 {
        return (
            Level::Warn,
            format!(
                "{free} free; {RECOMMENDED_FREE_GB} GB is recommended while the archive and the restored database coexist"
            ),
            "The restore may run out of space near the end. 1 TB of SSD is the documented target.".into(),
        );
    }
    (
        Level::Ok,
        format!("{free} free"),
        "Enough room for the download and the extracted databases.".into(),
    )
}

/// The exact `docker run` arguments for the runtime container.
pub fn run_args(config: &Config, image: &str, digest: &str) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "run".into(),
        "-d".into(),
        "--name".into(),
        config.container.clone(),
        "--restart".into(),
        "unless-stopped".into(),
        "--stop-timeout".into(),
        "120".into(),
        "--log-driver".into(),
        "json-file".into(),
        "--log-opt".into(),
        "max-size=20m".into(),
        "--log-opt".into(),
        "max-file=3".into(),
        "--mount".into(),
        format!("type=volume,src={},dst=/data", config.volume),
        "-p".into(),
        format!("0.0.0.0:{}:8233", config.p2p_port),
        "-p".into(),
        format!("127.0.0.1:{}:9067", config.grpc_port),
        "-e".into(),
        format!("DOWNLOAD_WORKERS={}", config.download_workers),
        "-e".into(),
        format!("DOWNLOAD_CHUNK_MIB={}", config.download_chunk_mib),
        "-e".into(),
        format!("DISK_RESERVE_GIB={}", config.disk_reserve_gib),
        "--label".into(),
        format!("{LABEL}=1"),
        "--label".into(),
        format!("dev.zovereign.version={}", env!("CARGO_PKG_VERSION")),
    ];
    for (key, value) in [
        ("ZAKURA_SNAPSHOT_MANIFEST", &config.zakura_manifest),
        (
            "LIGHTWALLETD_SNAPSHOT_MANIFEST",
            &config.lightwalletd_manifest,
        ),
    ] {
        if let Some(value) = value {
            args.push("-e".into());
            args.push(format!("{key}={value}"));
        }
    }
    if !digest.is_empty() {
        args.push("--label".into());
        args.push(format!("dev.zovereign.image-digest={digest}"));
    }
    args.push(image.to_string());
    args
}

/// Delete exactly one component inside the volume. Never the volume itself.
pub fn reset_args(config: &Config, image: &str, kind: &str) -> Result<Vec<String>> {
    if kind != "zakura" && kind != "lightwalletd" {
        bail!("refusing to reset an unknown component: {kind}");
    }
    Ok(vec![
        "run".into(),
        "--rm".into(),
        "--pull=never".into(),
        "--entrypoint".into(),
        "sh".into(),
        "--mount".into(),
        format!("type=volume,src={},dst=/data", config.volume),
        image.to_string(),
        "-c".into(),
        format!("rm -rf /data/{kind} && echo removed"),
    ])
}

/// Known failure signatures in the container log.
pub fn scan_logs(text: &str) -> Vec<(&'static str, &'static str, &'static str)> {
    let lowered = text.to_lowercase();
    const SIGNATURES: [(&str, &str, &str, &str); 7] = [
        (
            "checksum mismatch",
            "corrupt_archive",
            "A downloaded snapshot failed its SHA-256 check.",
            "The archive is discarded automatically; a restart re-downloads it.",
        ),
        (
            "refusing to replace it",
            "incomplete_database",
            "A database directory exists but is incomplete or unrecognised.",
            "Only that component needs to be downloaded again; the other is kept.",
        ),
        (
            "contains unrecognized data",
            "unexpected_data",
            "The data volume holds files this version does not recognise.",
            "Inspect before deleting; a component reset removes only that component.",
        ),
        (
            "insufficient free disk",
            "disk",
            "The data volume ran out of space.",
            "Free space first: a reset would fail the same way.",
        ),
        (
            "unexpected archive path",
            "unsafe_archive",
            "A snapshot archive contained an unsafe path and was rejected.",
            "Retry; if it repeats, the publisher's archive is at fault.",
        ),
        (
            "exited; stopping the other service",
            "child_crash",
            "One of the two services exited, so the stack stopped.",
            "Check the logs; a restart is the first safe step.",
        ),
        (
            "exited during startup",
            "startup_crash",
            "A service exited while the stack was starting.",
            "Restart first; if it repeats, check the logs and free space.",
        ),
    ];
    SIGNATURES
        .iter()
        .filter(|(needle, _, _, _)| lowered.contains(needle))
        .map(|(_, code, title, advice)| (*code, *title, *advice))
        .collect()
}

/// The decision table. Pure, so every branch is unit-testable.
pub fn diagnose(
    container: Option<&ContainerSummary>,
    managed: bool,
    probe: &Probe,
    logs: &str,
    image_matches: bool,
) -> Vec<Finding> {
    let Some(container) = container else {
        return vec![Finding::new(
            Level::Fail,
            Action::Recreate,
            "The zovereign container does not exist",
            "Docker has no container with the configured name.",
        )
        .advice("Recreate it from the existing data volume; no download is repeated.")];
    };
    if !managed {
        return vec![Finding::new(
            Level::Fail,
            Action::None,
            "A container with this name was not created by zovereign",
            "Refusing to modify a container this tool does not own.",
        )
        .advice("Rename or remove that container yourself, then retry.")];
    }

    let mut findings = Vec::new();
    for kind in ["zakura", "lightwalletd"] {
        let state = probe.component(kind);
        if state.incomplete() {
            findings.push(
                Finding::new(
                    Level::Fail,
                    if kind == "zakura" {
                        Action::ResetZakura
                    } else {
                        Action::ResetLightwalletd
                    },
                    format!("The {kind} database is incomplete or unreadable"),
                    format!(
                        "{}. The bootstrap marker claims a restore that is no longer intact.",
                        state.detail
                    ),
                )
                .advice(format!(
                    "Download the {kind} snapshot again. The other component is kept."
                )),
            );
        }
    }

    for (code, title, advice) in scan_logs(logs) {
        let (level, action) = match code {
            "disk" => (Level::Fail, Action::FreeDisk),
            "unexpected_data" | "unsafe_archive" => (Level::Fail, Action::None),
            _ => (Level::Warn, Action::Start),
        };
        findings.push(
            Finding::new(
                level,
                action,
                title,
                format!("Matched '{code}' in the container log."),
            )
            .advice(advice),
        );
    }

    if !container.running {
        let action = if container.restarts >= 5 {
            Action::Recreate
        } else {
            Action::Start
        };
        findings.push(
            Finding::new(
                Level::Fail,
                action,
                "The container is stopped",
                format!(
                    "Docker reports status '{}' with {} restart(s).",
                    container.status, container.restarts
                ),
            )
            .advice("Start it; if it exits again immediately, recreate the container."),
        );
    } else if container.health != "healthy" && container.restarts >= 3 && findings.is_empty() {
        findings.push(
            Finding::new(
                Level::Fail,
                Action::Recreate,
                "The container keeps restarting",
                format!(
                    "It is running again after {} restart(s) and health is '{}'.",
                    container.restarts, container.health
                ),
            )
            .advice("Recreate the container; the data volume is preserved."),
        );
    } else if container.health == "unhealthy" && findings.is_empty() {
        findings.push(
            Finding::new(
                Level::Fail,
                Action::Recreate,
                "The container is running but unhealthy",
                "Health checks are failing while the process stays up.",
            )
            .advice("Recreate the container; the data volume is preserved."),
        );
    }

    if !image_matches && container.running {
        findings.push(
            Finding::new(
                Level::Warn,
                Action::None,
                "The running container uses a different image than the one configured",
                "Run `zovereign update` to move to the configured image.",
            )
            .advice("Your data is unaffected by an image change."),
        );
    }

    if findings.is_empty() {
        findings.push(Finding::new(
            Level::Ok,
            Action::None,
            "Everything looks healthy",
            "Container, data layout, and logs show no problems.",
        ));
    }
    findings
}

fn progress_line(progress: &Progress) -> String {
    let mut text = format!(
        "{:<10}",
        progress.phase.clone().unwrap_or_else(|| "starting".into())
    );
    if let Some(fraction) = progress.fraction() {
        text.push_str(&format!(
            "{} {:3}%  {}/{}",
            crate::format::bar(fraction, 24),
            (fraction * 100.0) as u64,
            crate::format::bytes(progress.completed_bytes.unwrap_or(0)),
            crate::format::bytes(progress.total_bytes.unwrap_or(0)),
        ));
        if let Some(rate) = progress.bytes_per_second {
            text.push_str(&format!("  {}/s", crate::format::bytes(rate)));
        }
        if let Some(eta) = progress.eta_seconds {
            text.push_str(&format!("  ETA {}", crate::format::duration(eta)));
        }
    } else if let Some(message) = &progress.message {
        text.push_str(message);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Config {
        Config::default()
    }

    fn healthy_container() -> ContainerSummary {
        ContainerSummary {
            name: "zovereign".into(),
            running: true,
            status: "running".into(),
            health: "healthy".into(),
            image: Config::default().image,
            restarts: 0,
            started_at: None,
            labels: BTreeMap::from([(LABEL.to_string(), "1".to_string())]),
        }
    }

    fn probe_with(zakura: ComponentState, lightwalletd: ComponentState) -> Probe {
        Probe {
            status: None,
            components: BTreeMap::from([
                ("zakura".to_string(), zakura),
                ("lightwalletd".to_string(), lightwalletd),
            ]),
            free_bytes: None,
        }
    }

    fn restored() -> ComponentState {
        ComponentState {
            present: true,
            marker: true,
            valid: true,
            detail: "database present".into(),
        }
    }

    #[test]
    fn run_args_mount_a_volume_and_never_bind_mount() {
        let args = run_args(&config(), "img:latest", "sha256:abc");
        let joined = args.join(" ");
        assert!(joined.contains("type=volume,src=zovereign-data,dst=/data"));
        assert!(joined.contains("--restart unless-stopped"));
        assert!(joined.contains("--stop-timeout 120"));
        assert!(joined.contains("127.0.0.1:9067:9067"));
        assert!(joined.contains("dev.zovereign.managed=1"));
        assert!(!joined.contains(" -v "));
        assert!(!joined.contains("volume rm"));
        assert!(!args.iter().any(|arg| arg == "--rm"));
    }

    #[test]
    fn run_args_forward_a_custom_snapshot_catalog() {
        let mut config = config();
        config.zakura_manifest = Some("http://fixture.test/node.json".into());
        let joined = run_args(&config, "img:latest", "").join(" ");
        assert!(
            joined.contains("-e ZAKURA_SNAPSHOT_MANIFEST=http://fixture.test/node.json"),
            "{joined}"
        );
        assert!(!joined.contains("LIGHTWALLETD_SNAPSHOT_MANIFEST"));
    }

    #[test]
    fn reset_args_touch_one_component_inside_the_volume() {
        let args = reset_args(&config(), "img:latest", "zakura").unwrap();
        assert_eq!(args.last().unwrap(), "rm -rf /data/zakura && echo removed");
        assert!(args.iter().any(|arg| arg == "--pull=never"));
        assert!(!args.join(" ").contains("volume rm"));
        assert!(reset_args(&config(), "img:latest", "../escape").is_err());
    }

    #[test]
    fn storage_gate_fails_below_the_minimum() {
        assert_eq!(check_storage(100.0, 500, true).0, Level::Fail);
        assert_eq!(check_storage(600.0, 500, true).0, Level::Warn);
        assert_eq!(check_storage(2000.0, 500, true).0, Level::Ok);
        // With data already restored almost no free space is required.
        assert_eq!(check_storage(6.0, 500, false).0, Level::Ok);
        assert_eq!(check_storage(1.0, 500, false).0, Level::Fail);
    }

    #[test]
    fn log_signatures_map_to_safe_actions() {
        let findings = diagnose(
            Some(&healthy_container()),
            true,
            &probe_with(restored(), restored()),
            "ERROR: Snapshot checksum mismatch; discarded the corrupt archive",
            true,
        );
        assert!(findings
            .iter()
            .any(|finding| finding.action == Action::Start));
        let disk = diagnose(
            Some(&healthy_container()),
            true,
            &probe_with(restored(), restored()),
            "Insufficient free disk for the archive",
            true,
        );
        assert!(disk
            .iter()
            .any(|finding| finding.action == Action::FreeDisk));
    }

    #[test]
    fn incomplete_marker_selects_a_component_reset() {
        let broken = ComponentState {
            present: true,
            marker: true,
            valid: false,
            detail: "database missing".into(),
        };
        let findings = diagnose(
            Some(&healthy_container()),
            true,
            &probe_with(broken, restored()),
            "",
            true,
        );
        assert_eq!(findings[0].action, Action::ResetZakura);
    }

    #[test]
    fn unmanaged_containers_are_never_touched() {
        let mut container = healthy_container();
        container.labels.clear();
        let findings = diagnose(Some(&container), false, &Probe::default(), "", true);
        assert_eq!(findings[0].action, Action::None);
        assert!(findings[0].title.contains("not created by zovereign"));
    }

    #[test]
    fn a_missing_container_only_needs_recreation() {
        let findings = diagnose(None, true, &Probe::default(), "", true);
        assert_eq!(findings[0].action, Action::Recreate);
        assert_eq!(findings[0].level, Level::Fail);
    }

    #[test]
    fn healthy_deployments_produce_no_work() {
        let findings = diagnose(
            Some(&healthy_container()),
            true,
            &probe_with(restored(), restored()),
            "",
            true,
        );
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].level, Level::Ok);
        assert_eq!(findings[0].action, Action::None);
    }

    #[test]
    fn crash_loops_escalate_from_start_to_recreate() {
        let mut stopped = healthy_container();
        stopped.running = false;
        stopped.status = "exited".into();
        stopped.restarts = 1;
        assert_eq!(
            diagnose(
                Some(&stopped),
                true,
                &probe_with(restored(), restored()),
                "",
                true
            )[0]
            .action,
            Action::Start
        );
        stopped.restarts = 9;
        assert_eq!(
            diagnose(
                Some(&stopped),
                true,
                &probe_with(restored(), restored()),
                "",
                true
            )[0]
            .action,
            Action::Recreate
        );
    }

    #[test]
    fn a_crash_loop_is_not_reported_as_healthy() {
        let mut looping = healthy_container();
        looping.health = "starting".into();
        looping.restarts = 5;
        let findings = diagnose(
            Some(&looping),
            true,
            &probe_with(restored(), restored()),
            "",
            true,
        );
        assert_eq!(findings[0].level, Level::Fail);
        assert_eq!(findings[0].action, Action::Recreate);
        assert!(findings[0].title.contains("keeps restarting"));
    }

    #[test]
    fn a_startup_crash_in_the_log_is_a_finding() {
        let findings = diagnose(
            Some(&healthy_container()),
            true,
            &probe_with(restored(), restored()),
            "ERROR: Zakura exited during startup (101)",
            true,
        );
        assert!(findings
            .iter()
            .any(|finding| finding.title.contains("while the stack was starting")));
    }

    #[test]
    fn a_single_restart_is_not_a_failure() {
        let mut once = healthy_container();
        once.restarts = 1;
        let findings = diagnose(
            Some(&once),
            true,
            &probe_with(restored(), restored()),
            "",
            true,
        );
        assert_eq!(findings[0].level, Level::Ok);
    }

    #[test]
    fn disk_sizes_parse_both_docker_notations() {
        assert_eq!(parse_size("12.5GB"), Some(12_500_000_000));
        assert_eq!(parse_size("1.0GiB"), Some(1_073_741_824));
        assert_eq!(parse_size("956 B"), Some(956));
        assert_eq!(parse_size("nonsense"), None);
    }

    #[test]
    fn diagnose_does_not_add_a_generic_unhealthy_on_top_of_a_cause() {
        let mut unhealthy = healthy_container();
        unhealthy.health = "unhealthy".into();
        let findings = diagnose(
            Some(&unhealthy),
            true,
            &probe_with(restored(), restored()),
            "Insufficient free disk for the archive",
            true,
        );
        assert!(!findings
            .iter()
            .any(|finding| finding.title.contains("unhealthy")));
    }
}
