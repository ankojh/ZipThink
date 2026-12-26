//! Prefix comparison and the cold, warm and unknown cache scenarios.
//!
//! Every state here is a prediction. A hit is observed only in a provider's
//! usage report.

use serde::Serialize;
use zipthink_accounting::Counters;

use crate::estimate::{Body, Target};

/// What the caller predicts about the original prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheState {
    Cold,
    Warm,
    /// Costs span both cold and warm.
    Unknown,
}

/// The lifetime a cache write would ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteTtl {
    FiveMinutes,
    OneHour,
    /// Priced at the dearer of the two.
    Unknown,
}

/// The request as the client sent it: what the cache may hold and what every
/// proposal is compared with.
#[derive(Debug, Clone, Copy)]
pub struct Original<'a> {
    pub body: Body<'a>,
    /// The bytes up to the client's cache marker. Zero is no caching.
    pub stable_prefix: usize,
    pub target: Target<'a>,
    pub state: CacheState,
    pub write: WriteTtl,
}

/// How a proposal's start compares with the original stable prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PrefixMatch {
    /// The original stable prefix, in bytes.
    pub cacheable: usize,
    /// How many of the first bytes are identical.
    pub common: usize,
    /// The same model and the whole prefix unchanged, so a read is possible.
    pub reusable: bool,
}

pub(crate) fn compare(original: &Original, proposal: &[u8], target: &Target) -> PrefixMatch {
    let common = original
        .body
        .0
        .iter()
        .zip(proposal)
        .take_while(|(a, b)| a == b)
        .count();
    let cacheable = original.stable_prefix.min(original.body.0.len());
    let same_cache = target.model == original.target.model
        && target.connection == original.target.connection
        && target.tokenizer == original.target.tokenizer;
    PrefixMatch {
        cacheable,
        common,
        reusable: cacheable > 0 && same_cache && common >= cacheable,
    }
}

/// The ways to count a write of `tokens`. A sheet has either one rate for each
/// lifetime or one for any lifetime, so both forms are offered: within a group
/// the first that prices applies, and the dearest group wins.
pub(crate) fn writes(base: Counters, tokens: u64, ttl: WriteTtl) -> Vec<[Counters; 2]> {
    let any = Counters {
        cache_write: Some(tokens),
        ..base
    };
    let five = Counters {
        cache_write_5m: Some(tokens),
        ..base
    };
    let hour = Counters {
        cache_write_1h: Some(tokens),
        ..base
    };
    match ttl {
        WriteTtl::FiveMinutes => vec![[five, any]],
        WriteTtl::OneHour => vec![[hour, any]],
        WriteTtl::Unknown => vec![[five, any], [hour, any]],
    }
}
