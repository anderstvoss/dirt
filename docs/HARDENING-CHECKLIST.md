# Hardening checklist

- [x] Owner confirmed AGPL-3.0-only for DIRT.
- [ ] Confirm project metadata and publication readiness.
- [ ] Review the candidate tree, all ref names and commit and tag identities.
- [ ] Scan candidate working tree, tracked files, all local history and a freshly
  fetched mirror of remote branches, tags and pull request heads.
- [ ] Run both hook stages, locked Rust workspace gates, Cargo Audit and Deny.
- [ ] Review issue text, comments, metadata and planning for disclosure.
- [ ] Verify visibility after publication and run public workflows.
- [ ] Observe CodeQL analyses, upload and code-scanning results, disclosure and
  secret scans, dependency review, Scorecard and CycloneDX artifact.
- [ ] Use emitted unconditional PR contexts to protect main. Keep push-only
  jobs out of required PR checks. Verify reviewer availability before setting
  codeowner requirements and document any plan or owner constraints.
- [ ] Verify secret scanning, push protection, private reports, Dependabot,
  protected release tags, linear history, merge settings and read-only workflow
  defaults without pull request approval access.
- [ ] Exercise protections with a reviewable validation pull request.
