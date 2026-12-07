"""Disclosure scan over every file version and commit identity reachable from any ref.

Making a repository public publishes its whole history, including every branch,
tag and pull-request head, so a scan of the checked-out tree is not enough. This
applies the same content patterns as the pre-commit blockers to every distinct
historical file version, and reports commit author or committer emails that are
not GitHub or bot noreply addresses.

Usage:
    python scripts/history_guard.py [--identities fail|warn|off] [REF ...]

With no REF it scans `--all` (every local branch, tag, remote ref, and any
pull-request heads fetched into refs/). Exit status is 1 when any content
problem is found, or when an identity problem is found with `--identities fail`.
"""

import argparse
import os
import re
import subprocess
import sys
from pathlib import Path

# Kept in step with the pygrep blockers in .pre-commit-config.yaml, plus
# MAC-shaped hardware addresses, which a tree-only hook set does not catch.
PATTERNS = [
    ('local machine path', re.compile(
        r'(/Users/|/home/[^/\s]+/|/mnt/[A-Za-z]/Users/|[A-Za-z]:\\Users\\|[A-Za-z]:/Users/)')),
    ('ssh config or token', re.compile(
        r'(\bHostName\s+\S+|\bIdentityFile\s+|github_pat_[A-Za-z0-9_]{20,}|\bgh[pousr]_[A-Za-z0-9_]{20,})')),
    ('private key', re.compile(r'-----BEGIN [A-Z ]*PRIVATE KEY-----')),
    ('private storage URI', re.compile(
        r'\b(s3|gs|gcs|azure|wasbs?|abfss?|oss)://[A-Za-z0-9._-]+')),
    ('private network target', re.compile(
        r'\b(host\.docker\.internal|127\.0\.0\.1|10\.\d{1,3}\.\d{1,3}\.\d{1,3}'
        r'|192\.168\.\d{1,3}\.\d{1,3}|172\.(1[6-9]|2\d|3[01])\.\d{1,3}\.\d{1,3})\b')),
    ('MAC or Bluetooth address', re.compile(r'\b(?:[0-9A-Fa-f]{2}[:-]){5}[0-9A-Fa-f]{2}\b')),
]

# Files that must spell the patterns out to enforce them.
SKIP_PATHS = {
    '.pre-commit-config.yaml',
    '.githooks/pre-push',
    'scripts/history_guard.py',
    'scripts/tests/test_history_guard.py',
}

NOREPLY_SUFFIXES = ('@users.noreply.github.com',)
NOREPLY_ADDRESSES = {'noreply@github.com', 'noreply@anthropic.com'}


def git(root, *args, data=None):
    return subprocess.run(['git', '-C', str(root), *args], input=data, check=True,
                          capture_output=True).stdout


def content_problems(path, data):
    """Return disclosure problems for one file version."""
    filename = path.rsplit('/', 1)[-1]
    if ((filename.startswith('.env') and filename != '.env.example')
            or re.search(r'id_(rsa|ecdsa|ed25519|dsa)|credentials?|secrets?', filename, re.I)
            or re.search(r'\.(pem|key|p12|log|dump|trace|sqlite|db|tar|gz|zip|7z|rar|bin|exe|dll|so|dylib|py[co])$', filename, re.I)):
        return [f'{path}: blocked filename']
    if len(data) > 500 * 1024 or b'\0' in data:
        return [f'{path}: binary or oversized file']
    if path in SKIP_PATHS:
        return []
    text = data.decode('utf-8', errors='replace')
    problems = []
    for label, pattern in PATTERNS:
        for number, line in enumerate(text.splitlines(), 1):
            if pattern.search(line):
                problems.append(f'{path}:{number}: {label}')
                break
    return problems


def blobs(root, refs):
    """Yield each historical path and blob pair, including moved files."""
    trees = set(git(root, 'log', '--format=%T', *refs).splitlines())
    entries = set()
    for tree in sorted(trees):
        for entry in git(root, 'ls-tree', '-rz', tree.decode()).split(b'\0'):
            if entry:
                metadata, path = entry.split(b'\t', 1)
                _, kind, sha = metadata.split()
                if kind == b'blob':
                    entries.add((os.fsdecode(path), sha.decode()))
    return sorted(entries)


def content_scan(root, refs):
    problems = []
    for path, sha in blobs(root, refs):
        data = git(root, 'cat-file', 'blob', sha)
        problems.extend(p + f' (blob {sha[:12]})' for p in content_problems(path, data))
    return problems


def index_scan(root):
    """Scan staged file contents regardless of the current working tree."""
    problems = []
    for entry in git(root, 'ls-files', '-sz').split(b'\0'):
        if entry:
            metadata, path = entry.split(b'\t', 1)
            mode, sha, stage = metadata.split()
            if stage != b'0' or mode == b'160000':
                problems.append(f'{os.fsdecode(path)}: unresolved entry or submodule')
            else:
                data = git(root, 'cat-file', 'blob', sha.decode())
                problems.extend(content_problems(os.fsdecode(path), data))
    return problems


def identity_scan(root, refs):
    commits = {}
    log = git(root, 'log', '--format=%h%x00%ae%x00%ce', *refs).decode()
    for line in log.splitlines():
        commit, author, committer = line.split('\0')
        for email in {author, committer}:
            if email not in NOREPLY_ADDRESSES and not email.endswith(NOREPLY_SUFFIXES):
                commits.setdefault(email, []).append(commit)
    return [f'commit email {email} in {len(ids)} commit(s): {" ".join(sorted(ids))}'
            for email, ids in sorted(commits.items())]


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument('--identities', choices=('fail', 'warn', 'off'), default='fail')
    parser.add_argument('--root', default='.')
    parser.add_argument('--index', action='store_true')
    parser.add_argument('refs', nargs='*')
    args = parser.parse_args(argv)
    root = Path(args.root)
    refs = args.refs or ['--all']

    status = 0
    problems = index_scan(root) if args.index else content_scan(root, refs)
    for problem in problems:
        print(f'ERROR: {problem}')
        status = 1
    if not args.index and args.identities != 'off':
        for problem in identity_scan(root, refs):
            level = 'ERROR' if args.identities == 'fail' else 'WARNING'
            print(f'{level}: {problem}')
            if args.identities == 'fail':
                status = 1
    if status:
        print('Use a GitHub noreply identity (git config user.email '
              '<id>+<login>@users.noreply.github.com) and rewrite affected history '
              'before the repository is public.', file=sys.stderr)
    else:
        scope = 'staged files' if args.index else 'reachable history'
        print(f'history guard: no disclosure problems in {scope}')
    return status


if __name__ == '__main__':
    sys.exit(main())
