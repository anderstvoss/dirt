//! Directory verification for the Linux capture profile.

use std::path::Path;

use dirt_core::manifest::Manifest;

pub use dirt_capture::verify_tree::{
    Difference, Field, PlatformXattrs, Report, Verification, Xattrs,
};

/// Compares a materialized Linux tree with the capture manifest.
///
/// # Errors
/// Returns a typed Restic adapter error if the tree cannot be read.
pub fn verify(
    root: &Path,
    manifest: &Manifest,
    xattrs: &dyn Xattrs,
) -> Result<Report, crate::Error> {
    Ok(dirt_capture::verify_tree::verify(root, manifest, xattrs)?)
}
