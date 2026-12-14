use std::{
    collections::{BTreeMap, BTreeSet},
    vec::IntoIter,
};

use dirt_core::manifest::UnsupportedKind;
use dirt_platform::source::{Kind, Stamp};

use crate::{AcquiredView, SourceEntry};

use super::{Attempt, Exclusions, FailureKind, RelativePath};

pub(super) type Inventory = BTreeMap<RelativePath, Stamp>;

pub(super) struct Walk<'a, V> {
    pub view: &'a V,
    pub excluded: &'a Exclusions,
    pub attempt: &'a mut Attempt,
}

struct Frame<N> {
    node: N,
    path: RelativePath,
    initial: Vec<Vec<u8>>,
    pending: IntoIter<Vec<u8>>,
    before: Stamp,
}

impl<V: AcquiredView> Walk<'_, V> {
    pub fn run(
        &mut self,
        watch: bool,
        mut visit: impl FnMut(&RelativePath, &V::Node, &Stamp, &mut Attempt),
    ) -> Inventory {
        let mut inventory = Inventory::new();
        let root_path = RelativePath::new();
        let Some(root) = self.attempt.platform(&root_path, self.view.root()) else {
            return inventory;
        };
        let Some(root_stamp) = self.attempt.platform(&root_path, root.stamp()) else {
            return inventory;
        };
        let boundary = (root_stamp.device, root_stamp.mount);
        if watch {
            self.attempt
                .platform(&root_path, self.view.watch(&root, &root_stamp));
        }
        inventory.insert(root_path.clone(), root_stamp.clone());
        visit(&root_path, &root, &root_stamp, self.attempt);
        let Some(frame) = self.frame(root, root_path, root_stamp) else {
            return inventory;
        };
        let mut stack = vec![frame];
        while let Some(frame) = stack.last_mut() {
            let Some(name) = frame.pending.next() else {
                let Some(frame) = stack.pop() else { break };
                if let Some(after) = self.names(&frame.node, &frame.path) {
                    compare_names(
                        &frame.path,
                        &frame.initial,
                        &after,
                        &mut self.attempt.changed,
                    );
                }
                if let Some(parent) = stack.last() {
                    self.binding(&parent.node, &frame.path, &frame.before);
                } else if let Some(root) = self.attempt.platform(&frame.path, self.view.root()) {
                    self.recheck(&root, &frame.path, &frame.before);
                }
                continue;
            };
            let mut path = frame.path.clone();
            path.push(name.clone());
            let Some(node) = self.attempt.platform(&path, frame.node.child(&name)) else {
                continue;
            };
            let Some(stamp) = self.attempt.platform(&path, node.stamp()) else {
                continue;
            };
            if (stamp.device, stamp.mount) != boundary {
                self.attempt.fail(
                    &path,
                    FailureKind::Mount {
                        root: boundary.1,
                        entry: stamp.mount,
                    },
                );
                continue;
            }
            if let Kind::Special(kind @ UnsupportedKind::Other) = stamp.kind {
                self.attempt.fail(&path, FailureKind::Special(kind));
                continue;
            }
            inventory.insert(path.clone(), stamp.clone());
            if watch {
                self.attempt.platform(&path, self.view.watch(&node, &stamp));
            }
            visit(&path, &node, &stamp, self.attempt);
            if stamp.kind == Kind::Directory {
                if let Some(child) = self.frame(node, path, stamp) {
                    stack.push(child);
                }
            } else {
                self.binding(&frame.node, &path, &stamp);
            }
        }
        inventory
    }

    pub fn finish(&mut self, before: &Inventory, read: &Inventory) {
        compare(before, read, &mut self.attempt.changed);
        let after = self.run(false, |_, _, _, _| {});
        compare(read, &after, &mut self.attempt.changed);
        if let Some(events) = self.attempt.platform(&[], self.view.changes()) {
            self.attempt.changed.extend(
                events
                    .into_iter()
                    .filter(|path| !self.excluded.prunes(path)),
            );
        }
    }

    fn names(&mut self, node: &V::Node, path: &RelativePath) -> Option<Vec<Vec<u8>>> {
        let mut child_path = path.clone();
        let mut names = self.attempt.platform(path, node.names())?;
        names.retain(|name| {
            child_path.push(name.clone());
            let excluded = self.excluded.contains(&child_path);
            child_path.pop();
            !excluded
        });
        names.sort_unstable();
        Some(names)
    }

    fn frame(
        &mut self,
        node: V::Node,
        path: RelativePath,
        before: Stamp,
    ) -> Option<Frame<V::Node>> {
        let initial = self.names(&node, &path)?;
        Some(Frame {
            pending: initial.clone().into_iter(),
            node,
            path,
            initial,
            before,
        })
    }

    fn binding(&mut self, parent: &V::Node, path: &RelativePath, before: &Stamp) {
        if let Some(name) = path.last()
            && let Some(child) = self.attempt.platform(path, parent.child(name))
        {
            self.recheck(&child, path, before);
        }
    }

    fn recheck(&mut self, node: &V::Node, path: &RelativePath, before: &Stamp) {
        if let Some(after) = self.attempt.platform(path, node.stamp())
            && after != *before
        {
            self.attempt.changed.insert(path.clone());
        }
    }
}

fn compare_names(
    path: &RelativePath,
    first: &[Vec<u8>],
    second: &[Vec<u8>],
    changes: &mut BTreeSet<RelativePath>,
) {
    if first != second {
        let first = first.iter().collect::<BTreeSet<_>>();
        let second = second.iter().collect::<BTreeSet<_>>();
        for &name in first.symmetric_difference(&second) {
            let mut child = path.clone();
            child.push(name.clone());
            changes.insert(child);
        }
    }
}

fn compare(first: &Inventory, second: &Inventory, changes: &mut BTreeSet<RelativePath>) {
    for (path, value) in first {
        if second.get(path) != Some(value) {
            changes.insert(path.clone());
        }
    }
    for path in second.keys().filter(|path| !first.contains_key(*path)) {
        changes.insert(path.clone());
    }
}
