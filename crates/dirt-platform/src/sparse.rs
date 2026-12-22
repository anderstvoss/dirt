//! Linux logical data ranges for an already opened regular file.

use std::{fs::File, io, ops::Range, path::Path};

use rustix::{
    fs::{self, Mode, OFlags, SeekFrom},
    io::Errno,
};

use crate::{Field, PlatformError, filesystem_error};

pub(crate) fn next_range(
    file: &File,
    path: &Path,
    position: u64,
    size: u64,
) -> Result<Option<Range<u64>>, PlatformError> {
    let error = |source: Errno| match source {
        Errno::INVAL | Errno::OPNOTSUPP | Errno::NOSYS => PlatformError::SparseExtentsUnavailable {
            path: path.to_owned(),
            source: source.into(),
        },
        _ => filesystem_error("seek extent", path, Field::Content, source),
    };
    let start = match fs::seek(file, SeekFrom::Data(position)) {
        Err(Errno::NXIO) => return Ok(None),
        result => result.map_err(error)?,
    };
    let end = fs::seek(file, SeekFrom::Hole(start)).map_err(error)?;
    if start < position || end <= start || end > size {
        return Err(PlatformError::ChangedEntry {
            path: path.to_owned(),
        });
    }
    Ok(Some(start..end))
}

/// Observes a regular file's logical data ranges. An unsupported query returns
/// `None`. An empty set of ranges describes a file with no observed data.
/// The descriptor's position is left unspecified.
///
/// # Errors
/// Returns an error for failed or inconsistent queries.
pub fn data_ranges(
    file: &File,
    path: &Path,
    size: u64,
) -> Result<Option<Vec<Range<u64>>>, PlatformError> {
    let mut ranges = Vec::<Range<u64>>::new();
    let mut position = 0;
    while position < size {
        match next_range(file, path, position, size) {
            Ok(Some(range)) => {
                position = range.end;
                if let Some(prior) = ranges.last_mut().filter(|prior| prior.end == range.start) {
                    prior.end = range.end;
                } else {
                    ranges.push(range);
                }
            }
            Ok(None) => break,
            Err(PlatformError::SparseExtentsUnavailable { .. }) => return Ok(None),
            Err(error) => return Err(error),
        }
    }
    Ok(Some(ranges))
}

/// Observes ranges on a private staged or installed regular file.
///
/// # Errors
/// Returns an error when the file cannot be opened or queried.
pub fn data_ranges_at(path: &Path, size: u64) -> Result<Option<Vec<Range<u64>>>, PlatformError> {
    let file = fs::open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map(File::from)
    .map_err(|error| {
        filesystem_error(
            "open file for extent verification",
            path,
            Field::Content,
            error,
        )
    })?;
    let metadata = file.metadata().map_err(|error| {
        filesystem_error(
            "stat file for extent verification",
            path,
            Field::Content,
            error,
        )
    })?;
    if !metadata.is_file() || metadata.len() != size {
        return Err(PlatformError::ChangedEntry {
            path: path.to_owned(),
        });
    }
    data_ranges(&file, path, size)
}

/// Writes the selected ranges of a verified logical payload into a new file.
/// A full range forces dense writes. Gaps in the supplied ranges stay unwritten.
///
/// # Errors
/// Returns an error when the paths cannot be opened or a range cannot be copied.
pub fn write_ranges(
    source: &Path,
    destination: &Path,
    size: u64,
    ranges: &[Range<u64>],
) -> Result<(), PlatformError> {
    use io::{Read as _, Seek as _, Write as _};
    let input_error = |error| filesystem_error("read data range", source, Field::Content, error);
    let output_error =
        |error| filesystem_error("write data range", destination, Field::Content, error);
    let mut input = fs::open(
        source,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map(File::from)
    .map_err(|error| input_error(error.into()))?;
    let mut output = fs::open(
        destination,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )
    .map(File::from)
    .map_err(|error| output_error(error.into()))?;
    let mut buffer = [0; 16_384];
    for range in ranges {
        input
            .seek(io::SeekFrom::Start(range.start))
            .map_err(input_error)?;
        output
            .seek(io::SeekFrom::Start(range.start))
            .map_err(output_error)?;
        let mut remaining = range
            .end
            .checked_sub(range.start)
            .filter(|_| range.end <= size)
            .ok_or_else(|| input_error(io::ErrorKind::InvalidData.into()))?;
        while remaining > 0 {
            let length = usize::try_from(remaining)
                .unwrap_or(usize::MAX)
                .min(buffer.len());
            input
                .read_exact(&mut buffer[..length])
                .map_err(input_error)?;
            output.write_all(&buffer[..length]).map_err(output_error)?;
            remaining -= length as u64;
        }
    }
    output.set_len(size).map_err(output_error)
}
