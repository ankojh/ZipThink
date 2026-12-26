//! Strict YAML and JSON readers. Both give the same tree and keep number text,
//! so no value ever passes through a float.

use std::{collections::BTreeSet, fmt};

use saphyr_parser::{Event, Parser, ScalarStyle};
use serde::de::{Deserializer as _, MapAccess, Visitor};
use serde_json::value::RawValue;

/// Largest accepted policy document.
pub(crate) const MAX_BYTES: usize = 64 * 1024;
const MAX_DEPTH: usize = 8;

pub(crate) enum Node {
    Null,
    Bool(bool),
    /// The number as written.
    Number(String),
    Text(String),
    List(Vec<Node>),
    /// Keys are unique.
    Map(Vec<(String, Node)>),
}

/// Why a document was rejected, and where. The path holds input keys, so it must
/// be reduced to known names before anyone sees it.
pub(crate) struct Reject {
    pub path: Vec<Step>,
    pub reason: &'static str,
}

#[derive(Clone)]
pub(crate) enum Step {
    Key(String),
    Index(usize),
}

fn reject<T>(path: &[Step], reason: &'static str) -> Result<T, Reject> {
    Err(Reject {
        path: path.to_vec(),
        reason,
    })
}

pub(crate) fn json(text: &str) -> Result<Node, Reject> {
    // This validates the whole syntax; the walk below only splits it.
    match serde_json::from_str::<&RawValue>(text) {
        Ok(raw) => walk(raw, &mut Vec::new()),
        Err(_) => reject(&[], "invalid_json"),
    }
}

/// Members of one JSON object, duplicates included.
struct Members;

impl<'de> Visitor<'de> for Members {
    type Value = Vec<(String, &'de RawValue)>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an object")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
        let mut members = Vec::new();
        while let Some(member) = map.next_entry()? {
            members.push(member);
        }
        Ok(members)
    }
}

fn walk(raw: &RawValue, path: &mut Vec<Step>) -> Result<Node, Reject> {
    let text = raw.get();
    if path.len() > MAX_DEPTH {
        return reject(path, "too_deep");
    }
    let invalid = |path: &[Step]| Reject {
        path: path.to_vec(),
        reason: "invalid_json",
    };
    Ok(match text.as_bytes().first() {
        Some(b'{') => {
            let members = serde_json::Deserializer::from_str(text)
                .deserialize_map(Members)
                .map_err(|_| invalid(path))?;
            let mut seen = BTreeSet::new();
            let mut map = Vec::new();
            for (key, value) in members {
                path.push(Step::Key(key.clone()));
                if !seen.insert(key.clone()) {
                    return reject(path, "duplicate_key");
                }
                map.push((key, walk(value, path)?));
                path.pop();
            }
            Node::Map(map)
        }
        Some(b'[') => {
            let items: Vec<&RawValue> = serde_json::from_str(text).map_err(|_| invalid(path))?;
            let mut list = Vec::new();
            for (index, item) in items.into_iter().enumerate() {
                path.push(Step::Index(index));
                list.push(walk(item, path)?);
                path.pop();
            }
            Node::List(list)
        }
        Some(b'"') => Node::Text(serde_json::from_str(text).map_err(|_| invalid(path))?),
        Some(b't') => Node::Bool(true),
        Some(b'f') => Node::Bool(false),
        Some(b'n') => Node::Null,
        _ => Node::Number(text.into()),
    })
}

/// One YAML document. Aliases, anchors and tags are refused, so a small input
/// cannot expand into a large tree.
pub(crate) fn yaml(text: &str) -> Result<Node, Reject> {
    let mut events = Parser::new_from_str(text);
    let mut next = move || match events.next() {
        Some(Ok((event, _))) => Ok(event),
        _ => reject(&[], "invalid_yaml"),
    };
    loop {
        match next()? {
            Event::StreamStart | Event::Nothing => {}
            Event::DocumentStart(_) => break,
            _ => return reject(&[], "empty_document"),
        }
    }
    let first = next()?;
    let root = node(first, &mut next, &mut Vec::new())?;
    if !matches!(next()?, Event::DocumentEnd) || !matches!(next()?, Event::StreamEnd) {
        return reject(&[], "multiple_documents");
    }
    Ok(root)
}

fn node<'a>(
    event: Event<'a>,
    next: &mut impl FnMut() -> Result<Event<'a>, Reject>,
    path: &mut Vec<Step>,
) -> Result<Node, Reject> {
    if path.len() > MAX_DEPTH {
        return reject(path, "too_deep");
    }
    Ok(match event {
        Event::Alias(_) => return reject(path, "alias_not_allowed"),
        Event::Scalar(_, _, anchor, _)
        | Event::SequenceStart(anchor, _)
        | Event::MappingStart(anchor, _)
            if anchor != 0 =>
        {
            return reject(path, "alias_not_allowed");
        }
        Event::Scalar(_, _, _, Some(_))
        | Event::SequenceStart(_, Some(_))
        | Event::MappingStart(_, Some(_)) => return reject(path, "tag_not_allowed"),
        Event::Scalar(value, ScalarStyle::Plain, ..) => plain(&value),
        Event::Scalar(value, ..) => Node::Text(value.into_owned()),
        Event::SequenceStart(..) => {
            let mut list = Vec::new();
            loop {
                let event = next()?;
                if matches!(event, Event::SequenceEnd) {
                    break Node::List(list);
                }
                path.push(Step::Index(list.len()));
                list.push(node(event, next, path)?);
                path.pop();
            }
        }
        Event::MappingStart(..) => {
            let mut seen = BTreeSet::new();
            let mut map = Vec::new();
            loop {
                let key = match next()? {
                    Event::MappingEnd => break Node::Map(map),
                    Event::Scalar(key, _, 0, None) => key.into_owned(),
                    Event::Alias(_) => return reject(path, "alias_not_allowed"),
                    _ => return reject(path, "unsupported_key"),
                };
                path.push(Step::Key(key.clone()));
                if !seen.insert(key.clone()) {
                    return reject(path, "duplicate_key");
                }
                let value = next()?;
                map.push((key, node(value, next, path)?));
                path.pop();
            }
        }
        _ => return reject(path, "invalid_yaml"),
    })
}

/// Resolves an unquoted scalar.
fn plain(value: &str) -> Node {
    let numeric = value.bytes().any(|b| b.is_ascii_digit())
        && value.starts_with(|c: char| c.is_ascii_digit() || "+-.".contains(c))
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || b"+-._eE".contains(&b));
    match value {
        "" | "~" | "null" | "Null" | "NULL" => Node::Null,
        "true" | "True" | "TRUE" => Node::Bool(true),
        "false" | "False" | "FALSE" => Node::Bool(false),
        _ if numeric => Node::Number(value.into()),
        _ => Node::Text(value.into()),
    }
}
