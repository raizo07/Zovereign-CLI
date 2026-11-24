//! Observations and decisions: checks, findings, and runtime progress.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Severity shared by checks and findings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Ok,
    Warn,
    Fail,
}

/// The smallest safe action that resolves a finding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    None,
    Start,
    Restart,
    Recreate,
    ResetZakura,
    ResetLightwalletd,
    FreeDisk,
    InstallDocker,
}

impl Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Action::None => "none",
            Action::Start => "start",
            Action::Restart => "restart",
            Action::Recreate => "recreate",
            Action::ResetZakura => "reset-zakura",
            Action::ResetLightwalletd => "reset-lightwalletd",
            Action::FreeDisk => "free-disk",
            Action::InstallDocker => "install-docker",
        }
    }

    /// Parse `--action`, accepting both the kebab-case and underscore spellings.
    pub fn parse(value: &str) -> Option<Action> {
        match value.replace('_', "-").as_str() {
            "auto" => Some(Action::None),
            "start" => Some(Action::Start),
            "restart" => Some(Action::Restart),
            "recreate" => Some(Action::Recreate),
            "reset-zakura" => Some(Action::ResetZakura),
            "reset-lightwalletd" => Some(Action::ResetLightwalletd),
            _ => None,
        }
    }

    /// Destructive actions need the component name in the confirmation.
    pub fn component(self) -> Option<&'static str> {
        match self {
            Action::ResetZakura => Some("zakura"),
            Action::ResetLightwalletd => Some("lightwalletd"),
            _ => None,
        }
    }
}

/// One capability check.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Check {
    pub name: String,
    pub level: Level,
    pub detail: String,
    pub hint: String,
}

impl Check {
    pub fn new(name: &str, level: Level, detail: impl Into<String>) -> Self {
        Self {
            name: name.to_string(),
            level,
            detail: detail.into(),
            hint: String::new(),
        }
    }

    pub fn ok(name: &str, detail: impl Into<String>) -> Self {
        Self::new(name, Level::Ok, detail)
    }

    pub fn warn(name: &str, detail: impl Into<String>) -> Self {
        Self::new(name, Level::Warn, detail)
    }

    pub fn fail(name: &str, detail: impl Into<String>) -> Self {
        Self::new(name, Level::Fail, detail)
    }

    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = hint.into();
        self
    }
}

/// One diagnostic finding.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Finding {
    pub level: Level,
    pub action: Action,
    pub title: String,
    pub detail: String,
    pub advice: String,
}

impl Finding {
    pub fn new(
        level: Level,
        action: Action,
        title: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            level,
            action,
            title: title.into(),
            detail: detail.into(),
            advice: String::new(),
        }
    }

    pub fn advice(mut self, advice: impl Into<String>) -> Self {
        self.advice = advice.into();
        self
    }
}

/// One restored component, as found on the data volume.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ComponentState {
    pub present: bool,
    pub marker: bool,
    pub valid: bool,
    pub detail: String,
}

impl ComponentState {
    /// A marker without an intact database is exactly the case a repair may fix.
    pub fn incomplete(&self) -> bool {
        self.marker && !self.valid
    }
}

/// Fields written by the image's `stack.py`. Both the current schema
/// (`completed_bytes`, `service`, `compact_block_height`) and the earlier one
/// (`done_bytes`, `kind`) are accepted so the CLI works with either image.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Progress {
    pub schema_version: Option<u32>,
    pub phase: Option<String>,
    #[serde(alias = "kind")]
    pub service: Option<String>,
    #[serde(alias = "done_bytes")]
    pub completed_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub bytes_per_second: Option<u64>,
    pub eta_seconds: Option<u64>,
    pub message: Option<String>,
    pub compact_block_height: Option<u64>,
    #[serde(alias = "height")]
    pub node_height: Option<u64>,
    pub estimated_height: Option<u64>,
    pub updated_at: Option<u64>,
}

impl Progress {
    /// Fraction complete, when the image reports a total.
    pub fn fraction(&self) -> Option<f64> {
        let total = self.total_bytes?;
        let done = self.completed_bytes?;
        if total == 0 {
            return None;
        }
        Some((done as f64 / total as f64).clamp(0.0, 1.0))
    }

    /// Seconds since the image last updated this document.
    pub fn age(&self, now: u64) -> u64 {
        now.saturating_sub(self.updated_at.unwrap_or(0))
    }

    /// A reported error that is still current.
    pub fn current_error(&self, now: u64) -> Option<&str> {
        match self.phase.as_deref() {
            Some("error") if self.age(now) < 300 => {
                self.message.as_deref().or(Some("unknown error"))
            }
            _ => None,
        }
    }
}

/// Everything one inspection of the data volume returns.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Probe {
    pub status: Option<Progress>,
    pub components: BTreeMap<String, ComponentState>,
    pub free_bytes: Option<u64>,
}

impl Probe {
    pub fn component(&self, kind: &str) -> ComponentState {
        self.components.get(kind).cloned().unwrap_or_default()
    }

    pub fn incomplete(&self, kind: &str) -> bool {
        self.component(kind).incomplete()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_accepts_both_image_schemas() {
        let current: Progress = serde_json::from_str(
            r#"{"schema_version":1,"phase":"downloading","service":"zakura",
                "completed_bytes":10,"total_bytes":40,"compact_block_height":120}"#,
        )
        .unwrap();
        assert_eq!(current.service.as_deref(), Some("zakura"));
        assert_eq!(current.fraction(), Some(0.25));

        let legacy: Progress = serde_json::from_str(
            r#"{"phase":"download","kind":"zakura","done_bytes":5,"total_bytes":10,
                "bytes_per_second":2048,"eta_seconds":3}"#,
        )
        .unwrap();
        assert_eq!(legacy.service.as_deref(), Some("zakura"));
        assert_eq!(legacy.completed_bytes, Some(5));
        assert_eq!(legacy.fraction(), Some(0.5));
    }

    #[test]
    fn only_recent_errors_count() {
        let stale: Progress =
            serde_json::from_str(r#"{"phase":"error","message":"boom","updated_at":0}"#).unwrap();
        assert!(stale.current_error(10000).is_none());
        let fresh: Progress =
            serde_json::from_str(r#"{"phase":"error","message":"boom","updated_at":9999}"#)
                .unwrap();
        assert_eq!(fresh.current_error(10000), Some("boom"));
    }

    #[test]
    fn a_marker_without_a_database_is_incomplete() {
        let state = ComponentState {
            present: true,
            marker: true,
            valid: false,
            detail: "database missing".into(),
        };
        assert!(state.incomplete());
        assert!(!ComponentState {
            marker: false,
            ..state
        }
        .incomplete());
    }

    #[test]
    fn actions_round_trip_through_strings() {
        for action in [
            Action::Start,
            Action::Recreate,
            Action::ResetZakura,
            Action::ResetLightwalletd,
        ] {
            assert_eq!(Action::parse(action.as_str()), Some(action));
        }
        assert_eq!(Action::parse("reset_zakura"), Some(Action::ResetZakura));
        assert_eq!(Action::parse("auto"), Some(Action::None));
        assert_eq!(Action::parse("nonsense"), None);
    }
}
