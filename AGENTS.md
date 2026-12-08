# Working on dirt

- Use `dirt` as the project name in prose and branding; `Dirt` is acceptable
  at sentence starts and in title-case headings. The expansion remains
  DIrectory Revision Tree. Preserve case-sensitive identifiers, paths,
  environment variables and verbatim historical references.

- Keep changes small and independently reviewable. Use branches and pull
  requests after the bootstrap. Merge only with owner authorization.
- Add a regression test for every corrected defect.
- Use synthetic or sanitized fixtures. Run destructive experiments only in
  identified runner-created directories. Real directories and production
  repositories are outside the lab.
- Keep bulk data, experiment logs and raw host results outside the checkout.
  Review sanitized findings before sharing them.
- Distinguish implemented, experimentally validated and planned capabilities.
  Record workload, versions, method and evidence for performance claims.
- Justify dependencies and maintain locked builds. Portable Rust forbids unsafe.
- Report backend limitations and reject or explicitly authorize fidelity loss.
  Preserve the distinction between filesystem content and metadata.
- Security control changes require explicit review before any weakening.
- Run formatting, checks, Clippy, tests and the disclosure gates on changed code.
  Follow the repository setup procedure for complete validation.
