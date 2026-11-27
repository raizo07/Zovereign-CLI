//! Docker command transport: one place that knows how to talk to the engine.

use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::process::{Command, Output};

/// Runs the `docker` CLI, optionally against a named context.
#[derive(Clone, Debug, Default)]
pub struct Docker {
    context: Option<String>,
}

impl Docker {
    pub fn new(context: Option<String>) -> Self {
        Self { context }
    }

    /// The argv prefix, so tests can assert exactly what is executed.
    pub fn prefix(&self) -> Vec<String> {
        match &self.context {
            Some(context) => vec!["--context".into(), context.clone()],
            None => Vec::new(),
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new("docker");
        if let Some(context) = &self.context {
            command.arg("--context").arg(context);
        }
        command.args(args);
        command
    }

    pub fn output(&self, args: &[&str]) -> Result<Output> {
        self.command(args).output().map_err(|error| {
            if error.kind() == ErrorKind::NotFound {
                anyhow::anyhow!(
                    "Docker is not installed. Install Docker Desktop or Docker Engine, then retry."
                )
            } else {
                anyhow::Error::new(error)
            }
        })
    }

    /// Run and require success, returning trimmed stdout.
    pub fn text(&self, args: &[&str]) -> Result<String> {
        let output = self.output(args)?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let line = stderr.lines().next_back().unwrap_or("").trim().to_string();
            bail!(
                "{}",
                if line.is_empty() {
                    format!("docker {} failed", args.first().copied().unwrap_or(""))
                } else {
                    line
                }
            );
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    /// Run, tolerating a non-zero exit; `None` means "the engine said no".
    pub fn text_or_none(&self, args: &[&str]) -> Option<String> {
        let output = self.output(args).ok()?;
        if !output.status.success() {
            return None;
        }
        Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    pub fn json(&self, args: &[&str]) -> Result<Value> {
        let text = self.text(args)?;
        serde_json::from_str(&text)
            .with_context(|| format!("unexpected JSON from `docker {}`", args.join(" ")))
    }

    pub fn json_or_none(&self, args: &[&str]) -> Option<Value> {
        let text = self.text_or_none(args)?;
        serde_json::from_str(&text).ok()
    }

    /// `docker info`, the single source for engine identity and resources.
    pub fn engine(&self) -> Result<Value> {
        self.json(&["info", "--format", "{{json .}}"])
    }

    pub fn engine_id(&self) -> Result<String> {
        self.text(&["info", "--format", "{{.ID}}"])
    }

    pub fn version(&self) -> Result<String> {
        self.text(&["version", "--format", "{{.Server.Version}}"])
    }

    pub fn container(&self, name: &str) -> Result<Option<Value>> {
        let output = self.output(&["container", "inspect", name])?;
        if !output.status.success() {
            return Ok(None);
        }
        let mut value: Value = serde_json::from_slice(&output.stdout)?;
        Ok(value.as_array_mut().and_then(|items| items.pop()))
    }

    pub fn image_present(&self, image: &str) -> Result<bool> {
        Ok(self
            .output(&["image", "inspect", image])
            .map(|output| output.status.success())
            .unwrap_or(false))
    }

    pub fn image_env(&self, image: &str) -> Result<BTreeMap<String, String>> {
        let Some(text) = self.text_or_none(&[
            "image",
            "inspect",
            "--format",
            "{{json .Config.Env}}",
            image,
        ]) else {
            return Ok(BTreeMap::new());
        };
        let values: Vec<String> = serde_json::from_str(&text).unwrap_or_default();
        Ok(values
            .into_iter()
            .filter_map(|entry| {
                entry
                    .split_once('=')
                    .map(|(key, value)| (key.to_string(), value.to_string()))
            })
            .collect())
    }

    /// Registry digest when the image was pulled, otherwise its local id.
    pub fn image_digest(&self, image: &str) -> Result<Option<String>> {
        if let Some(text) = self.text_or_none(&[
            "image",
            "inspect",
            "--format",
            "{{json .RepoDigests}}",
            image,
        ]) {
            if let Ok(digests) = serde_json::from_str::<Vec<String>>(&text) {
                if let Some(first) = digests.into_iter().next() {
                    return Ok(first.rsplit('@').next().map(str::to_string));
                }
            }
        }
        Ok(self
            .text_or_none(&["image", "inspect", "--format", "{{.Id}}", image])
            .filter(|id| !id.is_empty()))
    }

    /// The digest recorded when the image was pulled. `None` for local builds,
    /// which must never be compared with a registry digest.
    pub fn repo_digest(&self, image: &str) -> Option<String> {
        let text = self.text_or_none(&[
            "image",
            "inspect",
            "--format",
            "{{json .RepoDigests}}",
            image,
        ])?;
        let digests: Vec<String> = serde_json::from_str(&text).ok()?;
        digests
            .into_iter()
            .next()
            .and_then(|entry| entry.rsplit('@').next().map(str::to_string))
    }

    pub fn image_id(&self, image: &str) -> Result<Option<String>> {
        Ok(self
            .text_or_none(&["image", "inspect", "--format", "{{.Id}}", image])
            .filter(|id| !id.is_empty()))
    }

    pub fn pull(&self, image: &str) -> Result<()> {
        self.text(&["pull", image]).map(|_| ())
    }

    pub fn logs(&self, name: &str, tail: u32) -> Result<String> {
        let tail = tail.to_string();
        let output = self.output(&["logs", "--tail", &tail, name])?;
        let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
        combined.push_str(&String::from_utf8_lossy(&output.stderr));
        Ok(combined)
    }

    /// Stream logs until interrupted, inheriting the terminal.
    pub fn logs_follow(&self, name: &str) -> Result<()> {
        use std::process::Stdio;
        let status = self
            .command(&["logs", "--follow", name])
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()
            .context("cannot run docker logs")?;
        if !status.success() {
            bail!("docker logs exited with {status}");
        }
        Ok(())
    }

    /// Run a container as a helper, never pulling an image implicitly.
    pub fn helper(
        &self,
        image: &str,
        entrypoint: &str,
        args: &[&str],
        extra: &[&str],
    ) -> Result<String> {
        let mut argv: Vec<&str> = vec!["run", "--rm", "--pull=never", "--entrypoint", entrypoint];
        argv.extend_from_slice(extra);
        argv.push(image);
        argv.extend_from_slice(args);
        self.text(&argv)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_is_empty_without_a_context() {
        assert!(Docker::new(None).prefix().is_empty());
    }

    #[test]
    fn prefix_selects_the_named_context() {
        assert_eq!(
            Docker::new(Some("my-vps".into())).prefix(),
            vec!["--context".to_string(), "my-vps".to_string()]
        );
    }

    #[test]
    fn helper_runs_never_pull() {
        // The argv is built in one place; assert the invariant on the source.
        let source = include_str!("docker.rs");
        assert!(source.contains("\"--rm\", \"--pull=never\""));
    }
}
