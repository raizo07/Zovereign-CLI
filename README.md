# Zovereign CLI

One command to install, watch, update, and repair your own self-sovereign Zcash
infrastructure: an archive Zakura node and lightwalletd, restored from published
snapshots and kept healthy on your machine.

```bash
cargo build --release
./target/release/zovereign
```

A Rust workspace, split the same way as the upstream CLI:

| Crate | Responsibility |
| --- | --- |
| `zovereign-core` | Configuration, Docker transport, preflight, lifecycle decisions, diagnosis. No terminal I/O, so a desktop app can reuse it. |
| `zovereign-cli` | The `zovereign` binary: arguments, prompts, colours, progress. |

## Requirements

- Rust 1.89+ to build; a published binary needs no toolchain.
- Docker Desktop (macOS) or Docker Engine (Linux).
- A machine that can hold the data: **4 CPU cores, 16 GiB RAM, a 1 TB SSD**.
  The first sync downloads about 300 GB.

The CLI checks all of this before it creates anything and refuses with a
specific reason when the machine is not ready.

## Install

Releases are signed with Sigstore and published for macOS and Linux on amd64
and arm64. The installer verifies the signature and the SHA-256 of the binary
before anything is written, and needs `cosign`:

```bash
installer=$(curl -fsSL --proto '=https' --proto-redir '=https' \
  https://raw.githubusercontent.com/raizo07/Zovereign-CLI/main/scripts/install-cli.sh) \
  && /bin/sh -c "$installer"
```

From a checkout instead:

```bash
cargo install --path crates/zovereign-cli
```

`zovereign update` updates the CLI and then the runtime. `zovereign
update --search` reports both without downloading either.

## What it does

```bash
zovereign                 # install if missing, otherwise show status
zovereign status          # phase, bytes, percentage, rate, ETA, health
zovereign --update        # move to a newer image, keeping your data
zovereign doctor          # explain what is wrong, change nothing
zovereign repair          # apply the smallest safe fix
zovereign service install # keep the stack running after a reboot
```

| Command | Purpose |
| --- | --- |
| `install` | Checks, then volume, container, and a live bootstrap. `--dry-run`, `--local-image`, `--build`. |
| `adopt` | Take ownership of a container installed by hand, without changing it. |
| `status` | Health, progress, per-component restore state. `--json`, `--watch`. |
| `doctor` | Docker, CPU, RAM, storage, ports, data layout, logs. Read-only. |
| `repair` | Start → recreate → reset one component. `--action`, `--dry-run`. |
| `update` | Updates the CLI, then the runtime. `--search`/`--check` reports without pulling, `--cli-only`, `--runtime-only`, `--rollback`. |
| `start` / `stop` / `restart` / `logs` | Everyday control. Databases stay on disk. |
| `service install` | launchd agent (macOS) or systemd user unit (Linux) running `zovereign agent`. |
| `agent` | The reconcile loop; `--once` runs a single pass. |
| `uninstall` | Removes the container; keeps the data unless `--purge`. |

Full reference: [docs/cli.md](docs/cli.md).

## Your data is the thing worth protecting

The restore in `zovereign-data` takes hours to rebuild, so the CLI will not
delete it casually:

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
- It never modifies a container or volume it did not create, and it refuses to
  mutate a Docker engine whose identity changed since install.

## How it knows something is broken

`doctor` and `repair` combine three sources:

1. **On-disk layout** — the bootstrap marker plus `CURRENT`/`MANIFEST-*` for
   Zakura and `db/main/{blocks,lengths}` for lightwalletd, read through a
   short-lived helper container.
2. **Container state** — stopped, crash-looping, unhealthy, restart count.
3. **Log signatures** — checksum failures, incomplete databases, startup
   crashes, unsafe archives, disk exhaustion, a locked volume.

Each maps to the cheapest safe action, and anything destructive is confirmed
first.

## Compatibility with the runtime image

The CLI reads the image's `status.json` in both shapes: the current
`completed_bytes`/`service`/`compact_block_height` fields and the earlier
`done_bytes`/`kind` fields. `ZAKURA_SNAPSHOT_MANIFEST` and
`LIGHTWALLETD_SNAPSHOT_MANIFEST` are forwarded into the container when set, so a
private catalog works without rebuilding the image.

## Releases

`.github/workflows/release.yml` builds four binaries with the version compiled
in, writes `checksums.txt`, signs it with Sigstore (keyless, GitHub OIDC), and
publishes the release. The installer refuses to install without a valid
signature and a matching checksum.

## Tests

Every flow runs against a stateful fake Docker that records each invocation, so
the tests assert behaviour *and* the exact commands issued — including that no
code path can delete a volume.

```bash
cargo test --workspace
```

No Docker is needed. CI runs the suite on Linux and macOS, plus a
minimum-supported-Rust check against 1.89.

## Platform notes

The container and CLI run on macOS and Linux. The boot service uses launchd on
macOS and systemd on Linux; on Windows, use Docker Desktop's "start when you
sign in" setting instead.
