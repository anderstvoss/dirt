"""Disposable Linux filesystems for the Phase 0 fidelity cases."""

import contextlib
import json
import os
import re
import shlex
import shutil
import signal
import subprocess
import tempfile
from dataclasses import dataclass
from pathlib import Path

from fixtures import MIB

SUDO = ("sudo", "-n", "--")
LOSETUP = "/usr/sbin/losetup"
MOUNT = "/usr/bin/mount"
UMOUNT = "/usr/bin/umount"
PROFILE_CASES = ("native-fidelity", "filesystem")


@dataclass(frozen=True)
class Profile:
    size_mib: int
    formatter: tuple[str, ...]
    mount_options: str = ""
    casefold: bool = False
    reflink: bool = False
    subvolumes: bool = False
    unix_metadata: bool = True


PROFILES = {
    "ext4": Profile(256, ("/usr/sbin/mkfs.ext4", "-q", "-O", "casefold", "-E",
                          "root_owner={uid}:{gid}"), casefold=True),
    "btrfs": Profile(512, ("/usr/sbin/mkfs.btrfs", "-q", "--nodiscard", "--rootdir", "{seed}"),
                     reflink=True, subvolumes=True),
    "exfat": Profile(128, ("/usr/sbin/mkfs.exfat", "-q"),
                     "uid={uid},gid={gid},fmask=0177,dmask=0077", unix_metadata=False),
}


def within(root, path):
    if root != root.resolve() or not path.is_relative_to(root) or path != path.resolve() or path == root:
        raise ValueError("profile path must be inside the runner directory")
    return str(path)


class Plan:
    def __init__(self, name, root):
        self.name, self.root = name, root
        self.profile = PROFILES[name]
        self.image = within(root, root / "image")
        self.mountpoint = within(root, root / "mount")
        self.seed = within(root, root / "seed")
        self.lab = Path(within(root, root / "mount" / "lab"))

    @property
    def format(self):
        return tuple(arg.format(uid=os.getuid(), gid=os.getgid(), seed=self.seed)
                     for arg in self.profile.formatter) + (self.image,)

    @property
    def attach(self):
        return (*SUDO, LOSETUP, "--find", "--show", "--nooverlap", "--", self.image)

    def backing(self, loop):
        return (LOSETUP, "--list", "--json", "--output", "BACK-FILE", "--", loop)

    def mount(self, loop):
        options = "rw,nodev,nosuid,noexec"
        if self.profile.mount_options:
            options += "," + self.profile.mount_options.format(uid=os.getuid(), gid=os.getgid())
        return (*SUDO, MOUNT, "-i", "--options-source", "disable", "-t", self.name,
                "-o", options, "--", loop, self.mountpoint)

    @property
    def unmount(self):
        return (*SUDO, UMOUNT, "-i", "--", self.mountpoint)

    def detach(self, loop):
        return (*SUDO, LOSETUP, "--detach", loop)


def require_profile(name):
    profile = PROFILES[name]
    commands = [profile.formatter[0], LOSETUP, MOUNT, UMOUNT]
    if profile.casefold:
        commands.append("chattr")
        if not Path("/sys/fs/ext4/features/casefold").is_file():
            raise ValueError("kernel ext4 case folding is missing")
    if profile.subvolumes:
        commands.append("btrfs")
    for command in commands:
        if not shutil.which(command):
            raise ValueError(f"missing {command}")
    try:
        subprocess.run(["sudo", "-n", "true"], check=True)
    except (OSError, subprocess.SubprocessError) as error:
        raise ValueError("sudo -n true failed; use --dry-run for the plan") from error


def dry_run(name, root, cases):
    plan = Plan(name, root / ".fs-profile-<run>")
    loop = "<owned-loop-device>"
    setup = [("mkdir", "-m", "700", "--", str(plan.root), plan.mountpoint)]
    if plan.profile.subvolumes:
        setup.append(("mkdir", "-m", "700", "-p", "--", str(Path(plan.seed) / "lab")))
    setup += [
        ("truncate", "-s", f"{plan.profile.size_mib}M", "--", plan.image), plan.format,
        plan.attach, plan.backing(loop), plan.mount(loop),
    ]
    if not plan.profile.subvolumes:
        setup.append(("mkdir", "-m", "700", "--", str(plan.lab)))
    return "\n".join([
        f"{name}: {plan.profile.size_mib} MiB image",
        *(shlex.join(argv) for argv in setup),
        f"Run {', '.join(cases)} in {shlex.quote(str(plan.lab))}",
        "Cleanup in reverse order:",
        *(shlex.join(argv) for argv in (plan.unmount, plan.backing(loop), plan.detach(loop))),
        f"Remove runner directory {shlex.quote(str(plan.root))} after successful teardown.",
    ])


def invoke(argv):
    # Keep sudo's terminal-scoped authentication while isolating setup from Ctrl-C.
    return subprocess.run(argv, stdin=subprocess.DEVNULL, capture_output=True, text=True,
                          check=True, process_group=0).stdout


def verify_backing(plan, loop):
    devices = json.loads(invoke(plan.backing(loop)))["loopdevices"]
    if len(devices) != 1 or devices[0]["back-file"] != plan.image:
        raise RuntimeError("loop backing file does not match the runner image")


@contextlib.contextmanager
def mounted_profile(name, lab_root):
    """Mount one image. Keep the directory if teardown cannot verify release."""
    if os.geteuid() == 0 or not lab_root.is_absolute() or lab_root != lab_root.resolve():
        raise ValueError("profiles require an unprivileged runner and a resolved lab root")
    info = lab_root.stat()
    if info.st_uid != os.getuid() or info.st_mode & 0o022:
        raise ValueError("profile lab root must be owned by the runner and writable only by its owner")
    if any(lab_root.glob(".fs-profile-*")):
        raise RuntimeError("lab root contains an earlier profile directory requiring inspection")
    if not 0 < PROFILES[name].size_mib <= 512:
        raise ValueError("profile exceeds the 512 MiB image limit")

    plan = Plan(name, Path(tempfile.mkdtemp(prefix=".fs-profile-", dir=lab_root)))
    loop = None
    mounted = mount_attempted = False
    interrupted = None
    running_case = False

    def on_signal(signum, _frame):
        nonlocal interrupted
        if interrupted is None:
            interrupted = signum
            if running_case:
                raise KeyboardInterrupt(f"profile interrupted by signal {signum}")

    handlers = {sig: signal.signal(sig, on_signal) for sig in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP)}
    try:
        Path(plan.mountpoint).mkdir(mode=0o700)
        if plan.profile.subvolumes:
            (Path(plan.seed) / "lab").mkdir(mode=0o700, parents=True)
        with Path(plan.image).open("xb") as image:
            image.truncate(plan.profile.size_mib * MIB)
        invoke(plan.format)
        if Path(plan.image).stat().st_size != plan.profile.size_mib * MIB:
            raise RuntimeError("formatter changed the image size")
        device = invoke(plan.attach).strip()
        if not re.fullmatch(r"/dev/loop[0-9]+", device):
            raise RuntimeError("losetup returned an invalid loop device")
        loop = device
        verify_backing(plan, loop)
        mount_attempted = True
        invoke(plan.mount(loop))
        mounted = True
        if not plan.profile.subvolumes:
            plan.lab.mkdir(mode=0o700)
        running_case = True
        if interrupted is not None:
            raise KeyboardInterrupt(f"profile interrupted by signal {interrupted}")
        yield plan
    finally:
        running_case = False
        try:
            # Run even when mount failed, but never detach an unverified device.
            if mounted or (mount_attempted and Path(plan.mountpoint).is_mount()):
                invoke(plan.unmount)
            if loop:
                verify_backing(plan, loop)
                invoke(plan.detach(loop))
            shutil.rmtree(plan.root)
        except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as error:
            raise RuntimeError(f"profile cleanup failed; inspect {plan.root}") from error
        finally:
            for sig, handler in handlers.items():
                signal.signal(sig, handler)
    if interrupted is not None:
        raise KeyboardInterrupt(f"profile interrupted by signal {interrupted}")
