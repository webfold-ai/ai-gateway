#!/usr/bin/env python3
"""Read-only: the langwatch-386 project's container facts from docker inspect.

Names only for env (never a value). Prints JSON on stdout.
"""
import json
import subprocess

PROJECT = "langwatch-386"
FIELDS = [
    "Image", "Path", "Args", "Config", "HostConfig", "Mounts", "NetworkSettings",
    "State",
]


def inspect(name):
    out = subprocess.run(
        ["docker", "inspect", name], capture_output=True, text=True, check=True
    ).stdout
    return json.loads(out)[0]


names = subprocess.run(
    ["docker", "ps", "-a", "--format", "{{.Names}}"],
    capture_output=True, text=True, check=True,
).stdout.split()
names = [n for n in names if n.startswith(PROJECT + "-")]

facts = {}
for name in [n for n in names if n.startswith("langwatch-386-")]:
    c = inspect(name)
    cfg = c.get("Config") or {}
    host = c.get("HostConfig") or {}
    labels = cfg.get("Labels") or {}
    health = cfg.get("Healthcheck") or {}
    nets = {}
    for net, info in ((c.get("NetworkSettings") or {}).get("Networks") or {}).items():
        nets[net] = {
            "aliases": info.get("Aliases"),
            "ip": info.get("IPAddress"),
        }
    facts[name] = {
        "service": labels.get("com.docker.compose.service"),
        "project": labels.get("com.docker.compose.project"),
        "project_config_files": labels.get("com.docker.compose.project.config_files"),
        "project_environment_file": labels.get("com.docker.compose.project.environment_file"),
        "project_working_dir": labels.get("com.docker.compose.project.working_dir"),
        "compose_version": labels.get("com.docker.compose.version"),
        "state": (c.get("State") or {}).get("Status"),
        "image": cfg.get("Image"),
        "image_id": c.get("Image"),
        "entrypoint": cfg.get("Entrypoint"),
        "cmd": cfg.get("Cmd"),
        "user": cfg.get("User"),
        "workdir": cfg.get("WorkingDir"),
        "stop_signal": cfg.get("StopSignal"),
        "env_names": sorted({e.partition("=")[0] for e in (cfg.get("Env") or [])}),
        "exposed": sorted((cfg.get("ExposedPorts") or {}).keys()),
        "ports": host.get("PortBindings"),
        "restart": host.get("RestartPolicy"),
        "healthcheck": {
            "Test": health.get("Test"),
            "Interval": health.get("Interval"),
            "Timeout": health.get("Timeout"),
            "Retries": health.get("Retries"),
            "StartPeriod": health.get("StartPeriod"),
        } if health else None,
        "mounts": [
            {
                "type": m.get("Type"),
                "source": m.get("Source") or m.get("Name"),
                "destination": m.get("Destination"),
                "mode": m.get("Mode"),
                "rw": m.get("RW"),
            }
            for m in (c.get("Mounts") or [])
        ],
        "networks": nets,
        "labels": {k: v for k, v in labels.items()
                   if not k.startswith("com.docker.compose.")},
        "compose_labels": {k: v for k, v in labels.items()
                           if k.startswith("com.docker.compose.")},
    }

print(json.dumps(facts, indent=1, sort_keys=True))
