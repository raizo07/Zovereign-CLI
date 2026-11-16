# Zovereign CLI

One command to install, watch, update, and repair your own self-sovereign
Zcash infrastructure: an archive Zakura node and lightwalletd, restored from
published snapshots and kept healthy on your machine.

```bash
./cli/zovereign
```

The CLI is a single Python 3 file with no dependencies beyond the standard
library and Docker. It is the host-side control plane for the
[Zovereign image](https://github.com/zcashlabs/zovereign): it creates the
container, keeps its data in a Docker volume, and looks after it.

## Requirements

- Python 3.9 or newer (already present on macOS and most Linux systems)
- Docker Desktop (macOS) or Docker Engine (Linux)
- A machine that can hold the data: **4 CPU cores, 16 GiB RAM, a 1 TB SSD**.
  The first sync downloads about 300 GB.

The CLI checks all of this before it creates anything, and refuses with a
specific reason when the machine is not ready.

## Install

```bash
git clone https://github.com/raizo07/Zovereign-CLI.git
cd Zovereign-CLI
./cli/zovereign
```

To get a `zovereign` command on your `PATH`:

```bash
ln -s "$PWD/cli/zovereign" /usr/local/bin/zovereign
```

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
| `install` | Capability checks, then volume, container, and a live bootstrap. `--dry-run` stops at the plan. |
| `status` | Health, bootstrap progress, per-component restore state. `--json` for scripts. |
| `update` | Compares the registry digest, recreates the container on the same volume, rolls back if the new image does not become healthy. |
| `doctor` | Docker, CPU, RAM, storage, ports, data layout, and log analysis. Read-only. |
| `repair` | Start → recreate → reset one component. Never deletes the volume. |
| `start` / `stop` / `restart` / `logs` | Everyday control. Databases stay on disk. |
| `service install` | launchd agent (macOS) or systemd user unit (Linux) running `zovereign daemon`. |
| `uninstall` | Removes the container; keeps the data unless `--purge`. |

Full reference: [docs/cli.md](docs/cli.md).

## Your data is the thing worth protecting

The restore in `zovereign-data` takes hours to rebuild, so the CLI will not
delete it casually:

- It never runs `docker volume prune`, `down -v`, or removes a volume as
  cleanup. `uninstall --purge` is the only path, and it makes you type the
  volume's name.
- `uninstall` keeps the volume by default; a later install reuses it with no
  download.
- `repair` deletes at most one component (`/data/zakura` **or**
  `/data/lightwalletd`), only after you confirm, and only when its bootstrap
  marker proves it is incomplete.
- Helper containers run with `--pull=never`, so inspecting your data never
  triggers a surprise download.
- A non-interactive shell cannot install, update, or repair without `--yes`.
- It never modifies a container or volume it did not create.

## How it knows something is broken

`doctor` and `repair` validate the on-disk layout directly (the bootstrap
marker plus `CURRENT`/`MANIFEST-*` for Zakura, `db/main/{blocks,lengths}` for
lightwalletd) and match known failure signatures in the container log:
checksum mismatches, incomplete databases, unsafe archives, disk exhaustion,
and a data volume already in use. Each maps to the cheapest safe action.

## Tests

Every flow runs against a stateful fake Docker that records each invocation,
so the tests assert behaviour *and* the exact commands issued — including that
no code path can delete a volume.

```bash
python3 tests/test_cli.py -v
```

No Docker is needed to run them, and CI runs them on every push.

## Files

| Path | Contents |
| --- | --- |
| `~/.zovereign/config.json` | Image, volume, container name, ports, workers, disk reserve. |
| `~/.zovereign/state.json` | Recorded digest, versions, install time, health, attention. |
| `~/.zovereign/logs/` | `zovereign.log` for CLI actions, `daemon.log` for the boot service. |

Set `ZOVEREIGN_HOME` to keep them elsewhere.

## Platform notes

The container and CLI run on macOS and Linux. The boot service uses launchd on
macOS and systemd on Linux; on Windows, use Docker Desktop's "start when you
sign in" setting instead.
