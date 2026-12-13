//! Native checkpoint validation for the built-in adapters.

use std::collections::BTreeMap;

use dirt_core::identity::RepositoryId;
use dirt_git::Oid;
use dirt_restic::{PublicationTokens, SnapshotId};

use super::{Operation, Phase};

#[derive(Clone, Debug)]
pub(crate) enum PublicationRecovery {
    Restic {
        repository: SnapshotId,
        tokens: PublicationTokens,
    },
    Git {
        repository: String,
        remotes: BTreeMap<RepositoryId, String>,
    },
}

impl PublicationRecovery {
    pub(super) fn names_replica(&self, id: RepositoryId) -> bool {
        matches!(self, Self::Git { remotes, .. } if remotes.contains_key(&id))
    }

    pub(super) fn has_replicas(&self) -> bool {
        matches!(self, Self::Git { remotes, .. } if !remotes.is_empty())
    }

    pub(super) fn binding(&self) -> &str {
        match self {
            Self::Restic { repository, .. } => repository.as_str(),
            Self::Git { repository, .. } => repository,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum RestoreRepository {
    Restic(SnapshotId),
    Git(String),
}

impl RestoreRepository {
    pub(super) fn as_str(&self) -> &str {
        match self {
            Self::Restic(id) => id.as_str(),
            Self::Git(binding) => binding,
        }
    }
}

impl Operation {
    pub(crate) fn snapshots(&self) -> (Option<&SnapshotId>, Option<&SnapshotId>) {
        let complete = self.phases.iter().find_map(|phase| match phase {
            Phase::Complete(id) => Some(id),
            _ => None,
        });
        let record = self.phases.iter().find_map(|phase| match phase {
            Phase::Record(id) => Some(id),
            _ => None,
        });
        (complete, record)
    }

    pub(crate) fn git_complete(&self) -> Option<&Oid> {
        self.phases.iter().find_map(|phase| match phase {
            Phase::GitComplete(id) => Some(id),
            _ => None,
        })
    }

    pub(crate) fn git_record(&self) -> Option<&Oid> {
        self.phases.iter().find_map(|phase| match phase {
            Phase::GitRecord(id) => Some(id),
            _ => None,
        })
    }

    pub(crate) fn pushed(&self, id: RepositoryId) -> bool {
        self.phases.contains(&Phase::GitPushed(id)) || self.phases.contains(&Phase::GitDirect(id))
    }

    pub(super) fn git_transition(
        &self,
        next: &Phase,
        remotes: &BTreeMap<RepositoryId, String>,
    ) -> bool {
        use Phase::{
            Done, Forgotten, GitCaptureRef, GitComplete, GitDelete, GitDirect, GitPushed,
            GitRecord, Indexed, Intent, Verified,
        };
        match (self.phase(), next) {
            (Intent, GitComplete(_))
            | (GitComplete(_), GitCaptureRef)
            | (GitCaptureRef, Verified)
            | (Verified, GitRecord(_))
            | (Indexed, Done)
            | (GitDelete(_), Forgotten) => true,
            (GitRecord(_) | GitDirect(_) | GitPushed(_), GitDirect(id) | GitPushed(id)) => {
                let kind = if matches!(next, GitDirect(_)) {
                    "direct:"
                } else {
                    "network:"
                };
                remotes.keys().find(|remote| !self.pushed(**remote)) == Some(id)
                    && remotes
                        .get(id)
                        .is_some_and(|binding| binding.starts_with(kind))
            }
            (GitRecord(_) | GitDirect(_) | GitPushed(_), Indexed) => {
                remotes.keys().all(|id| self.pushed(*id))
            }
            (Intent | GitComplete(_) | GitCaptureRef | Verified, GitDelete(id)) => {
                self.git_complete().is_none_or(|complete| complete == id)
            }
            _ => false,
        }
    }

    pub(super) fn restic_transition(&self, next: &Phase) -> bool {
        use Phase::{
            Cancelled, Complete, Done, Forget, Forgotten, Indexed, Intent, Record, RejectedBackup,
            Verified,
        };
        matches!(
            (self.phase(), next),
            (Intent, Complete(_))
                | (Complete(_), Verified)
                | (Verified, Record(_))
                | (Record(_), Indexed)
                | (Indexed, Done)
                | (Intent | Verified, RejectedBackup)
                | (RejectedBackup, Cancelled)
                | (Intent | Complete(_) | Verified | RejectedBackup, Forget(_))
                | (Forget(_), Forgotten)
        )
    }
}
