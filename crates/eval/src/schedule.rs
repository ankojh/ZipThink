//! The order in which a job's cells are created and, by one worker, run.
//!
//! The order is a function of the seed and the names only, through SHA-256, so
//! one seed gives the same stored schedule in every version that keeps
//! [`ORDER_VERSION`].

use zipthink_core::Fingerprint;

use crate::jobs::Stratum;

pub const ORDER_VERSION: &str = "zipthink.order.1";

/// One cell of a schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slot {
    pub case_id: String,
    pub variant_id: String,
    pub repeat: u32,
    pub cache_stratum: Stratum,
}

/// Every cell, by repeat, then case ID, then cache stratum. Within those the
/// seed permutes the variants once per case and stratum, and each repeat starts
/// one place further on, so that over as many repeats as there are variants
/// each starts once.
pub fn schedule(
    seed: u64,
    cases: &[&str],
    variants: &[String],
    repeats: u32,
    strata: &[Stratum],
) -> Vec<Slot> {
    let mut cases = cases.to_vec();
    cases.sort_unstable();
    let mut slots = Vec::new();
    for repeat in 0..repeats {
        for case in &cases {
            for stratum in strata {
                let mut order: Vec<&String> = variants.iter().collect();
                order.sort_by_cached_key(|variant| rank(seed, case, *stratum, variant));
                if !order.is_empty() {
                    let start = repeat as usize % order.len();
                    order.rotate_left(start);
                }
                slots.extend(order.into_iter().map(|variant| Slot {
                    case_id: (*case).to_owned(),
                    variant_id: variant.clone(),
                    repeat,
                    cache_stratum: *stratum,
                }));
            }
        }
    }
    slots
}

fn rank(seed: u64, case: &str, stratum: Stratum, variant: &str) -> [u8; 32] {
    *Fingerprint::of(&[
        ORDER_VERSION.as_bytes(),
        &seed.to_be_bytes(),
        case.as_bytes(),
        stratum.as_str().as_bytes(),
        variant.as_bytes(),
    ])
    .as_bytes()
}
