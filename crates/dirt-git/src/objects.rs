use std::{collections::BTreeMap, fmt::Write as _, fs, path::Path};

use dirt_backend::level2::{self, CheckedParts};
use dirt_core::{encoding::encode_record, graph::CaptureRecord, manifest::Manifest};

use crate::{Capture, Error, Oid, PublicationEvent, Repository, driver, refs::Key};

#[derive(Eq, PartialEq)]
enum Kind {
    Tree,
    Blob,
}

struct Node {
    kind: Kind,
    oid: Oid,
}

type Tree = BTreeMap<String, Node>;

pub(crate) fn encoded(record: &CaptureRecord) -> Result<String, Error> {
    if record.captured().seconds < 0 {
        return Err(Error::UnsupportedTimestamp(record.captured().seconds));
    }
    encode_record(record).map_err(|error| Error::Layout(error.into()))
}

fn identity(record: &CaptureRecord) -> (String, String) {
    (
        format!("{}@dirt.invalid", record.dataset()),
        format!("{} +0000", record.captured().seconds),
    )
}

pub(crate) fn git_readme(manifest: &Manifest) -> String {
    const INTRO: &str = include_str!("../RECOVERY.txt");
    let extra = if level2::has_special_files(manifest) {
        "\nThe script recreates FIFOs and reports each device denied with EPERM as a partial restore.\n\
         Unix sockets are listed in provenance. See https://github.com/anderstvoss/dirt/issues/72.\n"
    } else {
        ""
    };
    match level2::recovery_readme(manifest).split_once("--- BEGIN PYTHON ---\n") {
        Some((_, script)) => format!("{INTRO}{extra}\n--- BEGIN PYTHON ---\n{script}"),
        None => INTRO.into(),
    }
}

impl Repository {
    pub(crate) fn write_tree(
        &self,
        root: &Path,
        progress: &mut impl FnMut(PublicationEvent<'_>) -> std::io::Result<()>,
    ) -> Result<Oid, Error> {
        let mut entries = String::new();
        for entry in fs::read_dir(root)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_str().ok_or(Error::Protocol("layout file name"))?;
            let file_type = entry.file_type()?;
            let (mode, kind, oid) = if file_type.is_dir() {
                ("040000", "tree", self.write_tree(&entry.path(), progress)?)
            } else {
                if !file_type.is_file() {
                    return Err(Error::Protocol("layout file type"));
                }
                progress(PublicationEvent::Boundary("git-before-blob"))?;
                let oid = self.git.hash_file(&entry.path())?;
                progress(PublicationEvent::Boundary("git-after-blob"))?;
                ("100644", "blob", oid)
            };
            writeln!(entries, "{mode} {kind} {}\t{name}", oid.as_str())
                .map_err(|_| Error::Protocol("tree serialization"))?;
        }
        Oid::line(
            &self
                .git
                .run("mktree", &[], Some(entries.as_bytes()), None)?,
        )
    }

    pub(crate) fn commit(
        &self,
        record: &CaptureRecord,
        message: &str,
        tree: &Oid,
    ) -> Result<Oid, Error> {
        let (email, date) = identity(record);
        Oid::line(&self.git.run(
            "commit-tree",
            &[tree.as_str(), "--no-gpg-sign"],
            Some(message.as_bytes()),
            Some((&email, &format!("@{date}"))),
        )?)
    }

    fn object(&self, kind: &str, oid: &Oid) -> Result<Vec<u8>, Error> {
        let actual = self
            .git
            .output("cat-file", &["-t", oid.as_str()])
            .map_err(|_| Error::Corruption("missing native Git object"))?;
        if actual.strip_suffix(b"\n") != Some(kind.as_bytes()) {
            return Err(Error::Corruption("native Git object type"));
        }
        self.git
            .output("cat-file", &[kind, oid.as_str()])
            .map_err(|_| Error::Corruption("unreadable native Git object"))
    }

    fn tree(&self, oid: &Oid) -> Result<Tree, Error> {
        let raw = self.object("tree", oid)?;
        let mut remaining = raw.as_slice();
        let mut entries = Tree::new();
        let mut previous = Vec::new();
        while !remaining.is_empty() {
            let end = remaining
                .iter()
                .position(|b| *b == 0)
                .ok_or(Error::Corruption("unterminated tree entry"))?;
            let header = driver::ascii(&remaining[..end])?;
            let (mode, name) = header
                .split_once(' ')
                .ok_or(Error::Corruption("invalid tree header"))?;
            let kind = match mode {
                "40000" => Kind::Tree,
                "100644" => Kind::Blob,
                _ => return Err(Error::Corruption("unexpected tree entry mode")),
            };
            let mut sort_key = name.as_bytes().to_vec();
            if kind == Kind::Tree {
                sort_key.push(b'/');
            }
            if name.is_empty() || sort_key <= previous {
                return Err(Error::Corruption("noncanonical tree entries"));
            }
            previous = sort_key;
            let mut id = String::with_capacity(40);
            for byte in remaining
                .get(end + 1..end + 21)
                .ok_or(Error::Corruption("truncated Git tree object ID"))?
            {
                write!(id, "{byte:02x}").map_err(|_| Error::Protocol("object ID serialization"))?;
            }
            let node = Node { kind, oid: Oid(id) };
            if entries.insert(name.into(), node).is_some() {
                return Err(Error::Corruption("duplicate tree entry"));
            }
            remaining = &remaining[end + 21..];
        }
        Ok(entries)
    }

    fn checked_commit(
        &self,
        key: Key,
        id: &Oid,
        complete: bool,
    ) -> Result<(CaptureRecord, Tree, Option<Oid>), Error> {
        let native = self.object("commit", id)?;
        let split = native
            .windows(2)
            .position(|window| window == b"\n\n")
            .ok_or(Error::Corruption("missing commit header terminator"))?;
        let mut headers = driver::ascii(&native[..split])?.split('\n');
        let tree_id = headers
            .next()
            .and_then(|line| line.strip_prefix("tree "))
            .and_then(Oid::parse)
            .ok_or(Error::Corruption("missing canonical tree header"))?;
        let root = self.tree(&tree_id)?;
        if root.len() != usize::from(complete) + 1 {
            return Err(Error::Corruption("unexpected root entries"));
        }
        let meta = self.tree(require(&root, "meta", &Kind::Tree)?)?;
        let payload_tree = if complete {
            Some(require(&root, "data", &Kind::Tree)?.clone())
        } else {
            None
        };
        let bytes = self.object("blob", require(&meta, "record", &Kind::Blob)?)?;
        let sidecar = self.object("blob", require(&meta, "record.digest", &Kind::Blob)?)?;
        let record = level2::decode_record_copy(&bytes, &sidecar)
            .map_err(|_| Error::Corruption("invalid record or sidecar"))?;
        if record.dataset() != key.0 || record.id() != key.1 {
            return Err(Error::Corruption("record and ref identity"));
        }
        if record.captured().seconds < 0 {
            return Err(Error::Corruption("unsupported native time"));
        }
        let (email, date) = identity(&record);
        if headers.next() != Some(format!("author dirt <{email}> {date}").as_str())
            || headers.next() != Some(format!("committer dirt <{email}> {date}").as_str())
            || headers.next().is_some()
        {
            return Err(Error::Corruption(
                "unexpected commit headers, identity or time",
            ));
        }
        if native[split + 2..] != bytes {
            return Err(Error::Corruption("commit message differs from record"));
        }
        let expected = level2::expected_meta(record.capture().is_some(), complete);
        if meta.keys().ne(expected.iter()) || meta.values().any(|node| node.kind != Kind::Blob) {
            return Err(Error::Corruption("unexpected metadata entries"));
        }
        Ok((record, meta, payload_tree))
    }

    pub(crate) fn verify_record(&self, key: Key, id: &Oid) -> Result<CaptureRecord, Error> {
        self.checked_commit(key, id, false)
            .map(|(record, _, _)| record)
    }

    pub(crate) fn check_restore_compatibility(&self, key: Key) -> Result<(), Error> {
        let pair = self.pair(key)?.required()?;
        let (record, meta, _) = self.checked_commit(key, &pair.complete, true)?;
        if self.verify_record(key, &pair.record)? != record {
            return Err(Error::Corruption("record pair"));
        }
        let filesystem = self.object("blob", require(&meta, "filesystem", &Kind::Blob)?)?;
        let capture = record
            .capture()
            .map(|_| self.object("blob", require(&meta, "capture", &Kind::Blob)?))
            .transpose()?;
        let checked = level2::validate_objects(&record, filesystem, capture)
            .map_err(|_| Error::Corruption("invalid capture metadata"))?;
        dirt_backend::materialize::check_compatibility(&checked).map_err(Error::RestoreTree)
    }

    pub(crate) fn verify_complete(
        &self,
        key: Key,
        id: &Oid,
        target: &Path,
        expected: Option<Capture<'_>>,
    ) -> Result<(CaptureRecord, CheckedParts), Error> {
        let (record, meta, data) = self.checked_commit(key, id, true)?;
        fs::create_dir(target)?;
        let metadata = target.join("meta");
        fs::create_dir(&metadata)?;
        for (name, node) in meta {
            self.git.extract(&node.oid, &metadata.join(name))?;
        }
        let filesystem = fs::read(metadata.join("filesystem"))?;
        let capture = record
            .capture()
            .map(|_| fs::read(metadata.join("capture")))
            .transpose()?;
        let checked = level2::validate_objects(&record, filesystem, capture)
            .map_err(|_| Error::Corruption("invalid capture metadata"))?;
        if fs::read(metadata.join("README"))? != git_readme(&checked.metadata.manifest).as_bytes() {
            return Err(Error::Corruption("unexpected recovery README"));
        }
        if expected.is_some_and(|(wanted, filesystem, capture)| {
            wanted != &record
                || filesystem != &checked.filesystem
                || capture != checked.capture.as_ref()
        }) {
            return Err(Error::Conflict);
        }
        let blobs = level2::blobs(&checked.metadata.manifest)
            .map_err(|_| Error::Corruption("invalid payload inventory"))?;
        let data_tree = self.tree(&data.ok_or(Error::Corruption("missing data tree"))?)?;
        let dest = target.join("data");
        fs::create_dir(&dest)?;
        let mut shards = BTreeMap::<&str, Vec<&str>>::new();
        for hex in blobs.keys() {
            let shard = hex
                .get(..2)
                .ok_or(Error::Corruption("invalid blob digest"))?;
            shards.entry(shard).or_default().push(hex);
        }
        if data_tree.len() != shards.len() {
            return Err(Error::Corruption("unexpected blob shards"));
        }
        for (shard, names) in shards {
            let tree = self.tree(require(&data_tree, shard, &Kind::Tree)?)?;
            if tree.len() != names.len() {
                return Err(Error::Corruption("unexpected payload tree entries"));
            }
            fs::create_dir(dest.join(shard))?;
            for name in names {
                let oid = require(&tree, name, &Kind::Blob)?;
                let path =
                    level2::blob_path(&dest, name).ok_or(Error::Corruption("bad payload path"))?;
                self.git.extract(oid, &path)?;
            }
        }
        level2::verify_payloads(&dest, &blobs).map_err(|error| match error {
            level2::Error::BlobSize { .. } | level2::Error::BlobDigest { .. } => {
                Error::Corruption("payload length or digest")
            }
            error => error.into(),
        })?;
        Ok((record, checked))
    }
}

fn require<'a>(tree: &'a Tree, name: &str, kind: &Kind) -> Result<&'a Oid, Error> {
    tree.get(name)
        .filter(|node| node.kind == *kind)
        .map(|node| &node.oid)
        .ok_or(Error::Corruption("missing or wrongly typed tree entry"))
}
