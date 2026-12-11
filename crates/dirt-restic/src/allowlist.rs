use std::collections::{BTreeMap, BTreeSet};

use crate::{Error, SnapshotId, json::Value, namespace, time};
use dirt_core::manifest::Timestamp;

pub(crate) struct Snapshot {
    pub(crate) id: SnapshotId,
    pub(crate) tags: Vec<String>,
}

/// Values known for the exact write being verified. On a subsequent read
/// only their format is checked because native IDs can change on copy or retag.
pub(crate) struct NativeWrite<'a> {
    pub(crate) host: &'a str,
    pub(crate) parent: Option<&'a SnapshotId>,
    pub(crate) original: Option<&'a SnapshotId>,
}

const COUNTERS: &[&str] = &[
    "files_new",
    "files_changed",
    "files_unmodified",
    "dirs_new",
    "dirs_changed",
    "dirs_unmodified",
    "data_blobs",
    "tree_blobs",
    "data_added",
    "data_added_packed",
    "total_files_processed",
    "total_bytes_processed",
];

pub(crate) fn object(value: &Value) -> Option<&BTreeMap<String, Value>> {
    if let Value::Object(fields) = value {
        Some(fields)
    } else {
        None
    }
}

pub(crate) fn strings(value: Option<&Value>) -> Option<Vec<&str>> {
    value?.array()?.iter().map(Value::text).collect()
}

fn unknown(
    value: &Value,
    allowed: &[&str],
    snapshot: &SnapshotId,
    area: &str,
) -> Result<(), Error> {
    let fields = object(value).ok_or_else(|| bad(snapshot, area, "object", "other JSON type"))?;
    let unknown: Vec<_> = fields
        .keys()
        .filter(|field| !allowed.contains(&field.as_str()))
        .collect();
    if unknown.is_empty() {
        Ok(())
    } else {
        Err(bad(
            snapshot,
            area,
            "allowlisted fields",
            &format!("unexpected fields {unknown:?}"),
        ))
    }
}

pub(crate) fn bad(snapshot: &SnapshotId, field: &str, expected: &str, actual: &str) -> Error {
    Error::Corruption {
        snapshot: snapshot.clone(),
        field: field.to_owned(),
        expected: expected.to_owned(),
        actual: actual.to_owned(),
    }
}

pub(crate) fn compare(
    snapshot: &SnapshotId,
    field: &str,
    expected: &str,
    actual: Option<&str>,
) -> Result<(), Error> {
    if actual == Some(expected) {
        Ok(())
    } else {
        Err(bad(
            snapshot,
            field,
            expected,
            actual.unwrap_or("<absent or invalid>"),
        ))
    }
}

pub(crate) fn verify_header(
    id: &SnapshotId,
    value: &Value,
    captured: Timestamp,
    tags: &str,
    written: Option<&NativeWrite<'_>>,
) -> Result<SnapshotId, Error> {
    let field = |name| value.get(name).and_then(Value::text);
    let actual_tags = strings(value.get("tags")).unwrap_or_default();
    if !actual_tags.contains(&"dirt-layout=2") {
        return Err(Error::UnsupportedLayout(id.clone()));
    }
    unknown(
        value,
        &[
            "time",
            "parent",
            "tree",
            "paths",
            "hostname",
            "username",
            "tags",
            "original",
            "program_version",
            "summary",
        ],
        id,
        "snapshot",
    )?;
    compare(id, "username", namespace::ACCOUNT, field("username"))?;
    let host = field("hostname").unwrap_or_default();
    if let Some(expected) = written {
        compare(id, "hostname", expected.host, Some(host))?;
    } else if !namespace::valid_host(host) {
        return Err(bad(
            id,
            "hostname",
            "dirt- and 32 lowercase hex digits",
            host,
        ));
    }
    verify_capture_fields(id, value, captured, tags, &actual_tags)?;
    if !field("program_version").is_some_and(|version| {
        version.strip_prefix("restic ").is_some_and(|value| {
            !value.is_empty()
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || byte == b'.')
        })
    }) {
        return Err(bad(
            id,
            "program_version",
            "numeric Restic version",
            field("program_version").unwrap_or("<absent>"),
        ));
    }
    for key in ["parent", "original"] {
        if let Some(value) = value.get(key)
            && value.text().and_then(SnapshotId::parse).is_none()
        {
            return Err(bad(
                id,
                key,
                "Restic object ID",
                value.text().unwrap_or("<invalid>"),
            ));
        }
    }
    if let Some(expected) = written {
        for (key, expected) in [("parent", expected.parent), ("original", expected.original)] {
            if field(key) != expected.map(SnapshotId::as_str) {
                return Err(bad(
                    id,
                    key,
                    expected.map_or("<absent>", SnapshotId::as_str),
                    field(key).unwrap_or("<absent>"),
                ));
            }
        }
    }
    verify_summary(id, value, captured)?;
    field("tree").and_then(SnapshotId::parse).ok_or_else(|| {
        bad(
            id,
            "tree",
            "Restic tree ID",
            field("tree").unwrap_or("<absent>"),
        )
    })
}

fn verify_capture_fields(
    id: &SnapshotId,
    value: &Value,
    captured: Timestamp,
    tags: &str,
    actual_tags: &[&str],
) -> Result<(), Error> {
    let paths = strings(value.get("paths")).unwrap_or_default();
    if paths != ["/data", "/meta"] {
        return Err(bad(id, "paths", "[/data, /meta]", &format!("{paths:?}")));
    }
    let expected_tags: BTreeSet<_> = tags.split(',').collect();
    if actual_tags.iter().copied().collect::<BTreeSet<_>>() != expected_tags
        || actual_tags.len() != expected_tags.len()
    {
        return Err(bad(id, "tags", tags, &format!("{actual_tags:?}")));
    }
    let field = |name| value.get(name).and_then(Value::text);
    let expected_time = time::format(captured).ok_or(Error::UnrepresentableTime)?;
    if field("time").and_then(time::parse) != Some(captured) {
        return Err(bad(
            id,
            "time",
            &expected_time,
            field("time").unwrap_or("<absent or invalid>"),
        ));
    }
    Ok(())
}

fn verify_summary(id: &SnapshotId, value: &Value, captured: Timestamp) -> Result<(), Error> {
    let summary = value
        .get("summary")
        .ok_or_else(|| bad(id, "summary", "object", "<absent>"))?;
    let allowed: Vec<_> = COUNTERS
        .iter()
        .copied()
        .chain(["backup_start", "backup_end"])
        .collect();
    unknown(summary, &allowed, id, "summary")?;
    for key in COUNTERS {
        if summary.get(key).and_then(Value::unsigned::<u64>).is_none() {
            return Err(bad(id, key, "unsigned counter", "<missing or invalid>"));
        }
    }
    let timestamp = |name| {
        let value = summary.get(name).and_then(Value::text).unwrap_or_default();
        time::parse(value).ok_or_else(|| bad(id, name, "UTC timestamp", value))
    };
    let start = timestamp("backup_start")?;
    let end = timestamp("backup_end")?;
    if time::ordered(start) < time::ordered(captured)
        || time::ordered(end) < time::ordered(start)
        || time::ordered(end)
            > (
                captured.seconds.saturating_add(time::MAX_BACKUP_SECONDS),
                captured.nanoseconds,
            )
    {
        return Err(bad(
            id,
            "summary timing",
            "capture <= start <= end within seven days",
            &format!("capture={captured:?}, start={start:?}, end={end:?}"),
        ));
    }
    Ok(())
}

pub(crate) fn nodes<'a>(id: &SnapshotId, tree: &'a Value) -> Result<&'a [Value], Error> {
    unknown(tree, &["nodes"], id, "tree")?;
    tree.get("nodes")
        .and_then(Value::array)
        .ok_or_else(|| bad(id, "nodes", "tree node array", "<absent or invalid>"))
}

pub(crate) fn node(
    id: &SnapshotId,
    value: &Value,
    directory: bool,
    expected_size: Option<u64>,
) -> Result<Option<SnapshotId>, Error> {
    let mut fields = vec![
        "name",
        "type",
        "mode",
        "mtime",
        "atime",
        "ctime",
        "uid",
        "gid",
        "user",
        "group",
        "inode",
        "device_id",
        "content",
    ];
    if directory {
        fields.push("subtree");
    } else {
        fields.extend(["size", "links"]);
    }
    unknown(value, &fields, id, "tree node")?;
    let field = |name| value.get(name).and_then(Value::text);
    let number = |name| value.get(name).and_then(Value::unsigned::<u64>);
    let name = field("name").unwrap_or_default();
    compare(
        id,
        "type",
        if directory { "dir" } else { "file" },
        field("type"),
    )?;
    node_metadata(id, value, directory)?;
    if directory {
        if !matches!(value.get("content"), Some(Value::Null)) {
            return Err(bad(id, "content", "null for a directory", name));
        }
        return field("subtree")
            .and_then(SnapshotId::parse)
            .map(Some)
            .ok_or_else(|| {
                bad(
                    id,
                    "subtree",
                    "Restic tree ID",
                    field("subtree").unwrap_or("<absent>"),
                )
            });
    }
    let size = number("size").unwrap_or(0);
    if number("links") != Some(1)
        || size == 0
        || expected_size.is_some_and(|expected| size != expected)
    {
        return Err(bad(
            id,
            "size/links",
            &format!("size {expected_size:?}, links 1"),
            &format!("{name}: size {size}, links {:?}", number("links")),
        ));
    }
    if strings(value.get("content")).is_none_or(|ids| {
        ids.is_empty()
            || ids
                .into_iter()
                .any(|chunk| SnapshotId::parse(chunk).is_none())
    }) {
        return Err(bad(
            id,
            "content",
            "nonempty list of Restic chunk IDs",
            name,
        ));
    }
    Ok(None)
}

fn node_metadata(id: &SnapshotId, value: &Value, directory: bool) -> Result<(), Error> {
    let field = |name| value.get(name).and_then(Value::text);
    let number = |name| value.get(name).and_then(Value::unsigned::<u64>);
    let name = field("name").unwrap_or_default();
    let mode = if directory { (1 << 31) | 0o500 } else { 0o400 };
    if number("mode") != Some(mode) {
        return Err(bad(
            id,
            "mode",
            &format!("{mode:o}"),
            &format!("{name}: {:?}", number("mode")),
        ));
    }
    for field_name in ["mtime", "atime"] {
        compare(id, field_name, "1970-01-01T00:00:00Z", field(field_name))?;
    }
    for key in ["uid", "gid", "inode", "device_id"] {
        if value.get(key).is_some()
            && (number(key).is_none() || (matches!(key, "uid" | "gid") && number(key) != Some(0)))
        {
            return Err(bad(
                id,
                key,
                "valid neutral numeric value",
                &format!("{name}: {:?}", number(key)),
            ));
        }
    }
    if field("ctime").and_then(time::parse).is_none() {
        return Err(bad(
            id,
            "ctime",
            "UTC staging timestamp",
            field("ctime").unwrap_or("<absent>"),
        ));
    }
    for key in ["user", "group"] {
        if value.get(key).is_some() && !matches!(field(key), Some("" | "dirt")) {
            return Err(bad(
                id,
                key,
                "dirt or empty",
                field(key).unwrap_or("<invalid>"),
            ));
        }
    }
    Ok(())
}
