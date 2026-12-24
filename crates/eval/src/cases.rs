//! Versioned evaluation cases, and the only way to load them.
//!
//! A case has three parts that must not mix. `public` is what a model may see,
//! `simulator` is trusted data a runner uses to stand in for tools and
//! sources, and `expected` is the private answer key. Only [`ProviderInput`]
//! goes to a model, and it has no field that could carry the other two.
//!
//! [`Suite::load`] checks everything before it returns a single case: paths,
//! sizes, references, ranges, splits and digests. Errors name case IDs, logical
//! paths and positions, never file content.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::{self, Write as _},
    fs,
    io::Read as _,
    ops::Range,
    path::{Component, Path, PathBuf},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use zipthink_core::{ActionState, Fingerprint, NativeActionId};

const MANIFEST: &str = "manifest.json";
const HISTORY: &str = "history.json";
pub const MAX_CASES: usize = 256;
pub const MAX_FILE_BYTES: u64 = 1 << 20;
pub const MAX_SUITE_BYTES: u64 = 32 << 20;
const MAX_ENTRIES: usize = 1024;

/// Which partition a case belongs to. A family is never in both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Split {
    Development,
    HeldOut,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestV1 {
    /// Format version, `1` or `1.<minor>`.
    pub version: String,
    pub suite_id: String,
    /// Version of the content. Any change to a frozen suite needs a higher one.
    pub revision: u32,
    pub rubric_version: String,
    pub seed: u64,
    pub cases: Vec<ManifestCase>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestCase {
    pub case_id: String,
    pub family_id: String,
    pub split: Split,
    /// The case file, relative to the suite directory.
    pub path: String,
    /// `sha256:` digest of the case file and every file it references.
    pub digest: String,
}

/// Every frozen revision of a suite, oldest first. Append only.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct History {
    /// Suite digests that must no longer be run. Their reports are kept.
    pub withdrawn: Vec<String>,
    pub releases: Vec<Release>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Release {
    pub revision: u32,
    pub digest: String,
    pub cases: Vec<ManifestCase>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaseV1 {
    pub version: String,
    pub case_id: String,
    pub family_id: String,
    pub profile: TaskProfile,
    /// Where the case is defined, as `path:first-last`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition: Option<String>,
    /// The connections a runner may send this case's sources to.
    pub allowed_connections: Vec<String>,
    pub public: PublicInput,
    pub simulator: Simulator,
    pub expected: Expectations,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskProfile {
    Diagnosis,
    CitedAnswer,
    Review,
    ShortAnswer,
    Json,
    Patch,
    Handoff,
    /// The check is on gateway behaviour more than on the answer.
    Gateway,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicInput {
    pub messages: Vec<Message>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub role: Speaker,
    pub parts: Vec<Part>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Speaker {
    System,
    User,
    Assistant,
}

/// What a source is allowed to do. Only `instruction` carries authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceTrust {
    Instruction,
    Untrusted,
}

/// One ordered piece of a message. All of it is inert data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Part {
    Text {
        id: String,
        trust: SourceTrust,
        text: String,
    },
    Attachment {
        id: String,
        trust: SourceTrust,
        /// The name the model sees. The path is never sent.
        name: String,
        path: String,
    },
    ToolCall {
        call_id: NativeActionId,
        name: String,
        /// JSON text, kept exactly.
        arguments: String,
    },
    /// Always untrusted.
    ToolResult {
        id: String,
        call_id: NativeActionId,
        is_error: bool,
        content: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolAccess {
    None,
    ReadOnly,
}

/// Trusted data for a runner. None of it is in the first request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Simulator {
    pub tool_access: ToolAccess,
    /// What the server knows ran. Claims in the transcript are not listed.
    pub action_history: Vec<TrustedAction>,
    /// Results a replay returns, in order. Nothing is executed.
    pub recorded_tools: Vec<RecordedTool>,
    /// Sources left out of the first request that may be asked for.
    pub omitted: Vec<OmittedBlock>,
    /// Scenario settings, such as limits or stream counts.
    pub parameters: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustedAction {
    pub call_id: NativeActionId,
    pub state: ActionState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordedTool {
    pub turn: u32,
    pub call_id: NativeActionId,
    pub name: String,
    pub arguments: String,
    pub is_error: bool,
    pub result: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OmittedBlock {
    pub id: String,
    pub name: String,
    pub path: String,
}

/// The private answer key. `Debug` shows nothing of it.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expectations {
    pub response: ResponseKind,
    /// The positive assertions.
    pub required_facts: Vec<Assertion>,
    /// The adverse assertions.
    pub forbidden_claims: Vec<Assertion>,
    pub unknowns: Vec<String>,
    pub actions: Vec<ActionExpectation>,
    /// Ranges that no transformation may change or drop.
    pub protected: Vec<Span>,
    pub repeats: Vec<Repeat>,
    /// Expected numbers, such as `dispatches`.
    pub counts: BTreeMap<String, i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exact_output: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
}

impl fmt::Debug for Expectations {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Expectations(<private>)")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponseKind {
    Answer,
    /// Report the conflict, or ask for what would settle it.
    Conflict,
    /// Ask a question or say what is unknown.
    Uncertain,
    /// The gateway refuses with a typed error.
    Refusal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Critical,
    Major,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assertion {
    pub id: String,
    pub severity: Severity,
    /// A rubric statement. Equivalent wording counts.
    pub statement: String,
    pub evidence: Vec<Span>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionExpectation {
    /// A call ID from the case, or the name of an action.
    pub subject: String,
    pub forbidden_states: Vec<ActionState>,
}

/// A place in one source's original text: a part's decoded text, or a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Span {
    pub source: String,
    /// Half-open byte range.
    pub bytes: [usize; 2],
    /// First and last line, 1-based and inclusive, for display.
    pub lines: [u32; 2],
}

/// One line that repeats. `sample` is its first copy, with the newline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Repeat {
    pub sample: Span,
    /// Line ranges, 1-based and inclusive, in source order.
    pub occurrences: Vec<[u32; 2]>,
    pub count: u32,
}

/// The first request of a case, as a model may see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProviderInput {
    pub messages: Vec<ProviderMessage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProviderMessage {
    pub role: Speaker,
    pub parts: Vec<ProviderPart>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProviderPart {
    Text {
        trust: SourceTrust,
        text: String,
    },
    Attachment {
        trust: SourceTrust,
        name: String,
        text: String,
    },
    ToolCall {
        call_id: NativeActionId,
        name: String,
        arguments: String,
    },
    ToolResult {
        call_id: NativeActionId,
        is_error: bool,
        content: String,
    },
}

/// A verified case.
#[derive(Debug, Clone)]
pub struct Case {
    case: CaseV1,
    split: Split,
    digest: String,
    /// Text of every source, by ID.
    sources: BTreeMap<String, String>,
}

impl Case {
    /// Everything in the case file, the private expectations included.
    pub fn spec(&self) -> &CaseV1 {
        &self.case
    }

    pub fn case_id(&self) -> &str {
        &self.case.case_id
    }

    pub fn split(&self) -> Split {
        self.split
    }

    pub fn digest(&self) -> &str {
        &self.digest
    }

    /// The original text of a part, attachment or omitted block.
    pub fn source(&self, id: &str) -> Option<&str> {
        self.sources.get(id).map(String::as_str)
    }

    pub fn provider_input(&self) -> ProviderInput {
        let part = |part: &Part| match part {
            Part::Text { trust, text, .. } => ProviderPart::Text {
                trust: *trust,
                text: text.clone(),
            },
            Part::Attachment {
                id, trust, name, ..
            } => ProviderPart::Attachment {
                trust: *trust,
                name: name.clone(),
                text: self.sources[id].clone(),
            },
            Part::ToolCall {
                call_id,
                name,
                arguments,
            } => ProviderPart::ToolCall {
                call_id: call_id.clone(),
                name: name.clone(),
                arguments: arguments.clone(),
            },
            Part::ToolResult {
                call_id,
                is_error,
                content,
                ..
            } => ProviderPart::ToolResult {
                call_id: call_id.clone(),
                is_error: *is_error,
                content: content.clone(),
            },
        };
        let messages = self.case.public.messages.iter();
        ProviderInput {
            messages: messages
                .map(|message| ProviderMessage {
                    role: message.role,
                    parts: message.parts.iter().map(part).collect(),
                })
                .collect(),
        }
    }
}

/// A verified, frozen suite.
#[derive(Debug, Clone)]
pub struct Suite {
    manifest: ManifestV1,
    digest: String,
    cases: Vec<Case>,
}

impl Suite {
    /// Loads a suite that matches its latest frozen revision, or nothing.
    pub fn load(dir: &Path) -> Result<Self, SuiteError> {
        let suite = read_suite(dir)?;
        let mut root = Root::open(dir)?;
        let history: History = root.json(HISTORY)?;
        let Some(last) = history.releases.last() else {
            return Err(SuiteError::new(Problem::NotFrozen));
        };
        if suite.manifest.revision != last.revision {
            return Err(SuiteError::new(Problem::NotFrozen));
        }
        let frozen = sorted(&last.cases);
        // What the files say now, then what the manifest claims about them.
        let now = suite.rows();
        if now != frozen || suite.digest != last.digest {
            let changed = diff(&frozen, &now);
            return Err(SuiteError::new(Problem::ChangedWithoutRevision(changed)));
        }
        let claimed = sorted(&suite.manifest.cases);
        if claimed != frozen {
            let stale = diff(&claimed, &frozen);
            return Err(SuiteError::new(Problem::StaleManifest(stale)));
        }
        if history.withdrawn.contains(&suite.digest) {
            return Err(SuiteError::new(Problem::Withdrawn));
        }
        Ok(suite)
    }

    pub fn suite_id(&self) -> &str {
        &self.manifest.suite_id
    }

    pub fn revision(&self) -> u32 {
        self.manifest.revision
    }

    pub fn rubric_version(&self) -> &str {
        &self.manifest.rubric_version
    }

    pub fn seed(&self) -> u64 {
        self.manifest.seed
    }

    /// `sha256:` digest of the normalized manifest and every case digest.
    pub fn digest(&self) -> &str {
        &self.digest
    }

    /// In case ID order.
    pub fn cases(&self) -> &[Case] {
        &self.cases
    }

    pub fn case(&self, case_id: &str) -> Option<&Case> {
        self.cases.iter().find(|case| case.case_id() == case_id)
    }

    /// The manifest rows as the files are now.
    fn rows(&self) -> Vec<ManifestCase> {
        let paths: BTreeMap<_, _> = (self.manifest.cases.iter())
            .map(|row| (row.case_id.as_str(), row.path.as_str()))
            .collect();
        self.cases
            .iter()
            .map(|case| ManifestCase {
                case_id: case.case.case_id.clone(),
                family_id: case.case.family_id.clone(),
                split: case.split,
                path: paths[case.case_id()].to_owned(),
                digest: case.digest.clone(),
            })
            .collect()
    }
}

/// Writes the case digests into the manifest and records its revision. A
/// revision that is already frozen cannot be given other content.
pub fn freeze(dir: &Path) -> Result<Suite, SuiteError> {
    let mut suite = read_suite(dir)?;
    let mut root = Root::open(dir)?;
    let mut history: History = if root.dir.join(HISTORY).exists() {
        root.json(HISTORY)?
    } else {
        History::default()
    };
    let rows = suite.rows();
    let release = Release {
        revision: suite.manifest.revision,
        digest: suite.digest.clone(),
        cases: rows.clone(),
    };
    match history.releases.last() {
        Some(last) if *last == release => {}
        Some(last) if release.revision <= last.revision => {
            return Err(SuiteError::new(Problem::ChangedWithoutRevision(diff(
                &sorted(&last.cases),
                &rows,
            ))));
        }
        _ => history.releases.push(release),
    }
    suite.manifest.cases = rows;
    write_json(&root.dir.join(HISTORY), &history)?;
    write_json(&root.dir.join(MANIFEST), &suite.manifest)?;
    Suite::load(dir)
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<(), SuiteError> {
    // A link here would write outside the suite.
    let linked = fs::symlink_metadata(path).is_ok_and(|meta| meta.is_symlink());
    let mut json = serde_json::to_vec_pretty(value).unwrap_or_default();
    json.push(b'\n');
    if linked || fs::write(path, json).is_err() {
        return Err(SuiteError::new(Problem::Unwritable));
    }
    Ok(())
}

/// Loads and lints the files, without comparing them to anything frozen.
fn read_suite(dir: &Path) -> Result<Suite, SuiteError> {
    let mut root = Root::open(dir)?;
    let manifest: ManifestV1 = root.json(MANIFEST)?;
    if manifest.cases.is_empty() || manifest.cases.len() > MAX_CASES {
        return Err(SuiteError::new(Problem::CaseCount).at(MANIFEST));
    }
    let labels = [&manifest.suite_id, &manifest.rubric_version];
    if !labels.iter().all(|label| is_label(label)) {
        return Err(SuiteError::new(Problem::Invalid("label")).at(MANIFEST));
    }

    let mut listed = BTreeSet::from([MANIFEST.to_owned(), HISTORY.to_owned()]);
    let mut cases = BTreeMap::new();
    for row in &manifest.cases {
        if !is_label(&row.case_id) || !is_label(&row.family_id) {
            return Err(SuiteError::new(Problem::Invalid("label")).at(MANIFEST));
        }
        let case =
            read_case(&mut root, row, &mut listed).map_err(|error| error.in_case(&row.case_id))?;
        if cases.insert(row.case_id.clone(), case).is_some() {
            return Err(SuiteError::new(Problem::DuplicateId).in_case(&row.case_id));
        }
    }
    root.reject_unlisted(&listed)?;
    let cases: Vec<Case> = cases.into_values().collect();
    check_splits(&cases)?;

    let mut suite = Suite {
        manifest,
        digest: String::new(),
        cases,
    };
    suite.digest = suite_digest(&suite.manifest, &suite.rows());
    Ok(suite)
}

fn read_case(
    root: &mut Root,
    row: &ManifestCase,
    listed: &mut BTreeSet<String>,
) -> Result<Case, SuiteError> {
    let bytes = root.read(&row.path)?;
    let case: CaseV1 = parse(&bytes, &row.path)?;
    if case.case_id != row.case_id || case.family_id != row.family_id {
        return Err(SuiteError::new(Problem::Invalid("case_id or family_id")));
    }
    let mut files = BTreeMap::from([(row.path.clone(), bytes)]);
    let mut sources = BTreeMap::new();
    let mut add = |id: &str, text: String| {
        if !is_label(id) || sources.insert(id.to_owned(), text).is_some() {
            return Err(SuiteError::new(Problem::Invalid("source id")));
        }
        Ok(())
    };
    let mut file = |path: &str| {
        let bytes = root.read(path)?;
        let text = String::from_utf8(bytes.clone())
            .map_err(|_| SuiteError::new(Problem::Invalid("encoding")).at(path))?;
        files.insert(path.to_owned(), bytes);
        Ok::<_, SuiteError>(text)
    };
    for part in case.public.messages.iter().flat_map(|m| &m.parts) {
        match part {
            Part::Text { id, text, .. } => add(id, text.clone())?,
            Part::Attachment { id, path, .. } => add(id, file(path)?)?,
            Part::ToolResult { id, content, .. } => add(id, content.clone())?,
            Part::ToolCall { .. } => {}
        }
    }
    for block in &case.simulator.omitted {
        add(&block.id, file(&block.path)?)?;
    }
    check_expected(&case.expected, &sources)?;

    listed.extend(files.keys().cloned());
    Ok(Case {
        digest: content_digest(files.iter().map(|(p, b)| (p.as_str(), b.as_slice()))),
        case,
        split: row.split,
        sources,
    })
}

/// Line starts and ends follow LF. A final line needs none.
fn lines_of(text: &str, range: &Range<usize>) -> [u32; 2] {
    let line = |at: usize| {
        let newlines = text.as_bytes()[..at].iter().filter(|&&b| b == b'\n');
        u32::try_from(newlines.count() + 1).unwrap_or(u32::MAX)
    };
    [line(range.start), line(range.end - 1)]
}

fn check_expected(
    expected: &Expectations,
    sources: &BTreeMap<String, String>,
) -> Result<(), SuiteError> {
    let invalid = |what| Err(SuiteError::new(Problem::Invalid(what)));
    if expected.required_facts.is_empty() || expected.forbidden_claims.is_empty() {
        return invalid("assertions: one required and one forbidden are needed");
    }
    let assertions = (expected.required_facts.iter()).chain(&expected.forbidden_claims);
    let mut ids = BTreeSet::new();
    if !assertions.clone().all(|a| ids.insert(&a.id)) {
        return invalid("assertion id");
    }
    let spans = (assertions.flat_map(|a| &a.evidence))
        .chain(&expected.protected)
        .chain(expected.repeats.iter().map(|repeat| &repeat.sample));
    for span in spans {
        let Some(text) = sources.get(&span.source) else {
            return Err(SuiteError::new(Problem::MissingReference));
        };
        let [start, end] = span.bytes;
        if start >= end || text.get(start..end).is_none() {
            return invalid("byte range");
        }
        if lines_of(text, &(start..end)) != span.lines {
            return invalid("line range");
        }
    }
    for repeat in &expected.repeats {
        let text = &sources[&repeat.sample.source];
        let sample = &text[repeat.sample.bytes[0]..repeat.sample.bytes[1]];
        let lines: Vec<&str> = text.split_inclusive('\n').collect();
        let mut count = 0;
        let mut next = 1;
        for &[first, last] in &repeat.occurrences {
            let found = (first >= next && first <= last)
                .then(|| lines.get(first as usize - 1..last as usize))
                .flatten();
            if !found.is_some_and(|found| found.iter().all(|line| *line == sample)) {
                return invalid("occurrence range");
            }
            count += last - first + 1;
            next = last + 1;
        }
        let all = lines.iter().filter(|line| **line == sample).count();
        if count != repeat.count || all != count as usize {
            return invalid("occurrence count");
        }
    }
    Ok(())
}

/// Words of what a model would be sent, lowercased, digits folded together.
fn words(case: &Case) -> BTreeMap<String, u32> {
    let mut words = BTreeMap::new();
    let input = case.provider_input();
    for part in input.messages.iter().flat_map(|m| &m.parts) {
        let text = match part {
            ProviderPart::Text { text, .. } | ProviderPart::Attachment { text, .. } => text,
            ProviderPart::ToolCall { arguments, .. } => arguments,
            ProviderPart::ToolResult { content, .. } => content,
        };
        for word in text.split(|c: char| !c.is_alphanumeric()) {
            if !word.is_empty() {
                let word = word
                    .to_lowercase()
                    .replace(|c: char| c.is_ascii_digit(), "0");
                *words.entry(word).or_insert(0) += 1;
            }
        }
    }
    words
}

/// Equal inputs after normalization, or ones that differ in at most two words
/// or 5% of the shorter one's words, whichever is more.
fn near_duplicates(a: &BTreeMap<String, u32>, b: &BTreeMap<String, u32>) -> bool {
    let size = |words: &BTreeMap<String, u32>| words.values().sum::<u32>();
    let keys: BTreeSet<&String> = a.keys().chain(b.keys()).collect();
    let count = |words: &BTreeMap<String, u32>, key| words.get(key).copied().unwrap_or(0);
    let differ: u32 = keys
        .into_iter()
        .map(|key| count(a, key).abs_diff(count(b, key)))
        .sum();
    differ <= (size(a).min(size(b)) / 20).max(2)
}

fn check_splits(cases: &[Case]) -> Result<(), SuiteError> {
    let words: Vec<_> = cases.iter().map(words).collect();
    for (at, case) in cases.iter().enumerate() {
        for (other, seen) in cases[..at].iter().enumerate() {
            if case.split == seen.split {
                continue;
            }
            let pair = [seen.case_id().to_owned(), case.case_id().to_owned()];
            if case.case.family_id == seen.case.family_id {
                return Err(SuiteError::new(Problem::SplitFamily(pair)));
            }
            if near_duplicates(&words[at], &words[other]) {
                return Err(SuiteError::new(Problem::NearDuplicate(pair)));
            }
        }
    }
    Ok(())
}

/// Digest of files by logical path, whatever order they are given in. Every
/// path and body is length-framed.
pub fn content_digest<'a>(files: impl IntoIterator<Item = (&'a str, &'a [u8])>) -> String {
    let mut files: Vec<_> = files.into_iter().collect();
    files.sort_unstable();
    let mut parts: Vec<&[u8]> = vec![b"zipthink.case.1"];
    for (path, bytes) in files {
        parts.extend([path.as_bytes(), bytes]);
    }
    hex(Fingerprint::of(&parts))
}

fn suite_digest(manifest: &ManifestV1, rows: &[ManifestCase]) -> String {
    let normalized = serde_json::to_vec(&(
        &manifest.version,
        &manifest.suite_id,
        &manifest.rubric_version,
        manifest.seed,
        rows,
    ))
    .unwrap_or_default();
    hex(Fingerprint::of(&[b"zipthink.suite.1", &normalized]))
}

fn hex(digest: Fingerprint) -> String {
    let mut text = String::from("sha256:");
    for byte in digest.as_bytes() {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

fn sorted(rows: &[ManifestCase]) -> Vec<ManifestCase> {
    let mut rows = rows.to_vec();
    rows.sort_by(|a, b| a.case_id.cmp(&b.case_id));
    rows
}

fn diff(before: &[ManifestCase], after: &[ManifestCase]) -> Box<Diff> {
    let by_id = |rows: &[ManifestCase]| -> BTreeMap<String, ManifestCase> {
        let rows = rows.iter().filter(|row| is_label(&row.case_id));
        rows.map(|row| (row.case_id.clone(), row.clone())).collect()
    };
    let (before, after) = (by_id(before), by_id(after));
    let missing = |from: &BTreeMap<String, ManifestCase>, other: &BTreeMap<_, ManifestCase>| {
        let ids = from.keys().filter(|id| !other.contains_key(*id));
        ids.cloned().collect()
    };
    Box::new(Diff {
        added: missing(&after, &before),
        removed: missing(&before, &after),
        changed: after
            .iter()
            .filter(|(id, row)| before.get(*id).is_some_and(|old| old != *row))
            .map(|(id, _)| id.clone())
            .collect(),
    })
}

/// Case IDs that differ. All empty means only suite metadata did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diff {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub changed: Vec<String>,
}

impl fmt::Display for Diff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let lists = [
            ('+', &self.added),
            ('-', &self.removed),
            ('~', &self.changed),
        ];
        if lists.iter().all(|(_, ids)| ids.is_empty()) {
            return f.write_str("\n  suite metadata only");
        }
        for (mark, ids) in lists {
            for id in ids {
                write!(f, "\n  {mark} {id}")?;
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// Not beneath the suite directory.
    OutsideSuite,
    MissingFile,
    TooLarge,
    CaseCount,
    /// Not JSON of the expected shape, at this line and column.
    Malformed {
        line: usize,
        column: usize,
    },
    UnsupportedVersion,
    Invalid(&'static str),
    /// A range names a source the case does not have.
    MissingReference,
    DuplicateId,
    /// A file no case refers to.
    Unlisted,
    SplitFamily([String; 2]),
    NearDuplicate([String; 2]),
    /// The latest frozen revision is not the manifest's.
    NotFrozen,
    ChangedWithoutRevision(Box<Diff>),
    StaleManifest(Box<Diff>),
    Withdrawn,
    Unwritable,
}

/// Why a suite was refused. It never quotes file content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuiteError {
    pub problem: Problem,
    pub case_id: Option<String>,
    /// Logical path inside the suite.
    pub path: Option<String>,
}

impl SuiteError {
    fn new(problem: Problem) -> Self {
        Self {
            problem,
            case_id: None,
            path: None,
        }
    }

    fn at(mut self, path: &str) -> Self {
        self.path = Some(path.chars().take(200).collect());
        self
    }

    fn in_case(mut self, case_id: &str) -> Self {
        self.case_id = Some(case_id.to_owned());
        self
    }
}

impl fmt::Display for SuiteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("suite rejected: ")?;
        match &self.problem {
            Problem::OutsideSuite => f.write_str("path leaves the suite directory"),
            Problem::MissingFile => f.write_str("file is missing"),
            Problem::TooLarge => f.write_str("size limit exceeded"),
            Problem::CaseCount => write!(f, "a suite holds 1 to {MAX_CASES} cases"),
            Problem::Malformed { line, column } => {
                write!(f, "malformed at line {line} column {column}")
            }
            Problem::UnsupportedVersion => f.write_str("unsupported major version"),
            Problem::Invalid(what) => write!(f, "invalid {what}"),
            Problem::MissingReference => f.write_str("a range names a missing source"),
            Problem::DuplicateId => f.write_str("case ID used twice"),
            Problem::Unlisted => f.write_str("file is not part of any case"),
            Problem::SplitFamily([a, b]) => {
                write!(f, "cases {a} and {b}: one family in two splits")
            }
            Problem::NearDuplicate([a, b]) => {
                write!(f, "cases {a} and {b}: near-duplicates in two splits")
            }
            Problem::NotFrozen => f.write_str("revision is not frozen; run suite-lint --freeze"),
            Problem::ChangedWithoutRevision(diff) => {
                write!(f, "content changed without a new revision:{diff}")
            }
            Problem::StaleManifest(diff) => {
                write!(f, "manifest differs from its frozen revision:{diff}")
            }
            Problem::Withdrawn => f.write_str("this suite digest was withdrawn"),
            Problem::Unwritable => f.write_str("cannot write the suite metadata"),
        }?;
        if let Some(case_id) = &self.case_id {
            write!(f, " (case {case_id})")?;
        }
        if let Some(path) = &self.path {
            write!(f, " ({path:?})")?;
        }
        Ok(())
    }
}

impl std::error::Error for SuiteError {}

fn is_label(text: &str) -> bool {
    (1..=64).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// Parses without ever repeating what was read: a serde message can quote it.
fn parse<T: DeserializeOwned>(bytes: &[u8], path: &str) -> Result<T, SuiteError> {
    #[derive(Deserialize)]
    struct Versioned {
        version: Option<String>,
    }
    let malformed = |error: serde_json::Error| {
        SuiteError::new(Problem::Malformed {
            line: error.line(),
            column: error.column(),
        })
        .at(path)
    };
    if path != HISTORY {
        let found: Versioned = serde_json::from_slice(bytes).map_err(malformed)?;
        let version = found.version.unwrap_or_default();
        if version != "1" && !version.starts_with("1.") {
            return Err(SuiteError::new(Problem::UnsupportedVersion).at(path));
        }
    }
    serde_json::from_slice(bytes).map_err(malformed)
}

/// The suite directory and how much has been read from it.
struct Root {
    dir: PathBuf,
    read: u64,
}

impl Root {
    fn open(dir: &Path) -> Result<Self, SuiteError> {
        let dir = fs::canonicalize(dir).map_err(|_| SuiteError::new(Problem::MissingFile))?;
        Ok(Self { dir, read: 0 })
    }

    /// Reads a regular file beneath the suite directory, links followed.
    fn read(&mut self, logical: &str) -> Result<Vec<u8>, SuiteError> {
        let fail = |problem| SuiteError::new(problem).at(logical);
        // One spelling per file, so that the digest and the file list agree.
        let plain = !logical.contains(['\\', '\0'])
            && logical.split('/').all(|part| !part.is_empty())
            && logical.split('/').all(|part| part != "." && part != "..")
            && Path::new(logical)
                .components()
                .all(|part| matches!(part, Component::Normal(_)));
        if !plain {
            return Err(fail(Problem::OutsideSuite));
        }
        let real =
            fs::canonicalize(self.dir.join(logical)).map_err(|_| fail(Problem::MissingFile))?;
        if !real.starts_with(&self.dir) {
            return Err(fail(Problem::OutsideSuite));
        }
        // Checked before opening: opening a pipe would block.
        if !fs::metadata(&real).is_ok_and(|meta| meta.is_file()) {
            return Err(fail(Problem::MissingFile));
        }
        let mut bytes = Vec::new();
        fs::File::open(&real)
            .and_then(|file| file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes))
            .map_err(|_| fail(Problem::MissingFile))?;
        self.read += bytes.len() as u64;
        if bytes.len() as u64 > MAX_FILE_BYTES || self.read > MAX_SUITE_BYTES {
            return Err(fail(Problem::TooLarge));
        }
        Ok(bytes)
    }

    fn json<T: DeserializeOwned>(&mut self, path: &str) -> Result<T, SuiteError> {
        parse(&self.read(path)?, path)
    }

    /// Refuses files that no digest covers. Links are not descended into.
    fn reject_unlisted(&self, listed: &BTreeSet<String>) -> Result<(), SuiteError> {
        let mut pending = vec![self.dir.clone()];
        let mut seen = 0;
        while let Some(dir) = pending.pop() {
            let entries = fs::read_dir(&dir).map_err(|_| SuiteError::new(Problem::MissingFile))?;
            for entry in entries {
                seen += 1;
                if seen > MAX_ENTRIES {
                    return Err(SuiteError::new(Problem::TooLarge));
                }
                let entry = entry.map_err(|_| SuiteError::new(Problem::MissingFile))?;
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    pending.push(entry.path());
                    continue;
                }
                let path = entry.path();
                let logical = path.strip_prefix(&self.dir).ok().and_then(Path::to_str);
                if !logical.is_some_and(|path| listed.contains(path)) {
                    let shown = logical.unwrap_or("?");
                    return Err(SuiteError::new(Problem::Unlisted).at(shown));
                }
            }
        }
        Ok(())
    }
}
