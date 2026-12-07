"""Deterministic Linux fixture inventory, independent of storage backends."""

import errno
import hashlib
import os
import stat

ACL_PREFIX = "system.posix_acl_"
CONTENT_FIELDS = ("type", "size", "sha256", "target")
METADATA_FIELDS = ("mode", "mtime_ns", "uid", "gid", "hardlinks", "xattrs", "acls", "sparse")


def attributes(path):
    try:
        return {
            name: os.getxattr(path, name, follow_symlinks=False).hex()
            for name in sorted(os.listxattr(path, follow_symlinks=False))
        }
    except OSError as error:
        if error.errno not in (errno.ENOTSUP, errno.ENOSYS):
            raise
        return None


def inventory(root):
    """Use relative paths, never traverse a symlink and ignore inode numbers in output."""
    files = {}
    links = {}
    for path in sorted(root.rglob("*")):
        key = path.relative_to(root).as_posix()
        info = path.lstat()
        attrs = attributes(path)
        entry = {
            "mode": stat.S_IMODE(info.st_mode),
            "mtime_ns": info.st_mtime_ns,
            "uid": info.st_uid,
            "gid": info.st_gid,
            "xattrs": None if attrs is None else {
                name: value for name, value in attrs.items() if not name.startswith(ACL_PREFIX)
            },
            "acls": None if attrs is None else {
                name: value for name, value in attrs.items() if name.startswith(ACL_PREFIX)
            },
        }
        if stat.S_ISLNK(info.st_mode):
            entry.update(type="symlink", target=os.readlink(path))
        elif stat.S_ISDIR(info.st_mode):
            entry.update(type="directory")
        elif stat.S_ISREG(info.st_mode):
            with path.open("rb") as source:
                digest = hashlib.file_digest(source, "sha256").hexdigest()
            entry.update(type="file", size=info.st_size, sha256=digest,
                         allocated_bytes=info.st_blocks * 512,
                         sparse=info.st_size > info.st_blocks * 512)
            links.setdefault((info.st_dev, info.st_ino), []).append(key)
        else:
            raise ValueError(f"unsupported entry type: {key}")
        files[key] = entry
    for names in links.values():
        for name in names:
            files[name]["hardlinks"] = [peer for peer in names if peer != name]
    return files


def compare(original, restored):
    missing = sorted(original.keys() - restored.keys())
    extra = sorted(restored.keys() - original.keys())
    content = {}
    metadata = {}
    unverified = {}
    for path in sorted(original.keys() & restored.keys()):
        left, right = original[path], restored[path]
        differences = [key for key in CONTENT_FIELDS if left.get(key) != right.get(key)]
        if differences:
            content[path] = differences
        if left["type"] != right["type"]:
            continue
        for key in METADATA_FIELDS:
            if key not in left:
                continue
            if left[key] is None or right.get(key) is None:
                unverified.setdefault(path, []).append(key)
            elif left[key] != right[key]:
                metadata.setdefault(path, []).append(key)
    # Empty directories can be absent without changing the payload bytes or link targets.
    missing_payload = [path for path in missing if original[path]["type"] != "directory"]
    extra_payload = [path for path in extra if restored[path]["type"] != "directory"]
    return {
        "tree_equivalent": not (missing or extra or content),
        "payload_equivalent": not (missing_payload or extra_payload or content),
        "metadata_equivalent": not (missing or extra or content or metadata or unverified),
        "missing": missing,
        "extra": extra,
        "content": content,
        "metadata": metadata,
        "unverified": unverified,
    }
