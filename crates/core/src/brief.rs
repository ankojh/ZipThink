//! The shape of an input brief, `contracts/v1/brief.schema.json`. A helper model
//! writes a [`BriefDraft`]; ZipThink makes a [`BriefV1`] of it by adding the
//! version and where each handle points. Trust, role, destinations and
//! verification are in neither, so no reply can set them.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::sources::ByteRange;

/// One statement and the handles of the sources it rewrites.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BriefClause {
    pub text: String,
    pub refs: Vec<String>,
}

impl fmt::Debug for BriefClause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BriefClause")
            .field("refs", &self.refs.len())
            .finish_non_exhaustive()
    }
}

/// What a handle stands for: decoded bytes of one block of the request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BriefSource {
    pub id: String,
    pub block: String,
    pub range: ByteRange,
}

/// Everything a helper may write. Unknown and repeated fields are rejected.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BriefDraft {
    #[serde(default)]
    pub goal: Option<BriefClause>,
    #[serde(default)]
    pub constraints: Vec<BriefClause>,
    #[serde(default)]
    pub evidence: Vec<BriefClause>,
    #[serde(default)]
    pub assumptions: Vec<BriefClause>,
    #[serde(default)]
    pub open_questions: Vec<BriefClause>,
}

/// An unverified brief of the sources of one request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BriefV1 {
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<BriefClause>,
    pub constraints: Vec<BriefClause>,
    pub evidence: Vec<BriefClause>,
    pub assumptions: Vec<BriefClause>,
    pub open_questions: Vec<BriefClause>,
    pub source_refs: Vec<BriefSource>,
}
