"""Switch a reviewed Pi extension between its exact pre- and post-migration bytes."""

import argparse
import hashlib
import os
from pathlib import Path
import stat
import tempfile

OLD = b"x-ptyktos-tenant"
NEW = b"x-webfold-tenant"


def require(condition, reason):
    if not condition:
        raise SystemExit(reason)


def migrate(path, action, before, after):
    source, target = OLD, NEW
    if action == "rollback":
        source, target = target, source
        before, after = after, before

    info = path.lstat()
    require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1, "expected a single regular file")
    require(info.st_uid == os.geteuid(), "run as the extension owner")
    require(not os.listxattr(path, follow_symlinks=False), "review extended attributes first")
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW), "rb") as original:
        require(os.path.samestat(info, os.fstat(original.fileno())), "extension changed")
        data = original.read()
    require(hashlib.sha256(data).hexdigest() == before, "source digest mismatch")
    require(
        data.count(source) == 2 and target not in data
        and b"sent as " + source in data
        and b'headers: { "' + source + b'": TENANT }' in data,
        "unrecognized Pi provider layout",
    )
    updated = data.replace(source, target)
    require(hashlib.sha256(updated).hexdigest() == after, "result digest mismatch")

    # Use the same directory for an atomic rename. Never keep a backup with provider data.
    fd, name = tempfile.mkstemp(dir=path.parent, prefix=".pi-tenant-")
    try:
        with os.fdopen(fd, "wb") as output:
            output.write(updated)
            output.flush()
            os.fchown(fd, info.st_uid, info.st_gid)
            os.fchmod(fd, stat.S_IMODE(info.st_mode))
            os.fsync(fd)
        current = path.lstat()
        require(
            os.path.samestat(info, current) and info.st_ctime_ns == current.st_ctime_ns,
            "extension changed during migration",
        )
        os.replace(name, path)
    finally:
        Path(name).unlink(missing_ok=True)
    require(hashlib.sha256(path.read_bytes()).hexdigest() == after, "readback failed")
    print(f"{action} verified {after}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["apply", "rollback"])
    parser.add_argument("extension", type=Path)
    parser.add_argument("before_sha256")
    parser.add_argument("after_sha256")
    args = parser.parse_args()
    migrate(args.extension, args.action, args.before_sha256, args.after_sha256)
