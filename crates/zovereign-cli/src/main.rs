//! The `zovereign` command: argument parsing and presentation.

mod self_update;
mod ui;

use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::process::ExitCode;
use zovereign_core::report::render_checks;
use zovereign_core::service;
use zovereign_core::{
    Action, InstallOptions, Manager, Outcome, Paths, RepairOptions, Reporter, UpdateOptions,
};

use ui::{render_status, Console};

const EXIT_ERROR: u8 = 1;
const EXIT_PREFLIGHT: u8 = 3;
const EXIT_ATTENTION: u8 = 4;

#[derive(Parser)]
#[command(
    name = "zovereign",
    version = option_env!("ZOVEREIGN_RELEASE_VERSION").unwrap_or(env!("CARGO_PKG_VERSION")),
    about = "Install and manage your own self-sovereign Zcash infrastructure",
    disable_help_subcommand = true
)]
struct Cli {
    /// Machine-readable output
    #[arg(long, global = true)]
    json: bool,
    /// Assume yes; never prompt
    #[arg(long, short = 'y', global = true)]
    yes: bool,
    /// Disable colours
    #[arg(long, global = true)]
    no_color: bool,
    /// State directory (default ~/.config/zovereign)
    #[arg(long, global = true, value_name = "DIR")]
    config_dir: Option<PathBuf>,
    /// Override the image for this run
    #[arg(long, global = true)]
    image: Option<String>,
    /// Named Docker context to operate against
    #[arg(long, global = true)]
    context: Option<String>,
    /// Alias for the update command
    #[arg(long, global = true)]
    update: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Check that this machine can run zovereign
    Check {
        #[arg(long)]
        min_free_gb: Option<u64>,
    },
    /// Create the volume and container, then follow the first bootstrap
    Install {
        /// Run every check and stop before changing anything
        #[arg(long)]
        dry_run: bool,
        /// Use an image already present on the engine; never pull
        #[arg(long)]
        local_image: bool,
        /// Build the image from the current checkout
        #[arg(long)]
        build: bool,
        #[arg(long)]
        min_free_gb: Option<u64>,
        #[arg(long, value_name = "SECONDS")]
        timeout: Option<u64>,
    },
    /// Take ownership of a container installed by hand, without changing it
    Adopt {
        #[arg(long, default_value = "zovereign")]
        container: String,
    },
    /// Show health and bootstrap progress
    Status {
        #[arg(long)]
        watch: bool,
    },
    /// Diagnose without changing anything
    Doctor {
        #[arg(long)]
        min_free_gb: Option<u64>,
    },
    /// Apply the smallest safe fix
    Repair {
        /// auto, start, restart, recreate, reset-zakura, reset-lightwalletd
        #[arg(long, value_name = "ACTION")]
        action: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long, value_name = "SECONDS")]
        timeout: Option<u64>,
    },
    /// Update the CLI and the runtime, check for updates, or roll back
    Update {
        /// Report available CLI and runtime updates without changing anything
        #[arg(long, visible_alias = "search")]
        check: bool,
        /// Return the runtime to the previous image
        #[arg(long)]
        rollback: bool,
        /// Use an image already present on the engine; never pull
        #[arg(long)]
        local_image: bool,
        /// Update only the CLI binary
        #[arg(long, conflicts_with_all = ["rollback", "local_image", "runtime_only"])]
        cli_only: bool,
        /// Update only the runtime image
        #[arg(long, conflicts_with_all = ["cli_only", "rollback"])]
        runtime_only: bool,
        #[arg(long, value_name = "SECONDS")]
        timeout: Option<u64>,
    },
    /// Start the stack
    Start,
    /// Stop the stack, keeping the databases
    Stop,
    /// Restart the stack
    Restart,
    /// Show container logs
    Logs {
        #[arg(short = 'f', long)]
        follow: bool,
        #[arg(long, default_value_t = 100)]
        tail: u32,
    },
    /// Install the boot service that keeps the stack running
    Service {
        #[command(subcommand)]
        action: ServiceAction,
    },
    /// Reconcile loop used by the boot service
    Agent {
        /// Run one pass and exit
        #[arg(long)]
        once: bool,
    },
    /// Remove the container, keeping the data volume unless --purge
    Uninstall {
        /// Also delete the data volume
        #[arg(long)]
        purge: bool,
    },
    /// Print the version
    Version,
}

#[derive(Subcommand)]
enum ServiceAction {
    Install,
    Uninstall,
    Status,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let mut console = Console::new(cli.no_color, cli.json);
    match run(&cli, &mut console) {
        Ok(code) => code,
        Err(error) => {
            console.line("");
            console.fail(&format!("{error:#}"));
            ExitCode::from(EXIT_ERROR)
        }
    }
}

fn run(cli: &Cli, console: &mut Console) -> Result<ExitCode> {
    let paths = Paths::resolve(cli.config_dir.clone())?;
    let mut manager = Manager::load(paths, cli.image.clone(), cli.context.clone())?;

    if cli.command.is_none() && cli.update {
        return update_flow(
            &manager,
            console,
            cli,
            UpdateOptions::default(),
            UpdateScope::Stack,
        );
    }

    match &cli.command {
        None => {
            if manager.container()?.is_some() {
                let code = status_flow(&manager, console, cli.json, false)?;
                if !cli.json {
                    console.line("");
                    console.info("`zovereign --update` checks for a newer image.");
                    console.info("`zovereign service install` survives a reboot.");
                }
                return Ok(code);
            }
            install_flow(&mut manager, console, cli, InstallOptions::default())
        }
        Some(Command::Check { min_free_gb }) => {
            apply_min_free(&mut manager, *min_free_gb);
            check_flow(&manager, console, cli.json)
        }
        Some(Command::Install {
            dry_run,
            local_image,
            build,
            min_free_gb,
            timeout,
        }) => {
            apply_min_free(&mut manager, *min_free_gb);
            let options = InstallOptions {
                dry_run: *dry_run,
                local_image: *local_image,
                build: *build,
                min_free_gb: *min_free_gb,
                timeout: *timeout,
            };
            install_flow(&mut manager, console, cli, options)
        }
        Some(Command::Adopt { container }) => {
            manager.adopt(container, console)?;
            Ok(ExitCode::from(0))
        }
        Some(Command::Status { watch }) => status_flow(&manager, console, cli.json, *watch),
        Some(Command::Doctor { min_free_gb }) => {
            apply_min_free(&mut manager, *min_free_gb);
            doctor_flow(&manager, console, cli.json)
        }
        Some(Command::Repair {
            action,
            dry_run,
            timeout,
        }) => {
            assert_engine(&manager)?;
            if !dry_run {
                require_confirmation(console, cli.yes, "repair the deployment")?;
            }
            let parsed = match action.as_deref() {
                None => None,
                Some(value) => Some(Action::parse(value).ok_or_else(|| {
                    anyhow::anyhow!(
                        "unknown --action {value}; use auto, start, restart, recreate, \
                         reset-zakura or reset-lightwalletd"
                    )
                })?),
            };
            let options = RepairOptions {
                action: parsed,
                dry_run: *dry_run,
                timeout: *timeout,
            };
            let outcome = manager.repair(&options, console, cli.yes)?;
            Ok(outcome_code(outcome, console))
        }
        Some(Command::Update {
            check,
            rollback,
            local_image,
            cli_only,
            runtime_only,
            timeout,
        }) => {
            let options = UpdateOptions {
                check: *check,
                rollback: *rollback,
                local_image: *local_image,
                timeout: *timeout,
            };
            update_flow(
                &manager,
                console,
                cli,
                options,
                UpdateScope::resolve(
                    *cli_only,
                    *runtime_only,
                    *rollback,
                    *local_image,
                    cli.image.is_some(),
                ),
            )
        }
        Some(Command::Start) => lifecycle(
            &manager,
            console,
            "start",
            "Started. It reuses the restored databases.",
        ),
        Some(Command::Stop) => lifecycle(
            &manager,
            console,
            "stop",
            "Stopped. The databases stay on disk and resume instantly.",
        ),
        Some(Command::Restart) => lifecycle(&manager, console, "restart", "Restarted."),
        Some(Command::Logs { follow, tail }) => {
            if *follow {
                manager.docker.logs_follow(&manager.cfg.container)?;
            } else {
                let text = manager.docker.logs(&manager.cfg.container, *tail)?;
                console.line(text.trim_end());
            }
            Ok(ExitCode::from(0))
        }
        Some(Command::Service { action }) => service_flow(console, action),
        Some(Command::Agent { once }) => agent_flow(&manager, console, *once),
        Some(Command::Uninstall { purge }) => {
            assert_engine(&manager)?;
            require_confirmation(console, cli.yes, "uninstall")?;
            manager.uninstall(*purge, console, cli.yes)?;
            Ok(ExitCode::from(0))
        }
        Some(Command::Version) => {
            console.line(&format!("zovereign {}", env!("CARGO_PKG_VERSION")));
            Ok(ExitCode::from(0))
        }
    }
}

fn apply_min_free(manager: &mut Manager, value: Option<u64>) {
    if let Some(value) = value {
        manager.cfg.min_free_gb = value;
    }
}

fn require_confirmation(console: &Console, yes: bool, what: &str) -> Result<()> {
    if !yes && !console.is_tty() {
        bail!(
            "Refusing to {what} without confirmation in a non-interactive shell. \
             Re-run with --yes, or run interactively."
        );
    }
    Ok(())
}

/// Refuse to mutate a machine that is not the one recorded at install time.
fn assert_engine(manager: &Manager) -> Result<()> {
    let Some(recorded) = manager.installation().engine_id else {
        return Ok(());
    };
    let Ok(current) = manager.engine_id() else {
        return Ok(());
    };
    if current != recorded {
        bail!(
            "The Docker engine identity changed (recorded {recorded}, now {current}). \
             Refusing to modify a possibly different machine. Remove {} to override.",
            manager.paths.installation_file().display()
        );
    }
    Ok(())
}

fn outcome_code(outcome: Outcome, console: &mut Console) -> ExitCode {
    match outcome {
        Outcome::Ready => ExitCode::from(0),
        Outcome::Running => {
            console.line("");
            console.warn(
                "The bootstrap is still running; the container keeps working without this window.",
            );
            console.info("`zovereign status` shows progress, `zovereign logs -f` shows detail.");
            ExitCode::from(0)
        }
        Outcome::DryRun => {
            console.line("");
            console.ok("Dry run complete. Nothing was changed.");
            ExitCode::from(0)
        }
        Outcome::Failed => ExitCode::from(EXIT_ERROR),
    }
}

fn install_flow(
    manager: &mut Manager,
    console: &mut Console,
    cli: &Cli,
    options: InstallOptions,
) -> Result<ExitCode> {
    if !options.dry_run {
        require_confirmation(console, cli.yes, "install")?;
    }
    if let Some(value) = options.min_free_gb {
        manager.cfg.min_free_gb = value;
    }
    console.banner();
    console.line("");
    console.info(&format!(
        "Data volume: {} (reused on every later run)",
        manager.cfg.volume
    ));
    let outcome = manager.install(&options, console, cli.yes)?;
    if outcome == Outcome::Ready {
        console.step(5, 5, "Ready");
        console.field(
            "gRPC",
            &format!(
                "127.0.0.1:{} (plaintext; wallets use a custom server)",
                manager.cfg.grpc_port
            ),
        );
        console.field("peers", &format!("0.0.0.0:{}", manager.cfg.p2p_port));
        console.field(
            "data",
            &format!("volume {} (kept across restarts)", manager.cfg.volume),
        );
        console.line("");
        console
            .info("Next: `zovereign status`, `zovereign logs -f`, or `zovereign service install`.");
        console.info("`zovereign service install` starts the stack again after a reboot.");
    }
    Ok(outcome_code(outcome, console))
}

fn check_flow(manager: &Manager, console: &mut Console, json: bool) -> Result<ExitCode> {
    let fresh = manager.container()?.is_none();
    let checks = manager.preflight(fresh)?;
    let ready = !checks
        .iter()
        .any(|check| check.level == zovereign_core::Level::Fail);
    if json {
        let body = serde_json::json!({ "ready": ready, "checks": checks });
        println!("{}", serde_json::to_string_pretty(&body)?);
    } else {
        console.line("");
        render_checks(console, &checks);
        console.line("");
        if ready {
            console.ok("This machine can run zovereign.");
        } else {
            console.fail("This machine is not ready.");
        }
    }
    Ok(if ready {
        ExitCode::from(0)
    } else {
        ExitCode::from(EXIT_PREFLIGHT)
    })
}

fn status_flow(
    manager: &Manager,
    console: &mut Console,
    json: bool,
    watch: bool,
) -> Result<ExitCode> {
    loop {
        let report = manager.status()?;
        if json {
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else if !report.installed {
            console.line("");
            console.warn("Zovereign is not installed yet.");
            console.info("Run `zovereign install` to check this machine and set it up.");
            return Ok(ExitCode::from(EXIT_ERROR));
        } else {
            if watch && console.is_tty() {
                print!("\x1b[2J\x1b[H");
            }
            render_status(&report, console);
        }
        if !watch {
            return Ok(ExitCode::from(0));
        }
        std::thread::sleep(std::time::Duration::from_secs(5));
    }
}

fn doctor_flow(manager: &Manager, console: &mut Console, json: bool) -> Result<ExitCode> {
    let report = manager.doctor()?;
    let blocked = report
        .checks
        .iter()
        .any(|check| check.level == zovereign_core::Level::Fail);
    let attention = report.findings.iter().any(|finding| {
        finding.level != zovereign_core::Level::Ok || finding.action != zovereign_core::Action::None
    });

    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        console.line("");
        console.line(&format!("  {}", console.bold("Doctor")));
        render_checks(console, &report.checks);
        console.line("");
        if report.findings.is_empty() {
            console.warn("Zovereign is not installed on this machine.");
            console.info("`zovereign install` runs these checks again and sets everything up.");
        }
        for finding in &report.findings {
            match finding.level {
                zovereign_core::Level::Ok => console.ok(&finding.title),
                zovereign_core::Level::Warn => console.warn(&finding.title),
                zovereign_core::Level::Fail => console.fail(&finding.title),
            }
            if !finding.detail.is_empty() {
                console.info(&finding.detail);
            }
            if !finding.advice.is_empty() {
                console.info(&format!("\u{2192} {}", finding.advice));
            }
        }
        console.line("");
        if attention {
            console.info("Run `zovereign repair` to apply the smallest safe fix.");
        } else if !blocked {
            console.ok("No problems found.");
        }
    }
    Ok(if attention {
        ExitCode::from(EXIT_ATTENTION)
    } else if blocked {
        ExitCode::from(EXIT_PREFLIGHT)
    } else {
        ExitCode::from(0)
    })
}

/// Which parts of the installation an update covers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum UpdateScope {
    /// The CLI first, then the runtime with the updated CLI.
    Stack,
    Cli,
    Runtime,
}

impl UpdateScope {
    fn resolve(
        cli_only: bool,
        runtime_only: bool,
        rollback: bool,
        local_image: bool,
        image_given: bool,
    ) -> Self {
        if rollback {
            return Self::Runtime;
        }
        if cli_only {
            return Self::Cli;
        }
        if runtime_only || local_image || image_given {
            return Self::Runtime;
        }
        Self::Stack
    }
}

fn update_flow(
    manager: &Manager,
    console: &mut Console,
    cli: &Cli,
    options: UpdateOptions,
    scope: UpdateScope,
) -> Result<ExitCode> {
    if !options.check {
        require_confirmation(console, cli.yes, "update")?;
    }
    assert_engine(manager)?;

    if options.check {
        return check_updates(manager, console, cli, scope);
    }

    if scope != UpdateScope::Runtime {
        let check = self_update::check();
        if let Some(tag) = check.available().map(str::to_string) {
            console.line("");
            console.warn(&format!(
                "CLI update available: {} -> {tag}",
                check.current.clone().unwrap_or_default()
            ));
            if console.confirm("Update the CLI now?", true, cli.yes) {
                self_update::apply(&tag, None)?;
                console.ok(&format!("CLI updated to {tag}"));
                if scope == UpdateScope::Stack {
                    console.info("Continuing with the updated CLI ...");
                    return reexec_runtime_update(manager, cli, options.timeout);
                }
                return Ok(ExitCode::from(0));
            }
            if scope == UpdateScope::Cli {
                return Ok(ExitCode::from(0));
            }
        } else {
            console.line("");
            console.info(&format!("CLI {}", check.state()));
            if scope == UpdateScope::Cli {
                return Ok(ExitCode::from(0));
            }
        }
    }

    console.line("");
    let outcome = manager.update(&options, console, cli.yes)?;
    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "scope": "runtime",
                "outcome": match outcome {
                    Outcome::Ready => "ready",
                    Outcome::Running => "running",
                    Outcome::Failed => "failed",
                    Outcome::DryRun => "dry-run",
                },
            }))?
        );
    }
    if outcome == Outcome::Ready && !options.rollback {
        console.line("");
        console.info("Your databases were reused; nothing was re-downloaded.");
    }
    Ok(outcome_code(outcome, console))
}

/// Report CLI and runtime updates without downloading either one.
fn check_updates(
    manager: &Manager,
    console: &mut Console,
    cli: &Cli,
    scope: UpdateScope,
) -> Result<ExitCode> {
    let cli_check = if scope == UpdateScope::Runtime {
        None
    } else {
        Some(self_update::check())
    };
    let runtime = if scope == UpdateScope::Cli {
        None
    } else {
        manager.check_runtime().ok()
    };

    let cli_available = cli_check
        .as_ref()
        .and_then(|check| check.available())
        .is_some();
    let runtime_available = runtime
        .as_ref()
        .and_then(|check| check.available)
        .unwrap_or(false);

    if cli.json {
        let body = serde_json::json!({
            "available": cli_available || runtime_available,
            "cli": cli_check.as_ref().map(|check| check.fields()),
            "runtime": runtime,
        });
        println!("{}", serde_json::to_string_pretty(&body)?);
        return Ok(ExitCode::from(0));
    }

    console.line("");
    if let Some(check) = &cli_check {
        console.field("cli", &check.state());
    }
    if let Some(runtime) = &runtime {
        let state = match runtime.available {
            Some(true) => "update available".to_string(),
            Some(false) => "up to date".to_string(),
            None => "cannot compare".to_string(),
        };
        console.field("runtime", &format!("{state} ({})", runtime.detail));
        if let Some(remote) = &runtime.remote_digest {
            console.field("registry", &remote.chars().take(19).collect::<String>());
        }
    }
    console.line("");
    if cli_available || runtime_available {
        console.info("Run `zovereign update` to apply.");
    } else {
        console.ok("Everything is up to date.");
    }
    Ok(ExitCode::from(0))
}

/// Hand the runtime half to the freshly installed binary.
fn reexec_runtime_update(manager: &Manager, cli: &Cli, timeout: Option<u64>) -> Result<ExitCode> {
    let executable = std::env::current_exe()?;
    let mut command = std::process::Command::new(executable);
    command
        .arg("update")
        .arg("--runtime-only")
        .arg("--config-dir")
        .arg(&manager.paths.dir);
    if cli.yes {
        command.arg("--yes");
    }
    if let Some(context) = &cli.context {
        command.arg("--context").arg(context);
    }
    if let Some(image) = &cli.image {
        command.arg("--image").arg(image);
    }
    if let Some(timeout) = timeout {
        command.arg("--timeout").arg(timeout.to_string());
    }
    let status = command.status()?;
    Ok(ExitCode::from(
        status.code().unwrap_or(1).clamp(0, 255) as u8
    ))
}

fn lifecycle(
    manager: &Manager,
    console: &mut Console,
    action: &str,
    message: &str,
) -> Result<ExitCode> {
    assert_engine(manager)?;
    manager.simple(action)?;
    console.ok(message);
    Ok(ExitCode::from(0))
}

fn service_flow(console: &mut Console, action: &ServiceAction) -> Result<ExitCode> {
    match action {
        ServiceAction::Install => {
            let executable = std::env::current_exe()?;
            let path = service::install(&executable)?;
            console.ok("Boot service installed and started");
            console.field("unit", &path.display().to_string());
            console.field("command", &format!("{} agent", executable.display()));
            console.line("");
            console.info("On Linux, run `loginctl enable-linger $USER` so it also runs while you are logged out.");
        }
        ServiceAction::Uninstall => match service::uninstall()? {
            Some(path) => {
                console.ok(&format!("Removed {}", path.display()));
                console.info("The container and its data are untouched.");
            }
            None => console.warn("No boot service was installed."),
        },
        ServiceAction::Status => {
            if service::enabled() {
                console.ok("Boot service is installed and enabled.");
            } else {
                console.warn("No boot service installed.");
                console.info("`zovereign service install` keeps the stack running after a reboot.");
            }
        }
    }
    Ok(ExitCode::from(0))
}

fn agent_flow(manager: &Manager, console: &mut Console, once: bool) -> Result<ExitCode> {
    if once {
        match manager.reconcile_once()? {
            Some(message) => console.ok(&message),
            None => console.ok("Everything looks healthy"),
        }
        return Ok(ExitCode::from(0));
    }
    manager
        .paths
        .append_log(&format!("[agent] started (pid {})", std::process::id()));
    loop {
        match manager.reconcile_once() {
            Ok(Some(message)) => manager.paths.append_log(&format!("[agent] {message}")),
            Ok(None) => {}
            Err(error) => manager
                .paths
                .append_log(&format!("[agent] error: {error:#}")),
        }
        std::thread::sleep(std::time::Duration::from_secs(30));
    }
}
