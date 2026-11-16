# The `zovereign` CLI

`cli/zovereign` is a single-file Python 3 program that runs on your machine and
drives Docker for you. It checks that the machine can host the stack, installs
it, reports progress while the snapshots are restored, updates the image,
installs a boot service, and diagnoses or repairs a broken deployment.

It has no third-party dependencies: Python 3.9 or newer and Docker are enough.

## Install the command

```bash
git clone https://github.com/raizo07/Zovereign-CLI.git
cd Zovereign-CLI
./cli/zovereign
```

To use it as `zovereign` from anywhere, put the checkout on your `PATH` or link
it:

```bash
ln -s "$PWD/cli/zovereign" /usr/local/bin/zovereign
```

Run with no arguments on a fresh machine and it walks you through installation.
On an installed machine it prints status and hints at the next step.

## What it will not do

The stack's data lives in the `zovereign-data` Docker volume: about 300 GB that
takes hours to rebuild. The CLI treats it as the one thing worth protecting.

- It never runs `docker volume prune`, `down -v`, or removes a volume as
  cleanup. A volume is deleted only by `uninstall --purge`, after typing the
  volume's name.
- `uninstall` keeps the volume by default; a later install reuses it with no
  download.
- `repair` deletes at most one component (`/data/zakura` or
  `/data/lightwalletd`), never the other, and never the volume.
- Helper containers are started with `--pull=never`, so looking at your data
  never triggers a surprise download.
- Non-interactive shells cannot install, update, or repair without `--yes`.

## Commands

| Command | What it does |
| --- | --- |
| `zovereign` | Install if missing, otherwise show status. |
| `zovereign install` | Preflight, then create the volume and container and follow the bootstrap. `--dry-run` stops after the plan, `--build` builds from the checkout. |
| `zovereign status` | Container health, bootstrap phase, bytes and percentage, rate, ETA, and per-component restore state. `--json` for scripts. |
| `zovereign --update` / `zovereign update` | Compare the local image digest with the registry and rebuild the container on the same volume. `--check` only reports. |
| `zovereign doctor` | Check Docker, CPU, RAM, storage, ports, data layout, and logs. Changes nothing. |
| `zovereign repair` | Apply the smallest safe fix for the first problem found. `--dry-run` shows the plan. |
| `zovereign start` / `stop` / `restart` | Control the container. Databases stay on disk. |
| `zovereign logs [-f] [--tail N]` | Follow container logs. |
| `zovereign service install` | Install a launchd (macOS) or systemd user unit (Linux) that runs `zovereign daemon` after boot. |
| `zovereign uninstall [--purge]` | Remove the container; keep the data unless `--purge`. |

Global flags work before or after the subcommand: `--json`, `-y/--yes`,
`--no-color`, `--home DIR`, `--image IMAGE`.

## What the preflight checks

`install`, `check`, `doctor`, and `repair` share the same checks:

- Docker is installed and its engine answers, starting Docker Desktop on macOS
  when you agree.
- The CPU architecture has a published image (Linux amd64 or arm64).
- CPU cores and RAM available to Docker's VM, against documented targets.
- Free disk space, against the 500 GB minimum and 1 TB recommendation. The
  first sync downloads about 300 GB and needs working room while the archive
  and the restored database coexist.
- The P2P and gRPC ports are free, unless this deployment already holds them.

A blocking problem stops the install before anything is created. Warnings are
reported and do not block.

## Updating

`zovereign --update` pulls the configured image and compares its registry
digest with the digest recorded at install time.

- Same digest: "Already up to date".
- New digest: it recreates the container on the same volume and waits for
  health. Nothing is downloaded again. If the new image does not become
  healthy, it rolls back to the previous image.
- A different `ZAKURA_DB_MAJOR` is a different on-disk format. The CLI says so
  and requires typing `UPDATE`, because accepting it means a full restore.

Recorded in `~/.zovereign/state.json`: image, digest, database major, versions,
install time, and the last repair.

## Repairing

`zovereign doctor` reports findings; `zovereign repair` acts on the first one.
The ladder from safest to most expensive:

1. **Start** a stopped container. Data is untouched.
2. **Recreate** the container from the same volume when it is missing or the
   process is wedged. Data is untouched.
3. **Reset one component** when its `.bootstrap.json` marker exists but the
   database does not validate: for example a truncated restore after a power
   loss. This deletes `/data/zakura` (or `/data/lightwalletd`) and downloads
   only that snapshot. You are asked first.
4. **Free disk space** is reported, never forced: a reset would fail the same
   way.

Known log signatures map to these actions, including checksum failures (the
archive is discarded and re-fetched automatically) and an incomplete database
("refusing to replace it"). An existing container or volume that this tool did
not create is never modified.

## The boot service

`zovereign service install` writes one unit and starts it:

- macOS: `~/Library/LaunchAgents/dev.zovereign.agent.plist`, loaded with
  `launchctl load -w`. `KeepAlive` restarts the supervisor if it dies.
- Linux: `~/.config/systemd/user/zovereign.service`, enabled with
  `systemctl --user enable --now zovereign`. Run
  `loginctl enable-linger $USER` so it also runs when you are logged out.

The unit runs `zovereign daemon`, which reconciles every 30 seconds: it starts
the container if it stopped, recreates it if it vanished, and records failures
in `~/.zovereign/state.json` for the next `zovereign` run to surface. The
daemon never deletes anything.

The container also carries `--restart unless-stopped`, so Docker restarts it
even without the unit. The unit additionally starts Docker Desktop on macOS
after a login, which the container alone cannot do.

## Files

| Path | Contents |
| --- | --- |
| `~/.zovereign/config.json` | Image, volume, container name, ports, worker count, disk reserve. |
| `~/.zovereign/state.json` | Recorded digest, versions, install time, health, attention. |
| `~/.zovereign/logs/` | `zovereign.log` for CLI actions, `daemon.log` for the service. |

Set `ZOVEREIGN_HOME` to keep these elsewhere.

## Tests

The CLI is tested without Docker: `tests/fake_docker.py` is a stateful stand-in
that records every invocation, so the tests assert both behaviour and the exact
commands issued, including a check that no flow can delete a volume.

```bash
python3 tests/test_cli.py -v
```
