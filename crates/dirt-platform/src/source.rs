//! Metadata and handle operations used by source acquisition.

use dirt_core::manifest::{DeviceKind, Ownership, Timestamp, UnsupportedKind};

#[cfg(target_os = "linux")]
pub use crate::linux::source::{LinuxRoot, Node, Stage};

/// The kind of a source entry, before its content is acquired.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Directory,
    File,
    Symlink,
    Fifo,
    Device {
        kind: DeviceKind,
        major: u32,
        minor: u32,
    },
    Special(UnsupportedKind),
}

/// Change-detection metadata. Atime is omitted because a read may change it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Stamp {
    pub device: u64,
    pub inode: u64,
    pub mount: u64,
    pub links: u64,
    pub kind: Kind,
    pub size: u64,
    pub mode: u32,
    pub mtime: Timestamp,
    pub ctime: Timestamp,
    pub owner: Ownership,
}

/// Raw path components relative to the acquired root. An empty path is the root.
pub type RelativePath = Vec<Vec<u8>>;

/// Resource limit that disabled supplemental change notifications for a scan.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum NotificationLimit {
    NoSpace,
    FileLimit,
    NoMemory,
}
