#!/usr/bin/env python3
"""Stateful Docker boundary for the CLI workflow tests. Never invokes Docker.

The CLI under test runs with this script installed as `docker` on PATH, so every
invocation is recorded and answered from a JSON document the test controls.
"""

import json
import os
import sys
from pathlib import Path

STATE = Path(os.environ["FAKE_DOCKER_STATE"])
LOG = Path(os.environ["FAKE_DOCKER_LOG"])

DEFAULT = {
    "engine": "engine-1",
    "arch": "aarch64",
    "ncpu": 8,
    "memory": 20 * 1024 ** 3,
    "driver": "overlay2",
    "fail_engine": False,
    "health": "healthy",
    "logs": "",
    "probe": {},
    "deleted": [],
    "pulls": 0,
    "images": {
        "ghcr.io/zcashlabs/zovereign:latest": {
            "id": "sha256:aaaa1111",
            "digests": ["ghcr.io/zcashlabs/zovereign@sha256:aaaa1111"],
            "env": ["ZAKURA_DB_MAJOR=30", "ZAKURA_VERSION=1.8.7", "LIGHTWALLETD_VERSION=v0.6.0"],
        }
    },
    "containers": {},
    "volumes": {},
}


def load():
    base = json.loads(json.dumps(DEFAULT))
    if STATE.exists():
        base.update(json.loads(STATE.read_text()))
    return base


def save(state):
    STATE.write_text(json.dumps(state, indent=2))


def fail(message, code=1):
    sys.stderr.write(message + "\n")
    raise SystemExit(code)


def value_after(argv, flag):
    if flag in argv:
        index = argv.index(flag)
        if index + 1 < len(argv):
            return argv[index + 1]
    return None


state = load()
argv = sys.argv[1:]
if argv[:1] == ["--context"]:
    argv = argv[2:]
LOG.parent.mkdir(parents=True, exist_ok=True)
with LOG.open("a") as handle:
    handle.write(json.dumps(argv) + "\n")

if not argv:
    fail("usage: docker")

command = argv[0]


def image_entry(name):
    return state["images"].get(name)


def find_container(name):
    record = state["containers"].get(name)
    if record is not None:
        return record
    for candidate in state["containers"].values():
        if candidate.get("Name", "").lstrip("/") == name:
            return candidate
    return None


if command == "version":
    print("99.0.0")
    raise SystemExit(0)

if command == "info":
    if state["fail_engine"]:
        fail("Cannot connect to the Docker daemon")
    fmt = value_after(argv, "--format")
    if fmt == "{{.ID}}":
        print(state["engine"])
    else:
        print(json.dumps({
            "ID": state["engine"], "OSType": "linux", "Architecture": state["arch"],
            "NCPU": state["ncpu"], "MemTotal": state["memory"], "Driver": state["driver"],
        }))
    raise SystemExit(0)

if command == "pull":
    image = argv[-1]
    state["pulls"] += 1
    if image not in state["images"]:
        short = image.split(":")[0]
        state["images"][image] = {
            "id": "sha256:pulled00",
            "digests": [short + "@sha256:pulled00"],
            "env": ["ZAKURA_DB_MAJOR=30", "ZAKURA_VERSION=1.8.7", "LIGHTWALLETD_VERSION=v0.6.0"],
        }
    digest = os.environ.get("FAKE_DOCKER_PULL_DIGEST")
    if digest:
        state["images"][image]["digests"] = [image.split(":")[0] + "@" + digest]
    major = os.environ.get("FAKE_DOCKER_PULL_DB_MAJOR")
    if major:
        state["images"][image]["env"] = ["ZAKURA_DB_MAJOR=" + major, "ZAKURA_VERSION=1.8.7"]
    save(state)
    print("Status: Downloaded newer image for " + image)
    raise SystemExit(0)

if command == "build":
    image = value_after(argv, "-t")
    if image:
        state["images"][image] = {"id": "sha256:built000", "digests": [],
                                  "env": ["ZAKURA_DB_MAJOR=30", "ZAKURA_VERSION=1.8.7"]}
        save(state)
    raise SystemExit(0)

if command == "image":
    if argv[1] != "inspect":
        fail("unsupported image command")
    fmt = value_after(argv, "--format")
    image = argv[-1]
    entry = image_entry(image)
    if entry is None:
        fail("Error: No such image: " + image)
    if fmt == "{{json .Config.Env}}":
        print(json.dumps(entry["env"]))
    elif fmt == "{{json .RepoDigests}}":
        print(json.dumps(entry["digests"]))
    elif fmt == "{{.Id}}":
        print(entry["id"])
    elif fmt:
        fail("unsupported format " + fmt)
    else:
        print("[]")
    raise SystemExit(0)

if command == "container":
    if argv[1] != "inspect":
        fail("unsupported container command")
    record = find_container(argv[-1])
    if record is None:
        fail("Error: No such container: " + argv[-1])
    print(json.dumps([record]))
    raise SystemExit(0)

if command == "volume":
    action = argv[1]
    name = argv[-1]
    if action == "create":
        state["volumes"].setdefault(name, {})
        save(state)
        print(name)
        raise SystemExit(0)
    if action == "inspect":
        if name not in state["volumes"]:
            fail("Error: No such volume: " + name)
        print(json.dumps([{"Name": name}]))
        raise SystemExit(0)
    if action == "rm":
        if name not in state["volumes"]:
            fail("Error: No such volume: " + name)
        del state["volumes"][name]
        save(state)
        print(name)
        raise SystemExit(0)
    fail("unsupported volume command")

if command == "manifest":
    if argv[1] != "inspect":
        fail("unsupported manifest command")
    image = argv[-1]
    entry = (state.get("registry") or {}).get(image)
    if entry is None:
        fail("Error: no such manifest: " + image)
    print(json.dumps(entry))
    raise SystemExit(0)

if command == "system":
    print(json.dumps({"Volumes": [{"Name": name, "Size": "12.5GB"} for name in state["volumes"]]}))
    raise SystemExit(0)

if command == "run":
    if "--rm" in argv and "-c" in argv:
        index = argv.index("-c")
        script = argv[index + 1]
        if script.startswith("rm -rf /data/"):
            target = script.split("rm -rf ")[1].split(" ")[0]
            state["deleted"].append(target)
            save(state)
            print("removed")
            raise SystemExit(0)
        print(json.dumps(state.get("probe") or {}))
        raise SystemExit(0)
    name = value_after(argv, "--name")
    image = argv[-1]
    if image_entry(image) is None:
        fail("Unable to find image '" + image + "' locally")
    labels = {}
    for index, item in enumerate(argv):
        if item == "--label" and index + 1 < len(argv):
            key, _, value = argv[index + 1].partition("=")
            labels[key] = value
    mount = value_after(argv, "--mount") or ""
    volume = mount.split("src=")[1].split(",")[0] if "src=" in mount else ""
    state["containers"][name] = {
        "Name": "/" + name,
        "Config": {"Image": image, "Labels": labels},
        "Mounts": [{"Destination": "/data", "Name": volume}],
        "State": {"Running": True, "Status": "running", "StartedAt": "2026-11-14T16:00:00Z",
                  "Health": {"Status": state["health"]}},
        "RestartCount": 0,
    }
    save(state)
    print("sha256:container0")
    raise SystemExit(0)

if command in ("start", "stop", "restart", "rm"):
    name = argv[-1]
    record = find_container(name)
    if record is None:
        fail("Error: No such container: " + name)
    key = record["Name"].lstrip("/")
    if command == "rm":
        del state["containers"][key]
    elif command == "start":
        record["State"].update({"Running": True, "Status": "running"})
    elif command == "stop":
        record["State"].update({"Running": False, "Status": "exited", "ExitCode": 0})
    else:
        record["State"].update({"Running": True, "Status": "running"})
    save(state)
    print(key)
    raise SystemExit(0)

if command == "logs":
    sys.stdout.write(state.get("logs") or "")
    raise SystemExit(0)

fail("fake docker: unsupported command " + repr(command))
