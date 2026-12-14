//! Independently reported results of a restore.

use dirt_core::{
    manifest::EntryPath,
    provenance::{DeclaredLimit, Provenance},
};

/// Each non-exact outcome carries the reasons that prevented an exact result.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Fidelity<T> {
    Exact,
    Degraded(Vec<T>),
    Unverified(Vec<T>),
    Incompatible(Vec<T>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IntegrityIssue {
    NotChecked,
    /// A native object was missing, corrupt or disagreed with its binding.
    Failed(String),
    /// Verification could not complete.
    Interrupted(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CoverageIssue {
    NoProvenance,
    NotChecked,
    Excluded(EntryPath),
    Declared(DeclaredLimit),
}

pub(crate) fn coverage(provenance: Option<&Provenance>) -> Fidelity<CoverageIssue> {
    let Some(provenance) = provenance else {
        return Fidelity::Unverified(vec![CoverageIssue::NoProvenance]);
    };
    let issues: Vec<_> = provenance
        .exclusions
        .iter()
        .cloned()
        .map(CoverageIssue::Excluded)
        .chain(
            provenance
                .limits
                .iter()
                .cloned()
                .map(CoverageIssue::Declared),
        )
        .collect();
    if issues.is_empty() {
        Fidelity::Exact
    } else {
        Fidelity::Degraded(issues)
    }
}
