//! The types of policy settings: how each is read, written and described.

use std::{collections::BTreeSet, fmt};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::document::Node;

/// A rejected value. `index` locates a list item.
pub struct Invalid {
    pub(super) index: Option<usize>,
    pub(super) reason: &'static str,
}

fn invalid<T>(reason: &'static str) -> Result<T, Invalid> {
    Err(Invalid {
        index: None,
        reason,
    })
}

pub(super) trait Setting: Clone + PartialEq {
    fn read(node: &Node) -> Result<Self, Invalid>;
    /// The canonical form.
    fn write(&self) -> Value;
    fn schema() -> Value;
}

macro_rules! choices {
    ($($(#[$doc:meta])* $name:ident { $($(#[$vdoc:meta])* $variant:ident = $text:literal,)* })*) => {$(
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
        pub enum $name {
            $($(#[$vdoc])* $variant,)*
        }

        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant,)*];

            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text,)*
                }
            }
        }

        impl Setting for $name {
            fn read(node: &Node) -> Result<Self, Invalid> {
                match node {
                    Node::Text(text) => match text.as_str() {
                        $($text => Ok(Self::$variant),)*
                        _ => invalid("unknown_value"),
                    },
                    _ => invalid("expected_string"),
                }
            }

            fn write(&self) -> Value {
                self.as_str().into()
            }

            fn schema() -> Value {
                json!({ "enum": [$($text,)*] })
            }
        }
    )*};
}

// Where the order matters, variants go from most restrictive to least.
choices! {
    /// How far ZipThink may act.
    Mode {
        /// Local checks and one unchanged main request.
        Observe = "observe",
        /// Also separate jobs over approved frozen cases.
        Compare = "compare",
        /// Also transform live traffic that has passed its gate.
        Active = "active",
    }
    /// Which transformations are allowed. See `Strategy::covers`.
    Strategy {
        Direct = "direct",
        Input = "input",
        Output = "output",
        Both = "both",
        Handoff = "handoff",
        Adaptive = "adaptive",
    }
    /// Who reads the answer.
    Audience {
        Human = "human",
        Agent = "agent",
    }
    /// `Exact` requires native delivery of the answer format.
    Format {
        Auto = "auto",
        Exact = "exact",
    }
    Streaming {
        Preserve = "preserve",
        Buffered = "buffered",
    }
    /// How long source text stays recoverable.
    Retention {
        Request = "request",
        Task = "task",
        Session = "session",
    }
    /// What may be written to disk, apart from captured content.
    Storage {
        None = "none",
        Metadata = "metadata",
    }
    /// A class of text that must stay byte for byte.
    ExactSpan {
        Code = "code",
        Diff = "diff",
        Quote = "quote",
        Identifier = "identifier",
        Number = "number",
        Date = "date",
        Negation = "negation",
        Schema = "schema",
    }
}

impl Strategy {
    /// Whether permitting `self` also permits `other`. Direct is always permitted.
    pub fn covers(self, other: Self) -> bool {
        other == self
            || other == Self::Direct
            || self == Self::Adaptive
            || (self == Self::Both && matches!(other, Self::Input | Self::Output))
    }
}

impl Setting for bool {
    fn read(node: &Node) -> Result<Self, Invalid> {
        match node {
            Node::Bool(value) => Ok(*value),
            _ => invalid("expected_boolean"),
        }
    }

    fn write(&self) -> Value {
        (*self).into()
    }

    fn schema() -> Value {
        json!({ "type": "boolean" })
    }
}

fn integer(node: &Node, max: u64) -> Result<u64, Invalid> {
    match node {
        Node::Number(text) if text.starts_with('-') => invalid("negative"),
        Node::Number(text) if text.bytes().all(|b| b.is_ascii_digit()) => {
            match text.parse::<u64>() {
                Ok(value) if value <= max => Ok(value),
                _ => invalid("too_large"),
            }
        }
        _ => invalid("expected_integer"),
    }
}

const MAX_COUNT: u64 = 1000;
const MAX_DEADLINE_MS: u64 = 86_400_000;

/// A call or retry count, at most 1000.
impl Setting for u32 {
    fn read(node: &Node) -> Result<Self, Invalid> {
        integer(node, MAX_COUNT).map(|value| value as u32)
    }

    fn write(&self) -> Value {
        (*self).into()
    }

    fn schema() -> Value {
        json!({ "type": "integer", "minimum": 0, "maximum": MAX_COUNT })
    }
}

/// A duration in milliseconds, at most one day.
impl Setting for u64 {
    fn read(node: &Node) -> Result<Self, Invalid> {
        integer(node, MAX_DEADLINE_MS)
    }

    fn write(&self) -> Value {
        (*self).into()
    }

    fn schema() -> Value {
        json!({ "type": "integer", "minimum": 0, "maximum": MAX_DEADLINE_MS })
    }
}

/// Decimal places kept by [`Usd`] and [`Fraction`].
const PLACES: usize = 9;
const ONE: u64 = 1_000_000_000;

/// Parses `digits[.digits]` into billionths, without rounding.
fn billionths(text: &str) -> Result<u64, &'static str> {
    if text.starts_with('-') {
        return Err("negative");
    }
    let (whole, part) = match text.split_once('.') {
        Some((_, "")) => return Err("expected_decimal"),
        Some(split) => split,
        None => (text, ""),
    };
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if whole.is_empty() || !digits(whole) || !digits(part) {
        return Err("expected_decimal");
    }
    if part.len() > PLACES {
        return Err("too_precise");
    }
    let part: u64 = format!("{part:0<PLACES$}")
        .parse()
        .map_err(|_| "expected_decimal")?;
    whole
        .parse::<u64>()
        .ok()
        .and_then(|whole| whole.checked_mul(ONE)?.checked_add(part))
        .filter(|&total| total <= i64::MAX as u64)
        .ok_or("too_large")
}

/// At least `keep` decimals, then no trailing zeros.
fn decimal(billionths: u64, keep: usize) -> String {
    let mut part = format!("{:09}", billionths % ONE);
    while part.len() > keep && part.ends_with('0') {
        part.pop();
    }
    format!("{}.{part}", billionths / ONE)
}

/// Quoted or unquoted decimal text.
fn read_decimal(node: &Node) -> Result<u64, Invalid> {
    match node {
        Node::Number(text) | Node::Text(text) => billionths(text).or_else(invalid),
        _ => invalid("expected_decimal"),
    }
}

fn decimal_schema() -> Value {
    json!({
        "type": ["string", "number"],
        "minimum": 0,
        "pattern": "^[0-9]+(\\.[0-9]{1,9})?$"
    })
}

/// US dollars as a whole number of nanodollars (10^-9 USD). Never a float.
/// Serializes as that integer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "u64", into = "u64")]
pub struct Usd(u64);

impl TryFrom<u64> for Usd {
    type Error = &'static str;

    fn try_from(nanos: u64) -> Result<Self, Self::Error> {
        Self::from_nanos(nanos).ok_or("too_large")
    }
}

impl From<Usd> for u64 {
    fn from(amount: Usd) -> u64 {
        amount.0
    }
}

impl Usd {
    /// `None` above `i64::MAX`, so every amount fits a signed database column.
    pub fn from_nanos(nanos: u64) -> Option<Self> {
        (nanos <= i64::MAX as u64).then_some(Self(nanos))
    }

    /// Parses decimal dollars such as `0.125`, without rounding. `None` for a
    /// sign, an exponent, more than nine decimals or an amount too large.
    pub fn parse(text: &str) -> Option<Self> {
        billionths(text).ok().map(Self)
    }

    pub fn nanos(self) -> u64 {
        self.0
    }
}

impl fmt::Display for Usd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&decimal(self.0, 2))
    }
}

impl Setting for Usd {
    fn read(node: &Node) -> Result<Self, Invalid> {
        read_decimal(node).map(Self)
    }

    fn write(&self) -> Value {
        self.to_string().into()
    }

    fn schema() -> Value {
        decimal_schema()
    }
}

/// A share from 0 to 1 in billionths.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Fraction(u32);

impl Fraction {
    /// `None` above one.
    pub fn from_billionths(value: u32) -> Option<Self> {
        (u64::from(value) <= ONE).then_some(Self(value))
    }

    /// A decimal string from 0 to 1.
    pub fn parse(text: &str) -> Option<Self> {
        Self::read(&Node::Text(text.into())).ok()
    }

    pub fn billionths(self) -> u32 {
        self.0
    }
}

impl fmt::Display for Fraction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&decimal(self.0.into(), 1))
    }
}

impl Setting for Fraction {
    fn read(node: &Node) -> Result<Self, Invalid> {
        let value = read_decimal(node)?;
        if value > ONE {
            return invalid("above_one");
        }
        Ok(Self(value as u32))
    }

    fn write(&self) -> Value {
        self.to_string().into()
    }

    fn schema() -> Value {
        let mut schema = decimal_schema();
        schema["maximum"] = 1.into();
        schema["pattern"] = "^(0(\\.[0-9]{1,9})?|1(\\.0{1,9})?)$".into();
        schema
    }
}

const MAX_ALIAS: usize = 64;
const MAX_ITEMS: usize = 256;

/// The name of a configured model or connection. It cannot hold a path, a URL
/// or an environment reference.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Alias(String);

impl Alias {
    /// The main role value that keeps the caller's model.
    pub const REQUESTED: &'static str = "requested";
    /// The helper role value that uses no model.
    pub const NONE: &'static str = "none";

    /// 1 to 64 ASCII letters, digits, `.`, `_`, `:` or `-`.
    pub fn new(value: &str) -> Option<Self> {
        let valid = (1..=MAX_ALIAS).contains(&value.len())
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b));
        valid.then(|| Self(value.into()))
    }

    pub(super) fn reserved(value: &str) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether this names a model, not `requested` or `none`.
    pub fn is_model(&self) -> bool {
        self.0 != Self::REQUESTED && self.0 != Self::NONE
    }
}

impl Setting for Alias {
    fn read(node: &Node) -> Result<Self, Invalid> {
        match node {
            Node::Text(text) => Alias::new(text).map_or_else(|| invalid("invalid_alias"), Ok),
            _ => invalid("expected_string"),
        }
    }

    fn write(&self) -> Value {
        self.as_str().into()
    }

    fn schema() -> Value {
        json!({ "type": "string", "pattern": "^[A-Za-z0-9._:-]{1,64}$" })
    }
}

/// A sorted set. Repeated items are one item.
impl<T: Setting + Ord> Setting for BTreeSet<T> {
    fn read(node: &Node) -> Result<Self, Invalid> {
        let Node::List(items) = node else {
            return invalid("expected_list");
        };
        if items.len() > MAX_ITEMS {
            return invalid("too_many_items");
        }
        items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                T::read(item).map_err(|error| Invalid {
                    index: Some(index),
                    ..error
                })
            })
            .collect()
    }

    fn write(&self) -> Value {
        self.iter().map(Setting::write).collect()
    }

    fn schema() -> Value {
        json!({ "type": "array", "maxItems": MAX_ITEMS, "items": T::schema() })
    }
}
