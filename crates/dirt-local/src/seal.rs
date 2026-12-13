use std::{
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
};

use dirt_backend::{CaptureKey, CaptureSeal, SealDigest, SealedCapture};
use dirt_capture::{Options, PayloadSpool};
use dirt_core::{graph::CaptureRecord, identity::CaptureId, naming::NameComparison};
use dirt_store::{Capture, Store};

use crate::{Error, Local, journal};

pub(super) fn capture_dir(store: &Store, id: CaptureId) -> Result<PathBuf, Error> {
    let payload = store.payload_dir(id);
    Ok(payload
        .parent()
        .ok_or(io::Error::from(io::ErrorKind::InvalidInput))?
        .to_owned())
}

pub(super) fn write_seal(dir: &Path, seal: &CaptureSeal) -> Result<(), Error> {
    journal::replace(dir, "seal", "seal", |file| file.write_all(seal.bytes()))
}

pub(super) fn check_seal(
    store: &Store,
    stored: &Capture,
    expected: Option<&SealDigest>,
) -> Result<CaptureSeal, Error> {
    let id = stored.record.id();
    let seal = CaptureSeal::new(&stored.record, &stored.filesystem, stored.capture.as_ref())?;
    let dir = capture_dir(store, id)?;
    match fs::read(dir.join("seal")) {
        Ok(bytes) if bytes == seal.bytes() => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound && expected.is_none() => {
            // Old installations already retained canonical objects. Only
            // adopt a seal after verifying that those objects are complete.
            seal.verify_payloads(id, &PayloadSpool::retained(store.payload_dir(id)))?;
            write_seal(&dir, &seal)?;
        }
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
        _ => return Err(Error::CaptureMismatch(id)),
    }
    if expected.is_some_and(|expected| seal.digest() != *expected) {
        return Err(Error::CaptureMismatch(id));
    }
    Ok(seal)
}

impl Local<'_> {
    pub(super) fn capture_seal_for_publication(
        &self,
        key: CaptureKey,
    ) -> Result<Option<SealDigest>, Error> {
        let log = journal::Journal::lock(&self.root)?.read()?;
        let op = log.operations.values().find(|op| {
            op.capture == key.capture && matches!(op.intent, crate::Intent::Capture { .. })
        });
        match op {
            Some(op) if op.phase() != &crate::Phase::Done => Err(Error::PendingOperation(op.id)),
            Some(op) => Ok(op.seal().cloned()),
            None => Ok(None),
        }
    }

    pub(super) fn bind_restore_objects(
        &self,
        record: &CaptureRecord,
        checked: &dirt_capture::level2::CheckedParts,
    ) -> Result<SealDigest, Error> {
        let native =
            CaptureSeal::new(record, &checked.filesystem, checked.capture.as_ref())?.digest();
        match self.store.get_record(record.id()) {
            Ok(stored) if stored != *record => return Err(Error::CaptureMismatch(record.id())),
            Ok(_) => {}
            Err(dirt_store::StoreError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let log = journal::Journal::lock(&self.root)?.read()?;
        if let Some(expected) = log
            .operations
            .values()
            .find(|op| {
                op.capture == record.id() && matches!(op.intent, crate::Intent::Capture { .. })
            })
            .and_then(crate::Operation::seal)
            && *expected != native
        {
            return Err(Error::CaptureMismatch(record.id()));
        }
        Ok(native)
    }

    pub(super) fn publication_input(
        &self,
        key: CaptureKey,
        expected: Option<&SealDigest>,
    ) -> Result<SealedCapture, Error> {
        let stored = self.store.get_capture(key.capture)?;
        if stored.record.dataset() != key.dataset {
            return Err(Error::CaptureMismatch(key.capture));
        }
        let seal = check_seal(&self.store, &stored, expected)?;
        Ok(SealedCapture {
            record: stored.record,
            filesystem: stored.filesystem,
            capture: stored.capture,
            spool: PayloadSpool::retained(self.store.payload_dir(key.capture)),
            expected: seal.digest(),
        })
    }
}

pub(super) fn attempt_context(parents: &[CaptureId], options: &Options) -> String {
    use std::fmt::Write as _;
    let names = match options.names.comparison {
        NameComparison::ExactBytes => "exact-bytes",
        NameComparison::AsciiCaseInsensitive => "ascii-case-insensitive",
        NameComparison::UnicodeCasefoldNormalization => "unicode-casefold-normalization",
    };
    let mut context = format!(
        "retries {}\nnames {names} {}\nparents",
        options.retries, options.names.require_utf8
    );
    for parent in parents {
        let _ = write!(context, " {parent}");
    }
    context.push('\n');
    for path in options.exclusions.paths() {
        let _ = writeln!(
            context,
            "exclude {}",
            journal::hex(&path.components().join(&b'/'))
        );
    }
    context
}

pub(super) fn attempt_times(report: &dirt_capture::CaptureReport, accepted: bool) -> String {
    use std::fmt::Write as _;
    let mut text = format!("acquisition-succeeded {accepted}\n");
    for attempt in &report.attempts {
        let _ = writeln!(
            text,
            "acquisition {}.{:09} {}.{:09}",
            attempt.started.seconds,
            attempt.started.nanoseconds,
            attempt.finished.seconds,
            attempt.finished.nanoseconds,
        );
    }
    text
}

pub(super) fn matches_reservation(record: &CaptureRecord, op: &crate::Operation) -> bool {
    let crate::Intent::Capture { start, .. } = op.intent else {
        return false;
    };
    record.id() == op.capture
        && record.dataset() == op.dataset
        && record.captured() == start.captured()
}
