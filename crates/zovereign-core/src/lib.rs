//! Host-side control plane for the Zovereign container.
//!
//! `zovereign-core` owns configuration, the Docker transport and every
//! lifecycle decision. It performs no terminal input or output, so a desktop
//! application can drive the same library.

pub mod config;
pub mod docker;
pub mod format;
pub mod manager;
pub mod model;
pub mod probe;
pub mod report;
pub mod service;

pub use config::{Config, Installation, Paths, Runtime};
pub use docker::Docker;
pub use manager::{
    diagnose, reset_args, run_args, InstallOptions, Manager, Outcome, RepairOptions, RuntimeCheck,
    StatusReport, UpdateOptions,
};
pub use model::{Action, Check, ComponentState, Finding, Level, Probe, Progress};
pub use report::{Reporter, Silent};
