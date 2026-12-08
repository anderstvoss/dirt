# Publication readiness

This document records the private preflight. DIRT subsequently became public,
and [PR #6](https://github.com/anderstvoss/dirt/pull/6) verified the protected
workflow and documented the active controls in [repository setup](../REPO-SETUP.md).

December 7, 2026. GitHub confirmed DIRT is private and its default branch is
`main`. The owner selected AGPL-3.0-only. The licensed bootstrap was pushed to
private `main`. The reference repositories were inspected read-only.

## Pre-publication evidence

| Gate | Result |
| --- | --- |
| License and metadata | Root AGPL text and exact Cargo SPDX ID after owner approval. GitHub recognized GNU AGPLv3. |
| Working tree and staged content | Gitleaks directory scan and staged scan passed. The history guard checked staged file contents and the policy hooks covered paths, sensitive filenames and binary artifacts. |
| Local history, refs and identities | Full-history Gitleaks and disclosure guard passed. Reviewed reachable branches and commit identities; those commits use GitHub noreply. No local release tags. |
| Remote history and refs | The first mirror was empty. A fresh post-push mirror was scanned independently with Gitleaks and the disclosure guard. Recheck the final branch and pull-request head inventory immediately before any visibility change. |
| Hooks and pinned tooling | Installed hash-locked pre-commit dependencies and ran both wrapper stages. Cargo Deny initially blocked the unlicensed scaffold. Both stages passed after the approved license was added. |
| Rust | Format, all-target/all-feature check, Clippy, and workspace test command passed on Linux ARM64. The Rust scaffold has zero unit tests. Cargo Audit and Cargo Deny passed. |
| Python and workflow checks | Disclosure guard and manifest/mutation unit tests passed. Ruff and Actionlint passed. |
| SBOM | Generated a per-crate CycloneDX document locally. Hosted artifact upload remains untested. |
| Recovered planning | Reviewed summaries and evidence for public use. Raw transcripts, private URLs and raw experiment receipts are excluded from tracked docs. |
| Issue disclosures | Removed the private template URL from the current tracking issue. The owner deleted the older revision in GitHub. GitHub's API confirmed the deletion and returned no template reference in the current issue body or remaining edit diffs. |
| Hosted CI and server controls | Core hosted workflows were skipped by the private-repository gates. No equivalent hosted result is claimed for CodeQL, dependency review, Scorecard, native desktop jobs or protections. |

## Public activation sequence

The preflight sequence called for an independent review before changing visibility. Review the
checked-out tree, reachable history, remote mirror, issue and PR
content. Verify the selected visibility only for DIRT. Run the public workflows
on the resulting default branch and a small validation PR. Record actual job
contexts and CodeQL upload/comparison results before configuring requirements.

Apply and verify the GitHub security settings, including secret scanning, push
protection, private vulnerability reporting and Dependabot. Require the observed
always-emitted PR checks, linear history and pull requests on main, protect
release tags and keep read-only workflow defaults with Actions PR approvals
disabled. Check that a codeowner review can be supplied independently. The
repository currently has a single administrator who is also the codeowner.
Document the required reviewer or an owner-approved bypass policy before
enforcing codeowner approval on owner-authored pull requests.

Private main protection and ruleset read endpoints returned HTTP 403 with a
plan/visibility restriction. The default Actions token already read back as
read-only with PR approvals disabled. At the time of the preflight, public activation and hosted
validation remained pending.
