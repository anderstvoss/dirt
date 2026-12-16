//! Typed manifest attributes and the registry of assigned keys.

use std::ops::Range;

use crate::digest::ContentDigest;
use crate::manifest::EntryKind;

/// Canonical ASCII attribute key, ordered by its raw bytes.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct AttributeKey(String);

impl AttributeKey {
    /// Validates both components of a namespace-qualified key.
    #[must_use]
    pub fn new(key: &str) -> Option<Self> {
        let (namespace, name) = key.split_once('.')?;
        (valid_component(namespace) && valid_component(name)).then(|| Self(key.to_owned()))
    }

    #[must_use]
    pub fn linux_data() -> Self {
        Self(LINUX_DATA.to_owned())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn registration(&self) -> Option<&'static Registration> {
        REGISTRY.iter().find(|row| match row.key {
            "win.stream-" => self
                .0
                .strip_prefix(row.key)
                .is_some_and(|name| !name.is_empty()),
            key => key == self.0,
        })
    }
}

fn valid_component(component: &str) -> bool {
    (1..=64).contains(&component.len())
        && component.as_bytes()[0].is_ascii_lowercase()
        && component
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Class {
    Ancillary,
    Critical,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Value {
    Inline(Vec<u8>),
    Payload { size: u64, digest: ContentDigest },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Attribute {
    pub class: Class,
    pub value: Value,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ValueType {
    Inline,
    Payload,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntryKinds {
    Unspecified,
    RegularFile,
}

pub struct Registration {
    pub key: &'static str,
    pub profile: &'static str,
    pub class: Class,
    pub value_type: ValueType,
    pub entry_kinds: EntryKinds,
    /// Reserved native attributes have no validator or reader implementation.
    pub validator: Option<fn(&Value, &EntryKind) -> bool>,
}

impl Registration {
    pub(crate) fn accepts(&self, attribute: &Attribute, kind: &EntryKind) -> bool {
        self.class == attribute.class
            && self.validator.is_none_or(|validate| {
                let valid_kind = match self.entry_kinds {
                    EntryKinds::Unspecified => true,
                    EntryKinds::RegularFile => matches!(kind, EntryKind::RegularFile { .. }),
                };
                let valid_type = matches!(
                    (self.value_type, &attribute.value),
                    (ValueType::Inline, Value::Inline(_))
                        | (ValueType::Payload, Value::Payload { .. })
                );
                valid_kind && valid_type && validate(&attribute.value, kind)
            })
    }
}

const fn reserved(
    key: &'static str,
    profile: &'static str,
    class: Class,
    value_type: ValueType,
) -> Registration {
    Registration {
        key,
        profile,
        class,
        value_type,
        entry_kinds: EntryKinds::Unspecified,
        validator: None,
    }
}

pub const LINUX_DATA: &str = "linux.data";

/// Parses the canonical data ranges of a nonempty file with observed holes.
#[must_use]
pub fn parse_linux_data(value: &[u8], size: u64) -> Option<Vec<Range<u64>>> {
    if size == 0 {
        return None;
    }
    if value.is_empty() {
        return Some(Vec::new());
    }
    let decimal = |scalar: &[u8]| {
        if scalar.is_empty()
            || (scalar.len() > 1 && scalar[0] == b'0')
            || !scalar.iter().all(u8::is_ascii_digit)
        {
            return None;
        }
        std::str::from_utf8(scalar).ok()?.parse::<u64>().ok()
    };
    let mut ranges = Vec::<Range<u64>>::new();
    for range in value.split(|byte| *byte == b',') {
        let split = range.iter().position(|byte| *byte == b'+')?;
        let start = decimal(&range[..split])?;
        let length = decimal(&range[split + 1..])?;
        let end = start.checked_add(length)?;
        if length == 0 || end > size || ranges.last().is_some_and(|prior| prior.end >= start) {
            return None;
        }
        ranges.push(start..end);
    }
    if ranges.len() == 1 && ranges[0] == (0..size) {
        return None;
    }
    Some(ranges)
}

/// Returns the recorded logical data ranges, including an empty all-hole map.
#[must_use]
pub fn linux_data(
    attributes: &std::collections::BTreeMap<AttributeKey, Attribute>,
    size: u64,
) -> Option<Vec<Range<u64>>> {
    let key = AttributeKey::linux_data();
    let Value::Inline(value) = &attributes.get(&key)?.value else {
        return None;
    };
    parse_linux_data(value, size)
}

fn validate_linux_data(value: &Value, kind: &EntryKind) -> bool {
    matches!((value, kind), (Value::Inline(value), EntryKind::RegularFile { size, .. })
        if parse_linux_data(value, *size).is_some())
}

pub static REGISTRY: &[Registration] = &[
    Registration {
        key: LINUX_DATA,
        profile: "linux",
        class: Class::Ancillary,
        value_type: ValueType::Inline,
        entry_kinds: EntryKinds::RegularFile,
        validator: Some(validate_linux_data),
    },
    reserved("win.sd", "win", Class::Critical, ValueType::Inline),
    reserved("win.attrs", "win", Class::Ancillary, ValueType::Inline),
    reserved("win.reparse", "win", Class::Critical, ValueType::Inline),
    reserved("win.stream-", "win", Class::Critical, ValueType::Payload),
    reserved("mac.rsrc", "mac", Class::Critical, ValueType::Payload),
    reserved("mac.finder", "mac", Class::Ancillary, ValueType::Inline),
    reserved("mac.flags", "mac", Class::Ancillary, ValueType::Inline),
];
