//! A bounded parser for the CLI's JSON arrays and JSON-lines messages.

use std::collections::BTreeMap;

#[derive(Debug)]
pub(crate) struct InvalidJson;

pub(crate) enum Value {
    String(String),
    Number(String),
    Array(Vec<Self>),
    Object(BTreeMap<String, Self>),
    Null,
    Boolean(bool),
}

impl Value {
    pub(crate) fn get(&self, key: &str) -> Option<&Self> {
        match self {
            Self::Object(fields) => fields.get(key),
            _ => None,
        }
    }

    pub(crate) fn text(&self) -> Option<&str> {
        match self {
            Self::String(value) => Some(value),
            _ => None,
        }
    }

    pub(crate) fn unsigned<T: std::str::FromStr>(&self) -> Option<T> {
        match self {
            Self::Number(value) => value.parse().ok(),
            _ => None,
        }
    }

    pub(crate) fn boolean(&self) -> Option<bool> {
        match self {
            Self::Boolean(value) => Some(*value),
            _ => None,
        }
    }

    pub(crate) fn array(&self) -> Option<&[Self]> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }
}

pub(crate) fn parse(input: &[u8]) -> Result<Value, InvalidJson> {
    let mut reader = Reader(std::str::from_utf8(input).map_err(|_| InvalidJson)?);
    let value = reader.value(0)?;
    if reader.peek().is_some() {
        return Err(InvalidJson);
    }
    Ok(value)
}

struct Reader<'a>(&'a str);

impl Reader<'_> {
    fn peek(&mut self) -> Option<char> {
        self.0 = self.0.trim_start_matches([' ', '\n', '\r', '\t']);
        self.0.chars().next()
    }

    fn take(&mut self, token: &str) -> bool {
        if let Some(rest) = self.0.strip_prefix(token) {
            self.0 = rest;
            true
        } else {
            false
        }
    }

    fn next(&mut self) -> Result<char, InvalidJson> {
        let ch = self.0.chars().next().ok_or(InvalidJson)?;
        self.0 = &self.0[ch.len_utf8()..];
        Ok(ch)
    }

    fn codepoint(&mut self) -> Result<u16, InvalidJson> {
        let digits = self.0.get(..4).ok_or(InvalidJson)?;
        if !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(InvalidJson);
        }
        self.0 = &self.0[4..];
        u16::from_str_radix(digits, 16).map_err(|_| InvalidJson)
    }

    fn string(&mut self) -> Result<String, InvalidJson> {
        if !self.take("\"") {
            return Err(InvalidJson);
        }
        let mut result = String::new();
        loop {
            let ch = match self.next()? {
                '"' => return Ok(result),
                '\\' => match self.next()? {
                    ch @ ('"' | '\\' | '/') => ch,
                    'b' => '\u{0008}',
                    'f' => '\u{000c}',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    'u' => {
                        let first = self.codepoint()?;
                        let second = if (0xd800..=0xdbff).contains(&first) && self.take("\\u") {
                            Some(self.codepoint()?)
                        } else {
                            None
                        };
                        // JSON permits unpaired surrogate escapes. They cannot appear in
                        // any recognized identifier, but can occur in an unknown field.
                        char::decode_utf16([first].into_iter().chain(second)).for_each(|unit| {
                            result.push(unit.unwrap_or(char::REPLACEMENT_CHARACTER));
                        });
                        continue;
                    }
                    _ => return Err(InvalidJson),
                },
                ch if ch <= '\u{001f}' => return Err(InvalidJson),
                ch => ch,
            };
            result.push(ch);
        }
    }

    fn digits(&mut self) -> bool {
        let rest = self.0.trim_start_matches(|ch: char| ch.is_ascii_digit());
        let found = rest.len() != self.0.len();
        self.0 = rest;
        found
    }

    fn number(&mut self) -> Result<(), InvalidJson> {
        self.take("-");
        if !self.take("0") && !self.digits() {
            return Err(InvalidJson);
        }
        if self.take(".") && !self.digits() {
            return Err(InvalidJson);
        }
        if self.take("e") || self.take("E") {
            if !self.take("+") {
                self.take("-");
            }
            if !self.digits() {
                return Err(InvalidJson);
            }
        }
        Ok(())
    }

    fn value(&mut self, depth: u8) -> Result<Value, InvalidJson> {
        if depth > 64 {
            return Err(InvalidJson);
        }
        match self.peek() {
            Some('"') => self.string().map(Value::String),
            Some('[') => self
                .collection("]", |this| this.value(depth + 1))
                .map(Value::Array),
            Some('{') => {
                let fields = self.collection("}", |this| {
                    this.peek();
                    let key = this.string()?;
                    this.peek();
                    if !this.take(":") {
                        return Err(InvalidJson);
                    }
                    let value = this.value(depth + 1)?;
                    Ok((key, value))
                })?;
                let mut object = BTreeMap::new();
                for (key, value) in fields {
                    if object.insert(key, value).is_some() {
                        return Err(InvalidJson);
                    }
                }
                Ok(Value::Object(object))
            }
            Some('-' | '0'..='9') => {
                let before = self.0;
                self.number()?;
                Ok(Value::Number(
                    before[..before.len() - self.0.len()].to_owned(),
                ))
            }
            _ if self.take("true") => Ok(Value::Boolean(true)),
            _ if self.take("false") => Ok(Value::Boolean(false)),
            _ if self.take("null") => Ok(Value::Null),
            _ => Err(InvalidJson),
        }
    }

    fn collection<T>(
        &mut self,
        end: &str,
        mut item: impl FnMut(&mut Self) -> Result<T, InvalidJson>,
    ) -> Result<Vec<T>, InvalidJson> {
        self.next()?;
        self.peek();
        let mut items = Vec::new();
        if !self.take(end) {
            loop {
                items.push(item(self)?);
                self.peek();
                if self.take(end) {
                    break;
                }
                if !self.take(",") {
                    return Err(InvalidJson);
                }
            }
        }
        Ok(items)
    }
}
