# Experiment methodology

On native Linux install the distribution's Git, Restic, GNU Time and ACL tools.
Debian package names are `git restic time acl`. The first run used Python 3.13,
Git 2.47.3, Restic 0.18.0 and GNU Time 1.9. Hyperfine, jq, attr and rsync are
useful for follow-up work and are optional for the runner.

```sh
python3 experiments/run.py --lab-root "$HOME/dirt-lab/runs" --experiment all
python3 -m unittest discover -v -s experiments/tests
```

Select `E01`, `E02` or `E03` to run one profile. Use `--time` for GNU Time
outside the default path and add the local Restic executable to `PATH` if
necessary. Allocate an external directory dedicated to lab runs. The runner
locks that root, creates private uniquely named run directories and does no
tree cleanup. It checks a conservative per-case reservation against 1 GiB per
dataset, 10 GiB combined storage under the run root and 15 GiB free space.
Those checks estimate usage before the case. They do not impose a filesystem
quota or reserve blocks against other applications. Run benchmarks sequentially.

The synthetic payload uses seed 701 and identical generation rules for both
backends. E02 holds 16 MiB constant across counts and 16 files constant across
16/32 MiB totals. E03 XORs 4096 bytes in one block or in 64 separate blocks,
using pseudorandom and repeated-byte inputs. E01 adds exact mode, mtime,
symlink, hardlink, xattr, ACL, sparse, empty-directory, deletion and rename
fixtures. Same-owner observations do not establish restoration of foreign
ownership. The lab manifest covers descendants and excludes root-directory
metadata. Sparse comparison uses allocated versus logical bytes as its
indicator. It does not verify exact hole extents.

The runner records initial, unchanged and modified capture, clean restoration,
and separate maintenance or repository check phases. Overlay checks use an
already restored target with both stale and unrelated files. Git uses its
disposable index to materialize current tracked entries. Restic tests its
default overlay policy and explicit deletion inside the lab. The verification
reads restored content separately from timed commands. Capture timings sum
sequential subprocess wall and CPU time and use the maximum subprocess RSS.
Apparent and allocated sizes include repository directory entries and use
512-byte units for reported filesystem allocation. Git automatic packing is
disabled during captures and an explicit GC follows; Restic runs a repository
check after capture and restore, with no prune. Compression, deduplication,
encryption and packing effects are not isolated by this smoke profile.

Runs use ordinary OS cache conditions. Restic's own cache is off. In the historical bootstrap run, Git always
ran before Restic in a case. A substantive benchmark needs five or more
repetitions, controlled or balanced order, comparable maintenance states and
a specified cache protocol. Each run produces JSON and CSV, per-case fixture
metadata and restore comparisons. Keep those raw files local. The results
schema is [version 1](../../experiments/schemas/results-v1.json).

## Phase 0 extension

The original `all` selector still runs E01–E03 and emits v1 JSON and CSV.
The runner now alternates Git and Restic order by workload and repetition.
Use the separate selector for [v2 JSON](../../experiments/schemas/results-v2.json)
and per-case native artifacts.

```sh
python3 experiments/run.py --lab-root "$HOME/dirt-lab/phase0" --experiment phase0 --repetitions 5
python3 experiments/run.py --lab-root "$HOME/dirt-lab/phase0" --experiment phase0 --case transactions
python3 experiments/run.py --help
```

The extension also uses `b3sum`, `sha256sum`, `findmnt`, `flock`,
`prlimit`, and GNU file utilities. On Debian use `b3sum util-linux coreutils`
in addition to the earlier packages. The environment probe reports `findmnt`
filesystem type and options separately from the legacy GNU `stat -f` label
(which groups ext2/3/4). Use an unprivileged account to exercise read denial.
Native commands run with a private HOME and a 120-second timeout. Phase 0
layout and failure commands that modify a repository receive only paths
created by that case inside the run. Native artifacts and generated Restic
access files stay in the run directory.

Schema v2 stores named subcases, workload summaries, command measurements,
statuses, expected and observed classifications, and limitations. Restore
comparisons include per-entry differences when relevant. Native command
timings include process startup and exclude independent readback unless
readback is the named command. Storage deltas compare allocated blocks before
and after a phase. They cannot resolve peak allocation or physical sharing
between link names. Start with a dedicated empty root, run suites
sequentially, and retain the results and the recorded source commit together.
