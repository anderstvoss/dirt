"""Hold an inherited flock descriptor until a controlled exec."""

import os
import sys


os.set_inheritable(1, False)
child = os.fork()
if child == 0:
    if os.read(0, 1) != b"x":
        os._exit(1)
    os.execv(
        sys.executable,
        [
            sys.executable,
            "-I",
            "-S",
            "-c",
            r"import os; os.write(2, b'execed\n'); os.read(0, 1)",
        ],
    )

os.close(1)
os.write(2, b"forked\n")
_, status = os.waitpid(child, 0)
sys.exit(os.waitstatus_to_exitcode(status))
