//! Pinned rate sheets, charges and reservation bounds.
//!
//! Rates are dollars per million tokens (tools: per thousand uses). Components
//! are kept exact in units of 10^-15 USD. Each charge or bound divides once, at
//! the end, rounding up to a nanodollar.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use serde::{Deserialize, Serialize};
use zipthink_core::{Measure, policy::Usd};

use crate::usage::{Measurement, Problem, Tool};

/// Exact units (10^-15 USD) in one nanodollar.
const PER_NANO: u128 = 1_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Input,
    CacheRead,
    #[serde(rename = "cache_write_5m")]
    CacheWrite5m,
    #[serde(rename = "cache_write_1h")]
    CacheWrite1h,
    /// A write whose lifetime was not reported.
    CacheWrite,
    Output,
    Tool(Tool),
}

/// A rate sheet that cannot be used. Carries a row number, not file text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SheetError {
    /// Not the expected JSON, or a missing source or version.
    Malformed,
    /// A bad currency, date, range or decimal in this row.
    InvalidRow(usize),
    /// Two rows that could both price the same call.
    Overlap(usize, usize),
}

impl fmt::Display for SheetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed => f.write_str("malformed rate sheet"),
            Self::InvalidRow(row) => write!(f, "invalid rate row {row}"),
            Self::Overlap(a, b) => write!(f, "rate rows {a} and {b} overlap"),
        }
    }
}

impl std::error::Error for SheetError {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SheetFile {
    version: String,
    synthetic: bool,
    source_url: Option<String>,
    read_on: Option<String>,
    #[serde(default)]
    disabled: bool,
    rows: Vec<RowFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RowFile {
    connection: String,
    model: String,
    currency: String,
    tier: String,
    location: String,
    effective_from: String,
    effective_until: Option<String>,
    input_above: Option<u64>,
    input_up_to: Option<u64>,
    per_mtok: BTreeMap<Category, String>,
    #[serde(default)]
    per_thousand: BTreeMap<Tool, String>,
}

#[derive(Debug, Clone)]
struct Row {
    /// Connection, model, currency, tier, location.
    key: [String; 5],
    effective_from: String,
    /// Half-open validity in Unix milliseconds.
    from_ms: u64,
    until_ms: u64,
    above: Option<u64>,
    up_to: Option<u64>,
    /// Token rates per million and tool rates per thousand.
    rates: BTreeMap<Category, Usd>,
}

impl Row {
    fn holds(&self, input: u64) -> bool {
        self.above.is_none_or(|above| input > above) && self.up_to.is_none_or(|top| input <= top)
    }

    fn overlaps(&self, other: &Row) -> bool {
        let low = |row: &Row| row.above.map_or(0, |n| u128::from(n) + 1);
        let high = |row: &Row| row.up_to.map_or(u128::MAX, u128::from);
        self.key == other.key
            && self.from_ms < other.until_ms
            && other.from_ms < self.until_ms
            && low(self) <= high(other)
            && low(other) <= high(self)
    }
}

/// One immutable rate revision.
#[derive(Debug, Clone)]
pub struct RateSheet {
    version: String,
    synthetic: bool,
    source_url: Option<String>,
    read_on: Option<String>,
    disabled: bool,
    rows: Vec<Row>,
}

/// What to price: where the call goes and under which terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Query<'a> {
    /// The billing route the rows are for, such as `openai-api`. A
    /// subscription or local connection has no rows, so it is never metered.
    pub connection: &'a str,
    /// The pinned model snapshot.
    pub model: &'a str,
    pub currency: &'a str,
    /// Such as `standard`. A reported tier replaces it.
    pub tier: &'a str,
    /// Such as `global`.
    pub location: &'a str,
}

impl<'a> Query<'a> {
    /// The terms of every call ZipThink prices: a priced request that asks for
    /// another tier is refused.
    pub fn standard(connection: &'a str, model: &'a str) -> Self {
        Self {
            connection,
            model,
            currency: "USD",
            tier: Self::TIER,
            location: Self::LOCATION,
        }
    }

    pub const TIER: &'static str = "standard";
    pub const LOCATION: &'static str = "global";
}

/// The rate revision and row that priced a charge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RateRef {
    pub version: String,
    pub synthetic: bool,
    pub source_url: Option<String>,
    pub read_on: Option<String>,
    pub effective_from: String,
    /// The context bracket, on total input.
    pub input_above: Option<u64>,
    pub input_up_to: Option<u64>,
}

/// One nonoverlapping part of a charge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub category: Category,
    /// Tokens, or tool uses.
    pub quantity: u64,
    /// Per million tokens, or per thousand tool uses.
    pub rate: Usd,
    /// Unrounded, in 10^-15 USD.
    #[serde(with = "decimal_text")]
    pub exact: u128,
}

mod decimal_text {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(value: &u128, to: S) -> Result<S::Ok, S::Error> {
        to.collect_str(value)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<u128, D::Error> {
        String::deserialize(from)?.parse().map_err(D::Error::custom)
    }
}

/// Why a charge is not complete.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Gap {
    Usage(Problem),
    /// A counter that applies was not reported.
    UnknownCounter(Category),
    /// No row for this connection, model, tier, location, time and size.
    NoRow,
    /// The row has no rate for something that was used.
    NoRate(Category),
    Overflow,
}

/// The priced record of one call. It holds its rates, so a later sheet cannot
/// change it. These are local calculations; see [`reconcile`] for invoices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageV1 {
    pub version: u32,
    pub measurement: Measurement,
    pub connection: String,
    pub model: String,
    pub currency: String,
    pub tier: String,
    pub location: String,
    pub observed_at_ms: u64,
    pub rate: Option<RateRef>,
    pub items: Vec<Item>,
    /// The priced items. A lower bound when `total` is unknown.
    pub known_amount: Usd,
    /// `Measured` from provider counters, `Estimated` from predicted ones,
    /// otherwise `Unknown`. Never a partial or zero stand-in.
    pub total: Measure<Usd>,
    pub gaps: BTreeSet<Gap>,
}

/// What a request can use at most.
#[derive(Debug, Clone, Copy)]
pub struct Limits<'a> {
    /// All input, including anything cached and anything tools add.
    pub max_input_tokens: u64,
    pub max_output_tokens: u64,
    /// Every paid tool the request permits, with its use limit if it has one.
    pub tools: &'a [(Tool, Option<u64>)],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reservation {
    pub amount: Usd,
    pub currency: String,
    pub rate_version: String,
}

/// Why no safe bound exists. A capped call must then be denied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unbounded {
    /// The sheet is withdrawn for new calls.
    Disabled,
    /// No rows cover every input size up to the limit.
    NoRow,
    NoRate(Category),
    /// A paid tool without a use limit.
    Tool(Tool),
    Overflow,
}

impl fmt::Display for Unbounded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "no safe cost bound: {self:?}")
    }
}

impl std::error::Error for Unbounded {}

impl RateSheet {
    /// Reads and checks one sheet (`config/prices/`).
    pub fn parse(json: &str) -> Result<Self, SheetError> {
        let file: SheetFile = serde_json::from_str(json).map_err(|_| SheetError::Malformed)?;
        let sourced = file.source_url.is_some() && file.read_on.is_some();
        if file.version.is_empty() || !(file.synthetic || sourced) {
            return Err(SheetError::Malformed);
        }
        let mut rows: Vec<Row> = Vec::with_capacity(file.rows.len());
        for (index, raw) in file.rows.into_iter().enumerate() {
            let row = row(raw).ok_or(SheetError::InvalidRow(index))?;
            if let Some(other) = rows.iter().position(|other| other.overlaps(&row)) {
                return Err(SheetError::Overlap(other, index));
            }
            rows.push(row);
        }
        Ok(Self {
            version: file.version,
            synthetic: file.synthetic,
            source_url: file.source_url,
            read_on: file.read_on,
            disabled: file.disabled,
            rows,
        })
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    fn rows<'a>(&'a self, key: [&'a str; 5], at_ms: u64) -> impl Iterator<Item = &'a Row> {
        self.rows.iter().filter(move |row| {
            row.key.iter().eq(key.iter()) && row.from_ms <= at_ms && at_ms < row.until_ms
        })
    }

    /// Prices one call as of `observed_at_ms`. A disabled sheet still prices,
    /// so that an earlier call can be replayed.
    pub fn price(&self, query: &Query, measured: &Measurement, observed_at_ms: u64) -> UsageV1 {
        let tier = measured.service_tier.as_deref().unwrap_or(query.tier);
        let usage = measured.usage();
        let mut gaps: BTreeSet<Gap> = measured.problems().into_iter().map(Gap::Usage).collect();

        // The bracket is chosen on all input, before cache charges are split.
        let count = |measure: Measure<u64>| match measure {
            Measure::Absent => Some(0),
            Measure::Unknown => None,
            Measure::Estimated(n) | Measure::Measured(n) => Some(n),
        };
        let total_input = [
            usage.input_tokens,
            usage.cache_read_tokens,
            usage.cache_write_tokens,
        ]
        .into_iter()
        .try_fold(0u64, |sum, part| sum.checked_add(count(part)?));
        let key = [
            query.connection,
            query.model,
            query.currency,
            tier,
            query.location,
        ];
        let row = self
            .rows(key, observed_at_ms)
            .find(|row| match total_input {
                Some(input) => row.holds(input),
                // Without a size, only a row with no bracket is certain.
                None => row.above.is_none() && row.up_to.is_none(),
            });
        if row.is_none() {
            gaps.insert(Gap::NoRow);
        }

        let c = &measured.counters;
        let lifetimes = [c.cache_write_5m, c.cache_write_1h];
        let other_writes = match usage.cache_write_tokens {
            Measure::Measured(n) | Measure::Estimated(n) => Some(
                // `usage` has checked that the lifetimes fit inside the total.
                n - lifetimes.iter().map(|n| n.unwrap_or(0)).sum::<u64>(),
            ),
            _ => None,
        };
        let usable = count(usage.cache_write_tokens).is_some();
        let mut quantities = Vec::new();
        for (category, measure) in [
            (Category::Input, usage.input_tokens),
            (Category::CacheRead, usage.cache_read_tokens),
            (Category::Output, usage.output_tokens),
        ] {
            match count(measure) {
                Some(n) => quantities.push((category, n)),
                None => {
                    gaps.insert(Gap::UnknownCounter(category));
                }
            }
        }
        if usable {
            quantities.extend([
                (Category::CacheWrite5m, lifetimes[0].unwrap_or(0)),
                (Category::CacheWrite1h, lifetimes[1].unwrap_or(0)),
                (Category::CacheWrite, other_writes.unwrap_or(0)),
            ]);
        } else {
            gaps.insert(Gap::UnknownCounter(Category::CacheWrite));
        }
        quantities.extend(
            [
                (Tool::WebSearch, c.web_search),
                (Tool::WebFetch, c.web_fetch),
                (Tool::CodeExecution, c.code_execution),
            ]
            .map(|(tool, n)| (Category::Tool(tool), n.unwrap_or(0))),
        );
        quantities.sort_unstable();

        let mut items = Vec::new();
        let mut sum = 0u128;
        for (category, quantity) in quantities.into_iter().filter(|&(_, n)| n > 0) {
            let Some(row) = row else { break };
            let Some(&rate) = row.rates.get(&category) else {
                gaps.insert(Gap::NoRate(category));
                continue;
            };
            match exact(category, quantity, rate).and_then(|e| Some((e, sum.checked_add(e)?))) {
                Some((exact, next)) => {
                    sum = next;
                    items.push(Item {
                        category,
                        quantity,
                        rate,
                        exact,
                    });
                }
                None => {
                    gaps.insert(Gap::Overflow);
                }
            }
        }
        let rounded = round_up(sum);
        if rounded.is_none() {
            gaps.insert(Gap::Overflow);
        }
        // Saturates, so an overflow never reads as free.
        let known_amount = rounded
            .unwrap_or_else(|| Usd::from_nanos(i64::MAX as u64).expect("the largest amount"));
        let estimated = [
            usage.input_tokens,
            usage.cache_read_tokens,
            usage.cache_write_tokens,
            usage.output_tokens,
        ]
        .iter()
        .any(|m| matches!(m, Measure::Estimated(_)));
        let total = match (gaps.is_empty(), estimated) {
            (false, _) => Measure::Unknown,
            (true, true) => Measure::Estimated(known_amount),
            (true, false) => Measure::Measured(known_amount),
        };
        UsageV1 {
            version: 1,
            measurement: measured.clone(),
            connection: query.connection.into(),
            model: query.model.into(),
            currency: query.currency.into(),
            tier: tier.into(),
            location: query.location.into(),
            observed_at_ms,
            rate: row.map(|row| RateRef {
                version: self.version.clone(),
                synthetic: self.synthetic,
                source_url: self.source_url.clone(),
                read_on: self.read_on.clone(),
                effective_from: row.effective_from.clone(),
                input_above: row.above,
                input_up_to: row.up_to,
            }),
            items,
            known_amount,
            total,
            gaps,
        }
    }

    /// The most a call within `limits` can cost, rounded up: every input token
    /// at the dearest input or cache rate, in the dearest reachable bracket.
    /// `query` must name the dearest tier and location the call may get.
    pub fn upper_bound(
        &self,
        query: &Query,
        limits: &Limits,
        at_ms: u64,
    ) -> Result<Reservation, Unbounded> {
        if self.disabled {
            return Err(Unbounded::Disabled);
        }
        let key = [
            query.connection,
            query.model,
            query.currency,
            query.tier,
            query.location,
        ];
        let mut rows: Vec<&Row> = self.rows(key, at_ms).collect();
        rows.sort_by_key(|row| row.above);
        // The smallest input size that no row seen so far covers.
        let mut next = 0u64;
        let mut worst = 0u128;
        for row in rows {
            if row.above.map_or(0, |above| above.saturating_add(1)) != next {
                break;
            }
            let top = row.up_to.map_or(limits.max_input_tokens, |top| {
                top.min(limits.max_input_tokens)
            });
            worst = worst.max(bound(row, top, limits)?);
            if row.up_to.is_none_or(|top| top >= limits.max_input_tokens) {
                return Ok(Reservation {
                    amount: round_up(worst).ok_or(Unbounded::Overflow)?,
                    currency: query.currency.into(),
                    rate_version: self.version.clone(),
                });
            }
            next = top.saturating_add(1);
        }
        Err(Unbounded::NoRow)
    }
}

fn bound(row: &Row, input: u64, limits: &Limits) -> Result<u128, Unbounded> {
    let rate = |category| {
        row.rates
            .get(&category)
            .copied()
            .ok_or(Unbounded::NoRate(category))
    };
    let mut dearest = rate(Category::Input)?.max(rate(Category::CacheRead)?);
    // Writes need one rate for any lifetime, or one for each lifetime.
    let writes = match row.rates.get(&Category::CacheWrite) {
        Some(&any) => any,
        None => rate(Category::CacheWrite5m)?.max(rate(Category::CacheWrite1h)?),
    };
    for category in [Category::CacheWrite5m, Category::CacheWrite1h] {
        dearest = dearest.max(row.rates.get(&category).copied().unwrap_or_default());
    }
    dearest = dearest.max(writes);
    let mut parts = vec![
        (Category::Input, input, dearest),
        (
            Category::Output,
            limits.max_output_tokens,
            rate(Category::Output)?,
        ),
    ];
    for &(tool, uses) in limits.tools {
        let category = Category::Tool(tool);
        parts.push((
            category,
            uses.ok_or(Unbounded::Tool(tool))?,
            rate(category)?,
        ));
    }
    parts
        .into_iter()
        .try_fold(0u128, |sum, (category, n, rate)| {
            sum.checked_add(exact(category, n, rate)?)
        })
        .ok_or(Unbounded::Overflow)
}

fn exact(category: Category, quantity: u64, rate: Usd) -> Option<u128> {
    let product = u128::from(quantity).checked_mul(rate.nanos().into())?;
    match category {
        // Nanodollars per thousand, in units of 10^-6 nanodollar.
        Category::Tool(_) => product.checked_mul(1_000),
        // Nanodollars per million tokens are those units already.
        _ => Some(product),
    }
}

fn round_up(exact: u128) -> Option<Usd> {
    Usd::from_nanos(u64::try_from(exact.div_ceil(PER_NANO)).ok()?)
}

fn row(raw: RowFile) -> Option<Row> {
    let currency = raw.currency.len() == 3 && raw.currency.bytes().all(|b| b.is_ascii_uppercase());
    let from_ms = date_ms(&raw.effective_from)?;
    let until_ms = match &raw.effective_until {
        Some(date) => date_ms(date)?,
        None => u64::MAX,
    };
    let bracket = match (raw.input_above, raw.input_up_to) {
        (Some(above), Some(top)) => above < top,
        _ => true,
    };
    if !currency || from_ms >= until_ms || !bracket {
        return None;
    }
    let mut rates = BTreeMap::new();
    for (category, text) in raw.per_mtok {
        if matches!(category, Category::Tool(_)) {
            return None;
        }
        rates.insert(category, Usd::parse(&text)?);
    }
    for (tool, text) in raw.per_thousand {
        if tool == Tool::Other {
            return None;
        }
        rates.insert(Category::Tool(tool), Usd::parse(&text)?);
    }
    Some(Row {
        key: [
            raw.connection,
            raw.model,
            raw.currency,
            raw.tier,
            raw.location,
        ],
        effective_from: raw.effective_from,
        from_ms,
        until_ms,
        above: raw.input_above,
        up_to: raw.input_up_to,
        rates,
    })
}

/// Midnight UTC of a `YYYY-MM-DD` date from 1970 on, in Unix milliseconds.
fn date_ms(date: &str) -> Option<u64> {
    let mut parts = date.split('-');
    let mut part = |len| {
        parts
            .next()
            .filter(|p| p.len() == len && p.bytes().all(|b| b.is_ascii_digit()))?
            .parse::<u64>()
            .ok()
    };
    let (year, month, day) = (part(4)?, part(2)?, part(2)?);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days_in = |month| match month {
        2 => 28 + u64::from(leap),
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if parts.next().is_some()
        || year < 1970
        || !(1..=12).contains(&month)
        || !(1..=days_in(month)).contains(&day)
    {
        return None;
    }
    let leaps = |y: u64| y / 4 - y / 100 + y / 400;
    let days = (year - 1970) * 365 + leaps(year - 1) - leaps(1969)
        + (1..month).map(days_in).sum::<u64>()
        + day
        - 1;
    days.checked_mul(86_400_000)
}

/// What one currency adds up to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Subtotal {
    pub known: Usd,
    /// Charges whose total is unknown.
    pub unresolved: u64,
}

/// Charges added up, currency by currency.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sum(pub BTreeMap<String, Subtotal>);

impl Sum {
    /// One finished amount, or `None` if currencies are mixed or any charge is
    /// unresolved. The subtotals stay readable either way.
    pub fn combined(&self) -> Option<(&str, Usd)> {
        match self.0.iter().next() {
            Some((currency, subtotal)) if self.0.len() == 1 && subtotal.unresolved == 0 => {
                Some((currency, subtotal.known))
            }
            _ => None,
        }
    }
}

/// Adds charges. Pass one per attempt.
pub fn sum<'a>(charges: impl IntoIterator<Item = &'a UsageV1>) -> Sum {
    let mut sum = Sum::default();
    for charge in charges {
        let subtotal = sum.0.entry(charge.currency.clone()).or_default();
        let known = subtotal
            .known
            .nanos()
            .checked_add(charge.known_amount.nanos())
            .and_then(Usd::from_nanos);
        if let Some(known) = known {
            subtotal.known = known;
        }
        if known.is_none() || charge.total == Measure::Unknown {
            subtotal.unresolved += 1;
        }
    }
    sum
}

/// A provider-confirmed amount from an invoice or cost report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub source_id: String,
    pub currency: String,
    pub amount: Usd,
}

/// A receipt beside the calculation it confirms or corrects. The charge itself
/// is not rewritten.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reconciliation {
    pub receipt: Receipt,
    pub calculated_known: Usd,
    pub calculated_total: Measure<Usd>,
}

/// `None` when the currencies differ.
pub fn reconcile(charge: &UsageV1, receipt: Receipt) -> Option<Reconciliation> {
    (charge.currency == receipt.currency).then_some(Reconciliation {
        receipt,
        calculated_known: charge.known_amount,
        calculated_total: charge.total,
    })
}
