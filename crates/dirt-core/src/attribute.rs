//! Typed manifest attributes and the registry of assigned keys.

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
    pub validator: Option<fn(&Value) -> bool>,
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
                valid_kind && valid_type && validate(&attribute.value)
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

pub static REGISTRY: &[Registration] = &[
    Registration {
        key: "linux.data",
        profile: "linux",
        class: Class::Ancillary,
        value_type: ValueType::Inline,
        entry_kinds: EntryKinds::RegularFile,
        validator: Some(|_| false), // #81 assigns the extent grammar.
    },
    reserved("win.sd", "win", Class::Critical, ValueType::Inline),
    reserved("win.attrs", "win", Class::Ancillary, ValueType::Inline),
    reserved("win.reparse", "win", Class::Critical, ValueType::Inline),
    reserved("win.stream-", "win", Class::Critical, ValueType::Payload),
    reserved("mac.rsrc", "mac", Class::Critical, ValueType::Payload),
    reserved("mac.finder", "mac", Class::Ancillary, ValueType::Inline),
    reserved("mac.flags", "mac", Class::Ancillary, ValueType::Inline),
];
