# Filesystem fidelity matrix

The Phase 0 runner can plan and provision one disposable Linux filesystem
image per invocation. Run it as an ordinary user with authorized noninteractive
sudo for loop attach and detach and for mount and unmount. Use a dedicated,
runner-owned directory outside Git checkouts, with at least 15 GiB of free
host space after reserving the image. On a password-protected sudo account,
run `sudo -v` from the same terminal before starting each profile.

```sh
python3 experiments/run.py --lab-root "$LAB_ROOT" --fs-profile ext4 --repetitions 5 --dry-run
```

Choose `ext4`, `btrfs` or `exfat` and remove `--dry-run` on a provisioned host.
The runner uses E01 (`native-fidelity`) and E12 (`filesystem`). It retains
v2 `results.json` in the external lab root, with the observed filesystem and
mount options in `host.mount_profile`. Keep raw JSON outside the checkout.
If teardown fails, inspect the retained runner directory before retrying.

| Profile | Image | Implemented probes | Observed matrix status |
| --- | ---: | --- | --- |
| ext4 | 256 MiB | Default and per-directory casefold name probes | Unavailable |
| Btrfs | 512 MiB | Reflink without fallback and read-only subvolume snapshot | Unavailable |
| exFAT | 128 MiB | Required Unix metadata rejection and separate portable byte control | Unavailable |

No matrix images were mounted on the Debian 13.8 arm64 host with kernel
6.12.118. The process had `NoNewPrivs` enabled and `sudo -n true` failed.
The [earlier ext4 results](PHASE0.md) cover an existing mount with Git 2.47.3
and Restic 0.18.0. The intended next run uses checksum-verified Restic 0.20.0.

E12 probes name representation on the source filesystem. Backend round trips
of those names, foreign ownership, root metadata, and alternate streams still
need dedicated coverage. ZFS, NTFS, native APFS and Windows remain untested.
