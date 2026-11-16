#!/usr/bin/env python3
"""A stateful stand-in for the docker CLI, used by tests/test_cli.py.

It implements exactly the calls cli/zovereign makes, records every invocation,
and keeps its state in $FAKE_DOCKER_STATE so a test can assert on it.
"""

import json
import os
import sys
from pathlib import Path

STATE = Path(os.environ["FAKE_DOCKER_STATE"])
LOG = Path(os.environ["FAKE_DOCKER_LOG"])


def load():
    base = {
        "images": {"ghcr.io/zcashlabs/zovereign:latest": {
            "id": "sha256:aaaa1111", "digests": ["ghcr.io/zcashlabs/zovereign@sha256:aaaa1111"],
            "env": ["ZAKURA_DB_MAJOR=30", "ZAKURA_VERSION=1.8.7", "LIGHTWALLETD_VERSION=v0.6.0"]}},
        "containers": {},
        "volumes": {},
        "probe": {},
        "probe_error": False,
        "exec_status": "",
        "logs": "",
        "health": "healthy",
        "deleted": [],
        "pulls": 0,
    }
    if STATE.exists():
        base.update(json.loads(STATE.read_text()))
    return base


def save(state):
    STATE.write_text(json.dumps(state, indent=2))


def env_of(image):
    for key in (image, image.split(":")[0] + ":latest"):
        if key in state["images"]:
            return state["images"][key]
    return None


def fail(message, code=1):
    sys.stderr.write(message + "\n")
    sys.exit(code)


def arg_value(argv, flag):
    if flag in argv:
        index = argv.index(flag)
        if index + 1 < len(argv):
            return argv[index + 1]
    return None


state = load()
argv = sys.argv[1:]
LOG.parent.mkdir(parents=True, exist_ok=True)
with LOG.open("a") as handle:
    handle.write(json.dumps(argv) + "\n")

if not argv:
    fail("usage: docker")

command = argv[0]

if command == "version":
    print("99.0.0")
    sys.exit(0)

if command == "info":
    print(json.dumps({"Architecture": "aarch64", "NCPU": 8,
                      "MemTotal": int(os.environ.get("FAKE_DOCKER_MEM_GIB", "20")) * 1024 ** 3}))
    sys.exit(0)

if command == "pull":
    image = argv[1]
    state["pulls"] += 1
    if image not in state["images"]:
        state["images"][image] = {
            "id": "sha256:pulled00", "digests": [image.split(":")[0] + "@sha256:pulled00"],
            "env": ["ZAKURA_DB_MAJOR=30", "ZAKURA_VERSION=1.8.7", "LIGHTWALLETD_VERSION=v0.6.0"]}
    digest = os.environ.get("FAKE_DOCKER_PULL_DIGEST")
    if digest:
        state["images"][image]["digests"] = [image.split(":")[0] + "@" + digest]
    major = os.environ.get("FAKE_DOCKER_PULL_DB_MAJOR")
    if major:
        state["images"][image]["env"] = ["ZAKURA_DB_MAJOR=" + major, "ZAKURA_VERSION=1.8.7"]
    save(state)
    print("Status: Downloaded newer image for %s" % image)
    sys.exit(0)

if command == "build":
    image = arg_value(argv, "-t")
    state["images"][image] = {"id": "sha256:built000", "digests": [],
                              "env": ["ZAKURA_DB_MAJOR=30", "ZAKURA_VERSION=1.8.7"]}
    save(state)
    sys.exit(0)

if command == "image":
    if argv[1] != "inspect":
        fail("unsupported image command")
    fmt = arg_value(argv, "--format")
    image = argv[-1]
    entry = env_of(image)
    if entry is None:
        fail("Error: No such image: %s" % image)
    if fmt == "{{json .Config.Env}}":
        print(json.dumps(entry["env"]))
    elif fmt == "{{json .RepoDigests}}":
        print(json.dumps(entry["digests"]))
    elif fmt == "{{.Id}}":
        print(entry["id"])
    elif fmt:
        fail("unsupported format: %s" % fmt)
    else:
        print("[]")
    sys.exit(0)

if command == "volume":
    action = argv[1]
    name = argv[-1]
    if action == "create":
        state["volumes"].setdefault(name, {})
        save(state)
        print(name)
        sys.exit(0)
    if action == "inspect":
        if name not in state["volumes"]:
            fail("Error: No such volume: %s" % name)
        print(json.dumps([{"Name": name}]))
        sys.exit(0)
    if action == "rm":
        if name not in state["volumes"]:
            fail("Error: No such volume: %s" % name)
        del state["volumes"][name]
        save(state)
        print(name)
        sys.exit(0)
    fail("unsupported volume command")

if command == "ps":
    names = [name for name, record in state["containers"].items()]
    for name in names:
        print(name)
    sys.exit(0)

if command == "inspect":
    name = argv[-1]
    record = state["containers"].get(name)
    if record is None:
        fail("Error: No such object: %s" % name)
    print(json.dumps([record]))
    sys.exit(0)

if command == "run":
    joined = " ".join(argv)
    if "--rm" in argv and "-c" in argv:
        script = argv[argv.index("-c") + 1]
        if script.startswith("rm -rf /data/"):
            # A component reset: record the target, mutate nothing else.
            target = script.split("rm -rf ")[1].split(" ")[0]
            state["deleted"].append(target)
            save(state)
            print("removed")
            sys.exit(0)
        if state.get("probe_error"):
            fail("probe failed")
        print(json.dumps(state.get("probe") or {}))
        sys.exit(0)
    name = arg_value(argv, "--name")
    image = argv[-1]
    if env_of(image) is None:
        fail("Unable to find image '%s' locally" % image)
    labels = {}
    for index, item in enumerate(argv):
        if item == "--label" and index + 1 < len(argv):
            key, _, value = argv[index + 1].partition("=")
            labels[key] = value
    state["containers"][name] = {
        "Name": "/" + name,
        "Config": {"Image": image, "Labels": labels},
        "State": {"Running": True, "Status": "running", "StartedAt": "2026-11-14T16:00:00Z",
                  "Health": {"Status": state["health"]}},
        "RestartCount": 0,
    }
    save(state)
    print("sha256:container0")
    sys.exit(0)

if command in ("start", "stop", "restart", "rm"):
    name = argv[-1]
    record = state["containers"].get(name)
    if record is None:
        fail("Error: No such container: %s" % name)
    if command == "rm":
        del state["containers"][name]
    elif command == "start":
        record["State"].update({"Running": True, "Status": "running"})
    elif command == "stop":
        record["State"].update({"Running": False, "Status": "exited", "ExitCode": 0})
    else:
        record["State"].update({"Running": True, "Status": "running"})
    save(state)
    print(name)
    sys.exit(0)

if command == "exec":
    if not state.get("exec_status"):
        fail("Error: container is not running")
    print(state["exec_status"])
    sys.exit(0)

if command == "logs":
    sys.stdout.write(state.get("logs") or "")
    sys.exit(0)

if command == "system":
    print(json.dumps({"Volumes": [{"Name": name, "Size": "12.5GB"} for name in state["volumes"]]}))
    sys.exit(0)

fail("fake docker: unsupported command %r" % command)
