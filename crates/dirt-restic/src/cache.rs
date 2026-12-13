//! Rebuildable native Restic cache. Only Restic manages its cached objects.
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Clone)]
pub(crate) struct Cache(Option<PathBuf>);

impl Cache {
    pub(crate) fn at(path: PathBuf) -> Self {
        Self(Some(path))
    }

    pub(crate) fn path(&self) -> Option<&Path> {
        self.0.as_deref()
    }

    pub(crate) fn configure(&self, command: &mut Command) {
        match self.path() {
            Some(path) => command.env("RESTIC_CACHE_DIR", path),
            None => command.env_remove("RESTIC_CACHE_DIR").arg("--no-cache"),
        };
    }

    pub(crate) fn resolve(
        restic: Option<&OsStr>,
        xdg: Option<&OsStr>,
        home: Option<&OsStr>,
    ) -> Self {
        let absolute =
            |value: Option<&OsStr>| value.map(PathBuf::from).filter(|path| path.is_absolute());
        Self(
            absolute(restic)
                .or_else(|| absolute(xdg).map(|path| path.join("restic")))
                .or_else(|| absolute(home).map(|path| path.join(".cache/restic"))),
        )
    }
}
