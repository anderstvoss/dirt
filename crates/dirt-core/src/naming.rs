//! Read-only name compatibility checks against selected target naming rules.
//!
//! ASCII folding with UTF-8 validation approximates some exFAT name constraints.
//! The checker covers only the rules it exposes; it cannot establish that a
//! target filesystem will accept a name.

use std::collections::BTreeMap;

use crate::manifest::{EntryPath, Manifest};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum NameComparison {
    #[default]
    ExactBytes,
    AsciiCaseInsensitive,
    /// Requires Unicode case folding and normalization, which this checker cannot evaluate.
    UnicodeCasefoldNormalization,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NamingRules {
    pub comparison: NameComparison,
    pub require_utf8: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NameProblem<'a> {
    UnsupportedCheck(NameComparison),
    InvalidUtf8 { path: &'a EntryPath },
    Collision { paths: Vec<&'a EntryPath> },
}

impl<'a> NameProblem<'a> {
    fn first_path(&self) -> Option<&'a EntryPath> {
        match self {
            Self::UnsupportedCheck(_) => None,
            Self::InvalidUtf8 { path } => Some(path),
            Self::Collision { paths } => paths.first().copied(),
        }
    }
}

/// Reports every detectable issue, preserving the manifest. An unsupported
/// comparison is reported first, and UTF-8 validation still runs if requested.
/// Path findings are ordered by their first raw path, with UTF-8 errors first
/// when both findings begin at the same path. Collision members use raw order.
#[must_use]
pub fn check_names(manifest: &Manifest, rules: NamingRules) -> Vec<NameProblem<'_>> {
    let mut problems = Vec::new();
    if rules.comparison == NameComparison::UnicodeCasefoldNormalization {
        problems.push(NameProblem::UnsupportedCheck(rules.comparison));
    }
    let mut siblings = BTreeMap::<_, Vec<_>>::new();
    for entry in manifest.entries() {
        let (name, parent) = entry.path.name_and_parent();
        if rules.require_utf8 && str::from_utf8(name).is_err() {
            problems.push(NameProblem::InvalidUtf8 { path: &entry.path });
        }
        if rules.comparison == NameComparison::AsciiCaseInsensitive {
            siblings
                .entry((parent, name.to_ascii_lowercase()))
                .or_default()
                .push(&entry.path);
        }
    }
    for paths in siblings.into_values().filter(|paths| paths.len() > 1) {
        problems.push(NameProblem::Collision { paths });
    }
    problems.sort_by_key(NameProblem::first_path);
    problems
}

#[cfg(test)]
mod tests;
