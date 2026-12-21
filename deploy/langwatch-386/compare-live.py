#!/usr/bin/env python3
"""Compare the authored langwatch-386 compose files with the live containers.

Field by field, against one docker-inspect reading of every project container
(read-live-facts.py; names only for env, never a value). A stopped container is
inspected like a running one; a container that no longer exists is reported as
absent and only the fields a review read while it existed are checked.

Usage: compare-live.py LIVE_FACTS.json [COMPOSE_DIR]

Exit 0 iff there is no hard mismatch.
"""
import json
import pathlib
import sys

# The redis container is absent from the box today. These are the fields the
# independent review read from it with docker inspect while it still existed
# (Exited (255)): RestartPolicy.Name = no, Healthcheck.Test = [CMD, redis-cli, ping].
REDIS_REVIEWED = {"restart": "no", "healthcheck_test": ["CMD", "redis-cli", "ping"]}

PROJECT = "langwatch-386"


def load_compose(path):
    import yaml
    with open(path) as f:
        doc = yaml.safe_load(f) or {}
    services = doc.get("services") or {}
    for svc in services.values():
        for field in ("entrypoint", "command", "expose", "ports"):
            if isinstance(svc.get(field), str):
                svc[field] = [svc[field]]
    return services


def resolve(value):
    """Resolve a compose ${NAME:-default} against nothing but its default."""
    if not isinstance(value, str):
        return value
    if value.startswith("${") and value.endswith("}"):
        inner = value[2:-1]
        if ":-" in inner:
            return inner.split(":-", 1)[1]
    return value


def unescape(value):
    if isinstance(value, str):
        return value.replace("$$", "$")
    return value


def secs(value):
    if value in (None, 0, "0"):
        return None
    if isinstance(value, (int, float)):
        # docker inspect gives nanoseconds
        return round(value / 1_000_000_000, 3) if value > 1000 else value
    text = str(value).strip()
    if text.endswith("ms"):
        return float(text[:-2]) / 1000
    if text.endswith("s"):
        return float(text[:-1])
    if text.endswith("m"):
        return float(text[:-1]) * 60
    return float(text)


def parse_port(spec):
    # "127.0.0.1:38682:3000", "38600:5560", "5561"
    host_ip, host_port, container = "", "", spec
    parts = spec.split(":")
    if len(parts) == 3:
        host_ip, host_port, container = parts
    elif len(parts) == 2:
        host_port, container = parts
    return (host_ip, host_port, container.split("/")[0])


def live_ports(bindings):
    out = set()
    for container, binds in (bindings or {}).items():
        for b in binds or []:
            out.add((b.get("HostIp") or "", b.get("HostPort") or "", container.split("/")[0]))
    return out


def compose_ports(ports):
    return {parse_port(p) for p in (ports or [])}


def volume_name(source):
    # /var/lib/docker/volumes/langwatch-386_db-data/_data -> db-data
    parts = pathlib.PurePosixPath(source or "").parts
    if "volumes" in parts:
        name = parts[parts.index("volumes") + 1]
        prefix = PROJECT + "_"
        return name[len(prefix):] if name.startswith(prefix) else name
    return source


def parse_mounts(mounts):
    out = {}
    for m in mounts or []:
        target = m.get("destination") or m.get("Destination")
        if m.get("type") == "bind" or m.get("Type") == "bind":
            key = ("bind", target, bool(m.get("rw", m.get("RW"))))
        else:
            key = ("volume", target, bool(m.get("rw", m.get("RW"))))
        out[target] = key
    return out


def compose_mounts(volumes):
    out = {}
    for spec in volumes or []:
        parts = spec.split(":")
        source, target = parts[0], parts[1]
        mode = parts[2] if len(parts) > 2 else "rw"
        kind = "bind" if source.startswith((".", "/")) else "volume"
        out[target] = (kind, target, mode != "ro")
    return out


def norm_list(value):
    return list(value) if value else None


def main() -> int:
    if len(sys.argv) < 2:
        print(__doc__)
        return 2
    facts_path = sys.argv[1]
    here = pathlib.Path(__file__).resolve().parent
    compose_dir = pathlib.Path(sys.argv[2]) if len(sys.argv) > 2 else here
    live = json.load(open(facts_path))
    services = {}
    services.update(load_compose(compose_dir / "compose.yml"))
    services.update(load_compose(compose_dir / "aigw.yml"))

    by_service = {c["service"]: c for c in live.values() if c.get("service")}
    mismatches = []
    absent = []

    def check(svc, field, expected, actual):
        if expected == actual:
            return
        mismatches.append("%s.%s: compose=%r live=%r" % (svc, field, expected, actual))

    for name, svc in sorted(services.items()):
        c = by_service.get(name)
        if c is None:
            absent.append(name)
            if name == "redis":
                check(name, "restart", svc.get("restart") or "no", REDIS_REVIEWED["restart"])
                hc = (svc.get("healthcheck") or {}).get("test")
                check(name, "healthcheck.test", norm_list(hc), REDIS_REVIEWED["healthcheck_test"])
            else:
                mismatches.append("%s: absent from the live stack and no review reading" % name)
            continue

        check(name, "image", resolve(svc.get("image")), c["image"])
        check(name, "entrypoint", norm_list(svc.get("entrypoint")), norm_list(c["entrypoint"]))
        check(name, "command", norm_list(svc.get("command")), norm_list(c["cmd"]))
        check(name, "user", svc.get("user") or "", c["user"] or "")
        check(name, "workdir", svc.get("working_dir") or "", c["workdir"] or "")
        check(name, "stop_signal", svc.get("stop_signal"), c["stop_signal"])
        check(name, "restart", svc.get("restart") or "no", (c["restart"] or {}).get("Name") or "no")

        hc = svc.get("healthcheck") or {}
        lhc = c["healthcheck"] or {}
        check(name, "healthcheck.test",
              [unescape(x) for x in norm_list(hc.get("test"))] if hc.get("test") else None,
              norm_list(lhc.get("Test")))
        for field, key in (("interval", "Interval"), ("timeout", "Timeout"),
                           ("retries", "Retries"), ("start_period", "StartPeriod")):
            check(name, "healthcheck." + field, secs(hc.get(field)), secs(lhc.get(key)))

        check(name, "ports", compose_ports(svc.get("ports")), live_ports(c["ports"]))
        # ExposedPorts on the live container also come from the image's EXPOSE and
        # from port mappings; only a compose expose entry the container does not
        # have is a mismatch.
        missing_expose = {p.split("/")[0] for p in svc.get("expose") or []} - {
            p.split("/")[0] for p in c["exposed"] or []}
        if missing_expose:
            mismatches.append("%s.expose: compose=%r live=%r"
                              % (name, sorted(missing_expose), sorted(c["exposed"] or [])))

        dep = {}
        for dep_svc, spec in (svc.get("depends_on") or {}).items():
            dep[dep_svc] = spec.get("condition") if isinstance(spec, dict) else "service_started"
        live_dep = {}
        for row in (c["compose_labels"].get("com.docker.compose.depends_on") or "").split(","):
            if row:
                parts = row.split(":")
                live_dep[parts[0]] = parts[1]
        check(name, "depends_on", dep, live_dep)

        check(name, "mounts", compose_mounts(svc.get("volumes")), parse_mounts(c["mounts"]))

        env_files = svc.get("env_file") or []
        if isinstance(env_files, str):
            env_files = [env_files]
        live_env_file = c["compose_labels"].get("com.docker.compose.project.environment_file") or ""
        for env_file in env_files:
            if not live_env_file.endswith("/" + env_file):
                mismatches.append("%s.env_file: compose=%r live=%r"
                                  % (name, env_file, live_env_file))

        check(name, "network", True, bool(c["networks"]))

    print("services compared: %d live, %d authored" % (len(by_service), len(services)))
    if absent:
        print("absent from the live stack: %s" % ", ".join(absent))
    for m in mismatches:
        print("MISMATCH " + m)
    print("hard mismatches: %d" % len(mismatches))
    return 0 if not mismatches else 1


if __name__ == "__main__":
    sys.exit(main())
