# The `zovereign` CLI

`zovereign` installs, supervises, updates, and repairs your own self-sovereign
Zcash infrastructure: an archive Zakura node and lightwalletd, restored from
published snapshots and kept healthy on your machine.

It is a Rust workspace with the same split as the upstream CLI:

| Crate | Responsibility |
| --- | --- |
| `zovereign-core` | Configuration, Docker transport, preflight, lifecycle decisions, diagnosis. No terminal I/O. |
| `zovereign-cli` | The `zovereign` binary: argument parsing, prompts, colours, progress rendering. |

A desktop application can drive `zovereign-core` directly without scraping
terminal output.

## Requirements

- Rust 1.89 or newer to build. A published binary needs no toolchain.
- Docker Desktop (macOS) or Docker Engine (Linux) to run.
- `curl` for update checks, and `cosign` to verify a release install.
- A machine that can hold the data: **4 CPU cores, 16 GiB RAM, a 1 TB SSD**.
  The first sync downloads about 300 GB.

## Install a release

Releases are published for macOS and Linux on amd64 and arm64. The installer
fetches the binary, `checksums.txt`, and a Sigstore bundle, verifies that the
manifest was signed by this repository's release workflow, then verifies the
binary against it:

```bash
installer=$(curl -fsSL --proto '=https' --proto-redir '=https' \
  https://raw.githubusercontent.com/raizo07/Zovereign-CLI/main/scripts/install-cli.sh) \
  && /bin/sh -c "$installer"
```

It installs to `~/.local/bin`, prints a `PATH` hint when needed, and verifies
the installed binary runs. Options: `--version v1.2.3`, `--dir DIR`,
`--dry-run`. `--no-verify` skips signature verification and is intended only
for air-gapped hosts where you obtained the checksum separately.

## Build from source

```bash
cargo build --release
./target/release/zovereign
cargo install --path crates/zovereign-cli
```

## Quick start

```bash
zovereign                 # install if missing, otherwise show status
zovereign status          # phase, bytes, percentage, rate, ETA, health
zovereign --update        # move to a newer image, keeping your data
zovereign doctor          # explain what is wrong, change nothing
zovereign repair          # apply the smallest safe fix
zovereign service install # keep the stack running after a reboot
```

## Commands

| Command | Purpose |
| --- | --- |
| `check` | Capability checks only. Exit 3 when the machine is not ready. |
| `install` | Checks, then volume, container, and a live bootstrap. `--dry-run` stops at the plan; `--local-image` never pulls; `--build` builds from the current checkout. |
| `adopt` | Take ownership of a container installed by hand. It is not modified. |
| `status` | Health, bootstrap progress, per-component restore state. `--json` for scripts, `--watch` to follow. |
| `doctor` | Docker, CPU, RAM, storage, ports, data layout, and log analysis. Read-only. |
| `repair` | Start → recreate → reset one component. `--action` forces a step, `--dry-run` shows the plan. |
| `update` | Pulls, compares digests, recreates on the same volume, rolls back if the new image does not become healthy. `--check` reports only; `--rollback` returns to the previous image. |
| `start` / `stop` / `restart` / `logs` | Everyday control. The databases stay on disk. |
| `service install` | launchd agent (macOS) or systemd user unit (Linux) running `zovereign agent`. |
| `agent` | The reconcile loop itself; `--once` runs a single pass. |
| `uninstall` | Removes the container; keeps the data unless `--purge`. |

Global flags: `--json`, `-y/--yes`, `--no-color`, `--config-dir DIR`,
`--image IMAGE`, `--context NAME`, `--update`.

## Your data is the thing worth protecting

The restore in the `zovereign-data` volume takes hours to rebuild, so the CLI
will not delete it casually:

- It never runs `docker volume prune`, `compose down`, or removes a volume as
  cleanup. `uninstall --purge` is the only path, and it makes you type the
  volume's name.
- `uninstall` keeps the volume by default; a later install reuses it with no
  download.
- `repair` deletes at most one component (`/data/zakura` **or**
  `/data/lightwalletd`), only after you confirm, and only when its bootstrap
  marker proves it is incomplete.
- Helper containers run with `--pull=never`, so inspecting your data never
  triggers a surprise download.
- A non-interactive shell cannot install, update, repair, or uninstall without
  `--yes`.
- It never modifies a container or volume it did not create.
- The Docker engine ID recorded at install time is checked before every
  mutation, so a context that now points at a different machine is refused.

## What the preflight checks

`install`, `check`, `doctor`, and `repair` share the same checks:

- The Docker engine answers, and Docker Desktop is started on macOS if you
  agree.
- The CPU architecture has a published image (Linux amd64 or arm64).
- CPU cores and RAM available to Docker's VM, against documented targets.
- Free disk space, against the 500 GB minimum and 1 TB recommendation.
- The P2P and gRPC ports are free, unless this deployment already holds them.

A blocking problem stops the install before anything is created. Warnings are
reported and do not block.

## Update the CLI and runtime

`zovereign update --search` (alias `--check`) reports both parts without
changing anything and **without downloading either**:

- the CLI, by comparing its compiled-in release version with the latest GitHub
  release tag;
- the runtime image, by comparing the local registry digest with the digest the
  registry publishes for this platform (`docker manifest inspect`, not a pull).

`zovereign update` then updates the CLI and the runtime, asking before each.
After a CLI update it hands the runtime half to the newly installed binary, so
a CLI release that understands a newer runtime installs it in the same run.

`--cli-only` and `--runtime-only` limit either half. `--rollback` applies to the
runtime only. A source build reports CLI updates as unavailable; rebuild it or
use the installer.

`--json` writes the report to stdout and moves all human output to stderr, so
the output can be piped straight into `jq`.

## Reading progress

The image writes `status.json` into the data volume. The CLI reads both shapes
of that document, so it works with the current image and older ones:

| Current schema | Earlier schema |
| --- | --- |
| `completed_bytes` | `done_bytes` |
| `service` | `kind` |
| `compact_block_height` | — |
| `bytes_per_second`, `eta_seconds` | `bytes_per_second`, `eta_seconds` |

It is read through a short-lived helper container, so `status` works while the
stack is mid-bootstrap and never starts a service.

`--json` returns the whole report. Docker itself is only ever invoked through
the transport in `zovereign-core::docker`, which prefixes `--context` when one
is configured.

## Repairing

`doctor` reports findings; `repair` acts on the first one. The ladder from
safest to most expensive:

1. **Start** a stopped container. Data untouched.
2. **Recreate** the container from the same volume when it is missing or
   crash-looping. Data untouched; refused when the image is not present
   locally, so it can never become an implicit pull.
3. **Reset one component** when its `.bootstrap.json` marker exists but the
   database does not validate — a truncated restore after a power loss, for
   example. This deletes `/data/zakura` (or `/data/lightwalletd`) and downloads
   only that snapshot.
4. **Free disk space** is reported, never forced: a reset would fail the same
   way.

Findings come from the container state, the on-disk layout, and known log
signatures: checksum failures, incomplete databases, startup crashes, crash
loops, unsafe archives, and disk exhaustion.

## The boot service

`zovereign service install` writes one unit and starts it:

- macOS: `~/Library/LaunchAgents/dev.zovereign.agent.plist`, loaded with
  `launchctl load -w`. `KeepAlive` restarts the supervisor if it dies.
- Linux: `~/.config/systemd/user/zovereign-monitor.service`, enabled with
  `systemctl --user enable --now`. Run `loginctl enable-linger $USER` so it also
  runs while you are logged out.

The unit runs `zovereign agent`, which reconciles every 30 seconds: it starts a
stopped container, recreates a missing one when the image is available, and
records anything that needs a decision in
`~/.config/zovereign/installation.json` for the next interactive run. The agent
never deletes anything.

The container also carries `--restart unless-stopped`, so Docker restarts it
even without the unit; the unit additionally starts Docker Desktop on macOS
after login.

## Files

| Path | Contents |
| --- | --- |
| `~/.config/zovereign/installation.json` | Settings (image, volume, container, ports, workers, disk reserve) and the last known installation (digest, versions, engine ID, health, attention). |
| `~/.config/zovereign/zovereign.log` | Agent actions. |

Override the directory with `--config-dir`, `ZOVEREIGN_CONFIG_DIR`, or
`XDG_CONFIG_HOME`.

## Releasing

Maintainers publish a release by dispatching **Release the CLI** with a tag
such as `v1.0.0`. The workflow refuses an existing tag, builds
`zovereign-{linux,darwin}-{amd64,arm64}` with the version compiled in, writes
`checksums.txt`, signs it with Sigstore keyless signing, re-verifies its own
signature the way an installer does, checks the checksums, and publishes the
release. `dry_run` performs every step except the release.

## Tests

The flows run against a stateful fake Docker (`tests/fake_docker.py`) that
records every invocation, so the suite asserts behaviour *and* the exact
commands issued — including that no path can delete a volume, that helper
containers never pull, and that a failed recreate leaves the container in place.

```bash
cargo test --workspace
sh tests/test_installer.sh
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

CI runs these on Linux and macOS, plus a minimum-supported-Rust check against
1.89.
