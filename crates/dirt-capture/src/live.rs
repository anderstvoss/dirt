use std::{
    collections::BTreeSet,
    io::{self, Read},
    path::Path,
};

use dirt_core::manifest::Timestamp;
use dirt_platform::{
    PlatformError, XattrRead,
    source::{LinuxRoot, Node, NotificationLimit, Stage, Stamp},
};

use crate::{AcquiredView, Capabilities, Consistency, Provider, RelativePath, SourceEntry};

pub struct LinuxLive;

impl Provider for LinuxLive {
    type View = LinuxRoot;

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            provider: dirt_core::provenance::Provider::LinuxLive,
            consistency: Consistency::LiveMutationDetected,
            birth_time: true,
        }
    }

    fn acquire(&self, source: &Path) -> Result<LinuxRoot, PlatformError> {
        LinuxRoot::open(source)
    }
}

impl AcquiredView for LinuxRoot {
    type Node = Node;

    fn root(&self) -> Result<Node, PlatformError> {
        self.root()
    }

    fn check_staging(&self, parent: &Path) -> Result<(), PlatformError> {
        Stage::check_parent(parent, &self.root()?)
    }

    fn watch(&self, node: &Node, stamp: &Stamp) -> Result<(), PlatformError> {
        self.watch(node, stamp)
    }

    fn changes(&self) -> Result<BTreeSet<RelativePath>, PlatformError> {
        self.changes()
    }

    fn notification_limit(&self) -> Option<NotificationLimit> {
        self.notification_limit()
    }

    fn trusted_xattrs_visible(&self) -> bool {
        self.trusted_visible()
    }
}

impl SourceEntry for Node {
    fn stamp(&self) -> Result<Stamp, PlatformError> {
        self.stamp()
    }

    fn names(&self) -> Result<Vec<Vec<u8>>, PlatformError> {
        self.names()
    }

    fn child(&self, name: &[u8]) -> Result<Self, PlatformError> {
        self.child(name)
    }

    fn target(&self) -> Result<Vec<u8>, PlatformError> {
        self.target()
    }

    fn xattrs(&self, trusted_visible: bool) -> Result<XattrRead, Vec<PlatformError>> {
        self.xattrs(trusted_visible)
    }

    fn birth_time(&self) -> Option<Timestamp> {
        self.birth_time()
    }

    fn stream(
        &self,
        before: &Stamp,
        consume: &mut dyn FnMut(&mut dyn Read) -> io::Result<()>,
    ) -> Result<(), PlatformError> {
        self.stream(before, consume)
    }

    fn stream_with_data_ranges(
        &self,
        before: &Stamp,
        consume: &mut dyn FnMut(&mut dyn Read) -> io::Result<()>,
    ) -> Result<Option<Vec<std::ops::Range<u64>>>, PlatformError> {
        self.stream_with_data_ranges(before, consume)
    }
}
