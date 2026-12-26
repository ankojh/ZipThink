//! The text a decision's citations are checked against, read from a
//! [`SourceStore`] in the run's own scope.

use zipthink_core::{ByteRange, Resolve, SourceCaller, SourceHandle, SourceStore, policy::Alias};
use zipthink_decision::SourceTexts;

/// A source the run retained and named to the model.
#[derive(Debug, Clone)]
pub struct Retained {
    pub alias: String,
    pub handle: SourceHandle,
    pub revision: u32,
    /// Its whole length.
    pub bytes: u64,
}

/// Each source at its pinned revision. One that is unknown, another caller's,
/// revoked, changed, too large to read at once or not text is left out, so a
/// claim that cites it does not resolve, whatever the cause.
pub async fn source_texts(
    store: &dyn SourceStore,
    caller: &SourceCaller,
    destination: &Alias,
    sources: &[Retained],
) -> SourceTexts {
    let mut texts = SourceTexts::default();
    for source in sources {
        let read = Resolve {
            handle: source.handle.clone(),
            revision: source.revision,
            ranges: vec![ByteRange::new(0, source.bytes)],
            destination: destination.clone(),
        };
        let Ok(found) = store.resolve(caller, &read).await else {
            continue;
        };
        if let Ok(text) = std::str::from_utf8(found.bytes()) {
            texts.insert(&source.alias, source.handle.clone(), source.revision, text);
        }
    }
    texts
}
