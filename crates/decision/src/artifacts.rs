//! Exact bytes a record points to, such as a patch. They stay out of the record
//! and out of its prose, in the memory of one request.

use std::{collections::BTreeMap, fmt};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zipthink_core::{PrincipalId, ProjectId, RunId, SourceCaller, Unavailable};

const MAX_ITEM_BYTES: usize = 1 << 20;
const MAX_TOTAL_BYTES: usize = 8 << 20;
const MAX_ITEMS: usize = 64;

pub(crate) fn is_hex(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(crate) fn is_handle(text: &str) -> bool {
    text.strip_prefix("art_").is_some_and(is_hex)
}

pub(crate) fn is_digest(text: &str) -> bool {
    is_hex(text)
}

/// `type/subtype` in lowercase, without parameters.
pub(crate) fn is_media_type(text: &str) -> bool {
    let part = |p: &str| {
        !p.is_empty()
            && p.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b".+-".contains(&b))
    };
    text.len() <= 127
        && text
            .split_once('/')
            .is_some_and(|(kind, sub)| part(kind) && part(sub))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A reference to one artifact. It grants nothing by itself.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactLink {
    #[serde(rename = "ref")]
    pub handle: String,
    pub media_type: String,
    /// In bytes.
    pub length: u64,
    /// Lowercase hex of the SHA-256 of the bytes.
    pub sha256: String,
}

impl fmt::Debug for ArtifactLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ArtifactLink(<{} bytes redacted>)", self.length)
    }
}

/// Whose artifacts these are, from server-side facts only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactScope {
    pub project: ProjectId,
    pub principal: PrincipalId,
    pub run: RunId,
}

impl ArtifactScope {
    pub fn of(caller: &SourceCaller) -> Self {
        Self {
            project: caller.project().clone(),
            principal: caller.principal().clone(),
            run: caller.run.clone(),
        }
    }
}

/// Why bytes were not kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactError {
    InvalidMediaType,
    TooLarge,
    /// No randomness for a handle.
    Unavailable,
}

impl fmt::Display for ArtifactError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidMediaType => "the media type is invalid",
            Self::TooLarge => "the artifact is too large",
            Self::Unavailable => "artifact storage is unavailable",
        })
    }
}

impl std::error::Error for ArtifactError {}

/// The artifacts of one run. They end when it is dropped.
pub struct Artifacts {
    scope: ArtifactScope,
    items: BTreeMap<String, (ArtifactLink, Vec<u8>)>,
    total: usize,
}

impl fmt::Debug for Artifacts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Artifacts({}, {} bytes)", self.items.len(), self.total)
    }
}

impl Artifacts {
    pub fn new(scope: ArtifactScope) -> Self {
        Self {
            scope,
            items: BTreeMap::new(),
            total: 0,
        }
    }

    /// Keeps `bytes` as they are under a new random reference.
    pub fn put(&mut self, media_type: &str, bytes: &[u8]) -> Result<ArtifactLink, ArtifactError> {
        if !is_media_type(media_type) {
            return Err(ArtifactError::InvalidMediaType);
        }
        if bytes.len() > MAX_ITEM_BYTES
            || self.items.len() >= MAX_ITEMS
            || self.total + bytes.len() > MAX_TOTAL_BYTES
        {
            return Err(ArtifactError::TooLarge);
        }
        let mut random = [0u8; 32];
        getrandom::fill(&mut random).map_err(|_| ArtifactError::Unavailable)?;
        let link = ArtifactLink {
            handle: format!("art_{}", hex(&random)),
            media_type: media_type.into(),
            length: bytes.len() as u64,
            sha256: hex(&Sha256::digest(bytes)),
        };
        self.total += bytes.len();
        self.items
            .insert(link.handle.clone(), (link.clone(), bytes.to_vec()));
        Ok(link)
    }

    /// The bytes, if the scope is this run's and the whole link is as issued.
    /// Every other case looks the same.
    pub fn read(&self, scope: &ArtifactScope, link: &ArtifactLink) -> Result<&[u8], Unavailable> {
        let (issued, bytes) = self.items.get(&link.handle).ok_or(Unavailable)?;
        let intact =
            *scope == self.scope && issued == link && hex(&Sha256::digest(bytes)) == link.sha256;
        intact.then_some(bytes.as_slice()).ok_or(Unavailable)
    }
}
