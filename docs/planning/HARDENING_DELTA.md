# Hardening comparison

Default branches inspected on December 7, 2026. All four used `main`.

| Source | Observed revision |
| --- | --- |
| Hardened baseline | `4895a9a63dec89f8f29f82d0b02e4e564c65d2a3` |
| VirtualGamepad | `10560263f575f2b0838960ae200079110f395fce` |
| GamepadCapture | `51e4ac3385516553e4564462e252881b4e36b6aa` |
| Web Controller | `4f09b47d7333f4e812571744c0b3d9a5a2040a3e` |

The baseline files retain attribution and the upstream license text. Dirt did
not import history, generated Python bytecode or controller implementation.

| Control | Hardened baseline | VirtualGamepad | GamepadCapture | Web Controller | Dirt | Rationale | Validation |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Action pins and token scope | SHA pins, job-specific token permissions, credential-free checkout | Newer runner, Cargo Deny, dependency review and Scorecard pins | Pinned actions and isolated jobs | Baseline lineage and pinned actions | Adopt reviewed VirtualGamepad pins, read-only base and scoped writers | Limit change and token exposure | Actionlint, validate pins and observe hosted jobs |
| Network and Windows TLS | Linux allowlists, audit mode elsewhere, bounded fetch retries | #221 established 20/40-second delays; #266 fixed pre-step egress behavior | Native core jobs without equivalent allowlists | Baseline retries and audit behavior | Block on Linux jobs with established endpoint lists; audit on Windows/macOS and Scorecard; three Windows fetch attempts | Preserve certificate revocation and accommodate pre-step behavior | Public native matrix |
| Rust toolchain, lock and unsafe | 1.95.0 plus declared/tested MSRV model | Same active pin with platform checks | 1.95.0; ARM64 Linux job | 1.95.0 and MSRV gate | 1.95.0 CLI/CI pin, committed lock, workspace forbid unsafe; no MSRV yet | Contract and implementation in early development | Format, check, lint and test locked workspace |
| Native test matrix | Linux/macOS/Windows | Multi-OS plus cross-target checks | Proves native Ubuntu ARM64 job pattern | Desktop jobs and web-specific checks | Five desktop runner labels and lock-based build/test | Cover requested native architectures | Inspect public jobs and actual native host triples |
| CodeQL | Rust plus Actions, staged SARIF | #185 stages both analyses before upload to address neutral status | Simpler matrix and required context | Staged SARIF | Separate language jobs and upload after both; confirm emitted contexts | Preserve comparison coverage and avoid permanently neutral required checks | Hosted PR check and code-scanning status |
| Secrets and disclosure | Pinned Gitleaks, deep scan, history guard, branch/tag/PR coverage across jobs | Custom fixture and research guards | Gitleaks workflow | Baseline history guard | Dedicated checksum-pinned binary in CI, scan branches, tags and PR heads, validate every historical path/blob pair, staged index and noreply identities | Apply file rules to historical paths and keep diagnostics local/redacted | Stage, tree, local history and remote mirror scans |
| Hooks, Ruff and ignore rules | Executable wrappers, hash-locked Python install, Ruff and artifact rules | Updated hash pins and local Git environment handling | Governance guidance; no equivalent tracked wrappers in default tree | Template-style wrappers and Python policy | Adopt newer lock, Ruff for both trees and committed stages; exclude generated output | Secure tool setup and reproducible local policy | Lock install, both stages, Ruff and guard unit tests |
| Dependency policy | Cargo Audit/Deny and PR dependency review | Updates reviewed in #437/#459 | Audit pin and native package checks | Template Cargo gates | Same gates, locked install for Audit, PR-only dependency review | Restrict dependencies and detect advisories | Local Audit/Deny and active PR |
| CycloneDX | Root artifact path for single crate | #37 fixes per-member paths | SBOM workflow using Anchore | Template source | Pinned generator and per-crate artifact paths | Actual workspace layout | Generate locally and download hosted artifact |
| Scorecard | Public push/schedule and publication | Newer pin | Fixed supported action pin | Scorecard badge and template workflow | Reviewed pin and dedicated job permissions | Preserve OIDC/JWT workflow constraints | Observe hosted and external result |
| Ownership and updates | CODEOWNERS and Cargo/Actions/Python updates | Sensitive-path ownership and release tag rules | Owner file, alerts/rules observed separately | Similar ownership, active release tag rules | Owner declaration and Dependabot config; apply protections after measuring checks | Avoid stale check names and reviewer deadlocks | Review active rules and exercise validation PR |
| Contributor and security guidance | Setup, checklist, policy and contributor docs | Evidence and fixture rigor in agent docs | Reviewable stage gates and tests | Operational setup and boundaries | dirt-specific setup, security, lab and agent instructions | Limit unsafe or out-of-scope experiments | Review tracked files and actual gate outcomes |

Hosted reference settings were read separately. VirtualGamepad and Web Controller
had linear-history main protection and active release-tag rules; GamepadCapture
had four required checks, no returned release ruleset and no linear-history
requirement. All references returned read-only default workflow tokens with
Actions PR approvals disabled. The private blueprint's ruleset and protection
endpoints responded with a plan/visibility restriction. Reference protection
contexts are observations, not dirt configuration.
