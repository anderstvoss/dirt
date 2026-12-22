# Git adapter

`dirt-git` publishes, verifies and restores independent Linux captures in bare
Git repositories. It requires Git 2.43 or later and checks the version when
opening a repository. `init` and `open` default to `/usr/bin/git`.
Use `init_with_git` or `open_with_git` to select a different absolute
executable. The adapter canonicalizes it, prepends its directory to a minimal
PATH, and sets GIT_EXEC_PATH from that installation's `git --exec-path`. The
installation supplies the helpers for HTTPS, direct targets and disposable
verification repositories. Newly initialized stores use SHA-1 Git object IDs
for forge compatibility. The record, bundles and payloads carry dirt's
independent SHA-256 integrity checks.

The complete commit uses the same level-2 paths and metadata bytes as Restic.
The recovery README has a Git-specific introduction and the same Python rebuild
script. The shared layout and materializer live in
[dirt-backend](../dirt-backend/README.md). Git owns commit, tree, ref and blob
access.

## Coordinator binding

Use `dirt_git::GitDestination` as a `dirt_backend::RepositoryBackend` in
the coordinator's repository map. It borrows an open bare repository and
takes explicitly supplied transfer targets. For a new registry-backed
publication, supply an empty transfer map. The adapter owns the Git
checkpoint sequence and the codec for its legacy v2 and v3 recovery data.

The coordinator passes a verified seal digest with each publication.
A conflicting capture ID is an integrity error. Cancellation checks for
the record ref, including an interrupted operation that has already written
it. An unpublished capture ref can be removed through the exact orphan path.

The coordinator supplies operation scratch. Git stages outbound objects
there and releases them before native readback. A direct transfer releases
the extracted source tree before reading back the target tree. Durable
placement comes from the repository's complete ref and record ref.

Restore returns a `FidelityReport`. It records native verification and the
target tree's byte and filesystem fidelity independently of the original
capture's declared coverage. An error exposes the report available at
failure through `fidelity_report()`.

## Stored fields

| Field | Value and check |
| --- | --- |
| Commit headers | Exactly `tree`, `author` and `committer`, in that order. Both identities are `dirt <DATASET@dirt.invalid>`. Both dates are the record's `captured` seconds with `+0000`. There are no parent, encoding or signature headers. |
| Commit message | Exact canonical bytes from `meta/record`, including its final LF. |
| Complete tree | `data/HH/SHA256` contains one blob per nonempty digest. `meta/` contains `record`, `record.digest`, `filesystem`, optional `capture` and `README`. Tree entries use only mode `040000` and blobs only `100644`. The filesystem bundle supplies original paths and metadata. |
| Marker tree | `meta/record` and `meta/record.digest`, with the same record bytes as the complete commit. Markers alone support catalog rebuild and ancestry lookup. |
| Refs | Only `refs/dirt/datasets/DATASET/captures/CAPTURE` and `refs/dirt/datasets/DATASET/records/CAPTURE` are written. IDs must agree with the record. Foreign refs, tags and notes remain caller-owned. An unexpected name or symbolic ref under the dirt namespace is corruption. |
| Config and side files | Init writes Git's bare repository config and unborn `HEAD` from fixed arguments and an empty template. Commands clear inherited environment and use a neutral home, UTC, fixed identity, disabled local hooks, and disabled auto maintenance. No remote or credential config is written. Dirt ref updates disable reflogs and refuse existing dirt reflogs. Fetch leaves no `FETCH_HEAD` or `ORIG_HEAD`. Git may rewrite `packed-refs` when deleting a previously packed dirt ref. Old OID checks constrain every ref deletion. |
| Loose objects, packs and indexes | Direct transfers write loose Git objects using the same plumbing as primary publication. SSH and HTTPS use native pack negotiation and may leave Git pack, index and reverse-index files. Git may supply object reuse and compression. |
| Interrupted network receive | A stock SSH or HTTPS receiver can leave a `.keep` text file with its **server** hostname and process ID if `receive-pack` dies. This is the owner's accepted receiver-side residual. Local paths, mounts and `file://` go through direct writes, so that receive path is absent. |

The adapter rejects pre-epoch capture times before writing objects. It checks
bundle framing and digests, record identity, native headers and mode, exact
tree contents, and the length and content digest of every payload before
publishing the record marker. Restore uses private sibling staging and installs
through a no-replace rename. All file metadata comes from the filesystem
bundle. FIFOs and devices appear only in that bundle. The restore continues
after device creation returns `EPERM` and reports each denied path as
`DeviceNotRestored` with `Verification::Partial`. The shared materializer
uses `linux.data` to reconstruct and verify recorded logical holes.
`restore_capture_with_allocation` accepts `SparsePolicy::Dense` to write all
bytes of mapped files and return the resulting allocation comparison in
filesystem fidelity. Legacy manifests leave allocation unspecified.

## Destinations and transfers

Supply a direct filesystem path, an absolute `file://` URL, or an explicit
`ssh://` or `https://` URL. Direct paths use the same bare repository driver
for both repositories and rehash the selected source objects in the target.
They verify the target's complete commit before installing its record marker.
A mounted target must provide the filesystem locking, atomic rename and
directory sync semantics used by the driver. The direct transfer was exercised
on ext4.

SSH and HTTPS transfer one explicit refspec and disable tags in every request.
The sender verifies the remote complete object in a fresh disposable repository
before pushing the marker. It then fetches and checks that marker. SSH callers
can pass a trusted `Remote.ssh_command` with an explicit identity and
known-hosts file. For OpenSSH, `-F /dev/null`, `IdentitiesOnly=yes`, and
`IdentityAgent=none` make the selected credentials explicit. The cleared
environment removes SSH_AUTH_SOCK, SSH_AGENT_PID, and askpass variables.

HTTPS callers can supply a trusted `Remote.credential_helper`. An absolute
helper with its own credential-file configuration can work with the neutral
home and minimal PATH. Ambient environment tokens, default per-user Git
config, and session-bus variables are absent. Keyring-backed helpers that
require the caller's desktop session bus cannot rely on that session.
Use Git's trusted CA configuration for the remote certificate. The TLS
fixture keeps verification enabled and supplies a scratch CA through a
selected Git wrapper. The adapter passes credentials only to transport
processes. Remote-side hooks, policy and maintenance remain under the
server operator's control. Configure remote bare repositories to leave reflogs disabled for the
dirt namespace. The native push protocol leaves server ref-log policy to the
receiver.

The Linux opt-in tests use a high-port OpenSSH server with scratch keys
and a Python standard-library TLS server running Git's smart HTTP backend.
They cover authenticated push, readback and fetch. The HTTPS crash fixture
kills the server receiver with a prepared ref transaction and checks the exact
server PID and hostname in its surviving .keep file. `DIRT_TEST_REQUIRE`
accepts `ssh` and `https`. To use an archive-extracted OpenSSH server, set
DIRT_TEST_SSHD to its absolute binary path.

The privacy tests scan objects after decoding them through Git, including
packed objects. They read side files such as reflogs and pack .keep files
directly. Names shorter than eight bytes are checked as delimited tokens in
text side files. Crash tests use a random synthetic UTS hostname on runners
with private namespace support.

## Publication and recovery

| Durable local phase | Required evidence |
| --- | --- |
| Intent | Capture, bound bare repository, and destination fingerprints. |
| Complete commit | Journaled Git object ID. Reconstruct or rediscover the same deterministic commit if interrupted. |
| Capture ref | The exact complete ref was installed using a compare-and-swap from absence. |
| Verified | Readback and the level-2 and native checks passed. |
| Record ref | The verified record-only commit was published. |
| Direct written or pushed | One entry for each configured target after verification, with distinct direct and network journal phases. |
| Indexed | The local published index records both OIDs and the bound configuration. |
| Done | Publication completed and private working data was removed. |

A capture ref without its marker is an unpublished candidate. A marker without
a capture ref is reported separately. Resume re-verifies the capture and repairs
publication when possible. Orphan cleanup and published deletion require the
exact authorized object IDs. The owner runs Git maintenance to reclaim
unreachable objects.

The local coordinator takes the same per-capture destination lock as Restic.
The Git driver holds an advisory repository directory lock while changing refs.
The native ref transaction inherits that lock through the open file description.
Only clear a stale lock for an exact dirt capture while holding this lock and
after the owner has ruled out independent Git writers to those refs. Packed-ref
maintenance and foreign ref locks belong to the repository owner.

## Recover without dirt

Select a complete ref under `refs/dirt/datasets/DATASET/captures/CAPTURE`. Read
its `meta/README` with `git cat-file blob "$ref:meta/README"`, extract that one
ref into empty private scratch with `git archive`, and follow the embedded
Python script. It validates the record, bundles and blobs before rebuilding
the filesystem. Use a fresh destination. Run the script on a trusted capture
and review the reported metadata application failures and device skips.
The script recreates FIFOs and reports a partial restore after device
creation returns `EPERM`.

Git stores extended attribute payloads in the existing digest-sharded
layout and verifies them without interpreting their keys. Restore checks
critical attribute compatibility before staging.
