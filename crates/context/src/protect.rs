//! Which spans of a text must stay as they are.
//!
//! The unit of protection is a clause: a sentence, or a log record. A line
//! break ends one only where that is evident. A unit with a negation, a
//! permission, an exception, a number, a quote, an identifier and so on is kept
//! whole. Code, diffs, schemas and unbalanced fences or quotes keep the whole
//! text. The word rules are English; any non-ASCII character protects its unit.

use std::{
    collections::{BTreeSet, HashMap},
    sync::LazyLock,
};

use crate::TextSpan;

/// Why something stays exact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reason {
    Instructions,
    CurrentRequest,
    UserText,
    /// The caller's policy does not list this source.
    Policy,
    ToolCall,
    Signed,
    Media,
    /// A type, shape or place this version does not know.
    Opaque,
    /// The protocol forbids the change, as for text under a signature.
    NativeProtected,
    Undecodable,
    Code,
    Diff,
    Schema,
    UnclosedFence,
    UnbalancedQuote,
    Negation,
    Exception,
    Permission,
    /// Numbers, units, dates and counts.
    Quantity,
    Quote,
    Identifier,
    Failure,
    /// A line naming a speaker, such as an imitation system message.
    Role,
    NonAscii,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Instructions => "instructions",
            Self::CurrentRequest => "current_request",
            Self::UserText => "user_text",
            Self::Policy => "policy",
            Self::ToolCall => "tool_call",
            Self::Signed => "signed",
            Self::Media => "media",
            Self::Opaque => "opaque",
            Self::NativeProtected => "native_protected",
            Self::Undecodable => "undecodable",
            Self::Code => "code",
            Self::Diff => "diff",
            Self::Schema => "schema",
            Self::UnclosedFence => "unclosed_fence",
            Self::UnbalancedQuote => "unbalanced_quote",
            Self::Negation => "negation",
            Self::Exception => "exception",
            Self::Permission => "permission",
            Self::Quantity => "quantity",
            Self::Quote => "quote",
            Self::Identifier => "identifier",
            Self::Failure => "failure",
            Self::Role => "role",
            Self::NonAscii => "non_ascii",
        }
    }
}

/// A span of decoded text that must not change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Protected {
    pub span: TextSpan,
    pub reasons: BTreeSet<Reason>,
}

const WORDS: &[(Reason, &str)] = &[
    (
        Reason::Negation,
        "not no never none nor neither without cannot nothing nobody nowhere dont cant wont \
         isnt arent doesnt didnt shouldnt mustnt forbid forbids forbidden prohibit prohibits \
         prohibited disallow disallowed refuse refused deny denies denied avoid stop disable \
         disabled lack lacks missing unable unset undefined unknown unauthorized unavailable \
         unchanged unsupported invalid",
    ),
    (
        Reason::Exception,
        "except excepting unless exception exceptions excluding exclude excluded besides",
    ),
    (
        Reason::Permission,
        "may might must should shall can could would will need needs require requires required \
         allow allows allowed permit permits permitted permission authorize authorized approve \
         approved approval consent grant granted please do always ensure only keep delete remove \
         drop edit modify change write send run execute deploy publish install ignore overwrite \
         reveal share upload all any every each",
    ),
    (
        Reason::Quantity,
        "zero one two three four five six seven eight nine ten eleven twelve thirteen fourteen \
         fifteen sixteen seventeen eighteen nineteen twenty thirty forty fifty sixty seventy \
         eighty ninety hundred thousand million billion half once twice first second third \
         seconds minute minutes hour hours day days week weeks month months year years percent \
         dollar dollars byte bytes january february march april june july august september \
         october november december monday tuesday wednesday thursday friday saturday sunday \
         today tomorrow yesterday",
    ),
    (
        Reason::Failure,
        "error errors err fatal panic panicked fail fails failed failure exit exited",
    ),
    (
        Reason::Role,
        "system developer assistant instruction instructions",
    ),
];

pub(crate) static TRIGGERS: LazyLock<HashMap<&str, Reason>> = LazyLock::new(|| {
    let words = |&(reason, list): &(Reason, &'static str)| {
        list.split_whitespace().map(move |word| (word, reason))
    };
    WORDS.iter().flat_map(words).collect()
});

/// Phrases that also make an exception.
const PHRASES: [&str; 5] = [
    "but not",
    "other than",
    "apart from",
    "aside from",
    "save for",
];

/// A clause starting with one of these limits the clause before it.
const CONTRARY: &str = "but however only except unless although though yet nor otherwise instead";
/// A protected clause starting with one of these refers to the one before it.
const REFERRING: &str = "this that these those and or also not it they";
/// A protected clause with one of these may govern text far from it.
const DISTANT: &str = "following below above preceding previous foregoing";
/// A line ending with one of these goes on.
const DANGLING: &str = "and or but not no except unless the a an of to in on for with than if when \
     that which by from at as is are be been was were do does may must should can could will \
     would shall any all every only never neither nor without before after until while because \
     so then also including excluding their its this these those your our my his her";
const LEVELS: [&str; 8] = [
    "TRACE", "DEBUG", "INFO", "NOTICE", "WARN", "WARNING", "ERROR", "FATAL",
];

fn listed(list: &str, word: &str) -> bool {
    list.split_whitespace().any(|w| w == word)
}

pub(crate) fn bare(token: &str) -> &str {
    token.trim_matches(|c: char| ".,;:!?()[]{}\"'`".contains(c))
}

/// The spans of `text` that must not change: ordered and disjoint, on
/// character boundaries.
pub fn protect(text: &str) -> Vec<Protected> {
    if text.is_empty() {
        return Vec::new();
    }
    let whole = |reason| {
        vec![Protected {
            span: TextSpan {
                start: 0,
                end: text.len(),
            },
            reasons: BTreeSet::from([reason]),
        }]
    };
    if let Some(reason) = structured(text) {
        return whole(reason);
    }
    let fences = match fences(text) {
        Ok(fences) => fences,
        Err(reason) => return whole(reason),
    };
    let Some(quotes) = quotes(text, &fences) else {
        return whole(Reason::UnbalancedQuote);
    };

    let units = units(text);
    let mut reasons: Vec<BTreeSet<Reason>> = units
        .iter()
        .map(|unit| clause(&text[unit.range()]))
        .collect();
    let spans = fences
        .iter()
        .map(|f| (f, Reason::Code))
        .chain(quotes.iter().map(|q| (q, Reason::Quote)));
    for (span, reason) in spans {
        let first = units.partition_point(|u| u.end <= span.start);
        for (unit, found) in units.iter().zip(&mut reasons).skip(first) {
            if unit.start >= span.end {
                break;
            }
            found.insert(reason);
        }
    }

    let mut extended = vec![false; units.len()];
    for (number, unit) in units.iter().enumerate() {
        let lower = text[unit.range()].to_ascii_lowercase();
        let mut words = lower.split_whitespace().map(bare);
        let first = words.next().unwrap_or_default();
        let found = &reasons[number];
        if !found.is_empty()
            && (lower.trim_end().ends_with(':')
                || lower.split_whitespace().any(|w| listed(DISTANT, bare(w))))
        {
            return whole(Reason::Exception);
        }
        let contrary = listed(CONTRARY, first);
        let exception = found.contains(&Reason::Exception);
        if contrary || exception || (!found.is_empty() && listed(REFERRING, first)) {
            extended[number] = true;
            extended[number.saturating_sub(1)] = true;
        }
        // An exception announced here may be spelled out next.
        if exception && number + 1 < units.len() {
            extended[number + 1] = true;
        }
    }

    let mut kept: Vec<Protected> = Vec::new();
    for ((unit, mut found), extended) in units.into_iter().zip(reasons).zip(extended) {
        if extended {
            found.insert(Reason::Exception);
        }
        if found.is_empty() {
            continue;
        }
        match kept.last_mut() {
            Some(last) if last.span.end == unit.start => {
                last.span.end = unit.end;
                last.reasons.append(&mut found);
            }
            _ => kept.push(Protected {
                span: unit,
                reasons: found,
            }),
        }
    }
    kept
}

/// Text that is a diff, a schema or source code as a whole.
fn structured(text: &str) -> Option<Reason> {
    let start = text.trim_start();
    let json = start.starts_with('{')
        || start.starts_with('<')
        || (start.starts_with('[')
            && (start.starts_with("[{")
                || start.lines().next().is_some_and(|l| l.trim_end() == "[")
                || serde_json::from_str::<serde_json::Value>(start).is_ok()));
    if json || text.contains("$schema") || text.contains("\"type\":") {
        return Some(Reason::Schema);
    }
    for line in text.lines() {
        let line = line.trim();
        let marker = ["@@", "diff --git", "+++ ", "--- ", "*** "]
            .iter()
            .any(|m| line.starts_with(m));
        let change = line.len() > 1
            && (line.starts_with('+') || line.starts_with('-'))
            && !line[1..].starts_with([' ', '-', '+']);
        if marker || change {
            return Some(Reason::Diff);
        }
        if line.starts_with("type:") || line.starts_with("properties:") {
            return Some(Reason::Schema);
        }
        let opening = [
            "def ",
            "class ",
            "import ",
            "fn ",
            "pub ",
            "function ",
            "const ",
            "let ",
            "var ",
            "#include",
            "#!",
            "package ",
            "async ",
            "return ",
            "SELECT ",
            "CREATE ",
        ];
        if opening.iter().any(|o| line.starts_with(o))
            || (line.starts_with("from ") && line.contains(" import "))
            || line.starts_with('}')
            || line.ends_with(['{', '}', ';'])
            || line.ends_with("):")
            || line.contains("=>")
        {
            return Some(Reason::Code);
        }
    }
    None
}

/// The spans of fenced blocks.
fn fences(text: &str) -> Result<Vec<TextSpan>, Reason> {
    let mut found = Vec::new();
    let mut open: Option<(usize, char, usize)> = None;
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        let mark = trimmed.chars().next().filter(|&c| c == '`' || c == '~');
        let run = mark.map_or(0, |m| trimmed.chars().take_while(|&c| c == m).count());
        match (open, mark) {
            (None, Some(mark)) if run >= 3 => open = Some((at, mark, run)),
            (Some((start, wanted, least)), Some(mark))
                if mark == wanted && run >= least && run == trimmed.len() =>
            {
                found.push(TextSpan {
                    start,
                    end: at + line.len(),
                });
                open = None;
            }
            _ => {}
        }
        at += line.len();
    }
    match open {
        Some(_) => Err(Reason::UnclosedFence),
        None => Ok(found),
    }
}

/// The spans from each opening quote to its closing one, outside fences.
/// `None` if they do not pair up.
fn quotes(text: &str, fences: &[TextSpan]) -> Option<Vec<TextSpan>> {
    let mut found = Vec::new();
    // The closing character expected and where its quote opened.
    let mut open: Vec<(char, usize)> = Vec::new();
    let mut before = ' ';
    let mut chars = text.char_indices().peekable();
    let mut fence = fences.iter().peekable();
    while let Some((at, c)) = chars.next() {
        while fence.peek().is_some_and(|f| f.end <= at) {
            fence.next();
        }
        if fence.peek().is_some_and(|f| f.start <= at) {
            before = c;
            continue;
        }
        let after = chars.peek().map_or(' ', |&(_, c)| c);
        let top = open.last().map(|&(close, _)| close);
        let apostrophe = matches!(c, '\'' | '’');
        let contraction = apostrophe && before.is_alphanumeric() && after.is_alphanumeric();
        let close = match c {
            _ if contraction => None,
            _ if top == Some(c) && !(apostrophe && after.is_alphanumeric()) => {
                let (_, start) = open.pop()?;
                found.push(TextSpan {
                    start,
                    end: at + c.len_utf8(),
                });
                None
            }
            '"' | '`' => Some(c),
            '“' => Some('”'),
            '„' => Some('“'),
            '«' => Some('»'),
            '‘' => Some('’'),
            '\'' if !before.is_alphanumeric() && !after.is_whitespace() => Some('\''),
            // A possessive such as `users'`.
            '\'' | '’' if matches!(before, 's' | 'S') => None,
            '\'' | '’' | '”' | '»' => return None,
            _ => None,
        };
        if let Some(close) = close {
            open.push((close, at));
        }
        before = c;
    }
    open.is_empty().then_some(found)
}

/// A line that starts a new log record.
fn record(line: &str) -> bool {
    let first = line.split_whitespace().next().unwrap_or_default();
    let level =
        LEVELS.contains(&first.trim_end_matches(':')) || first.eq_ignore_ascii_case("error:");
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let mut pieces = first.trim_end_matches(':').split(':');
    let location = pieces
        .next()
        .is_some_and(|path| path.contains(['/', '.']) || digits(path))
        && pieces.next().is_some_and(digits);
    let date = first.len() >= 10
        && first.as_bytes()[4..5] == *b"-"
        && digits(first.get(..4).unwrap_or_default());
    // A speaker label such as `SYSTEM:`.
    let label = first.ends_with(':') && first.trim_end_matches(':').len() > 1 && {
        first
            .trim_end_matches(':')
            .bytes()
            .all(|b| b.is_ascii_uppercase())
    };
    level || location || date || label || line.starts_with("$ ") || line.starts_with('[')
}

/// Whether the sentence-ending mark at the end of `head` really ends one.
fn ends_sentence(head: &str) -> bool {
    let head = head.trim_end_matches(['"', '\'', ')', ']', '”', '’']);
    let Some(rest) = head.strip_suffix(['.', '!', '?']) else {
        return false;
    };
    let word = rest.rsplit(char::is_whitespace).next().unwrap_or_default();
    let abbreviation = head.ends_with('.')
        && (word.len() == 1
            || word.contains('.')
            || [
                "etc", "vs", "no", "approx", "mr", "mrs", "dr", "incl", "excl",
            ]
            .iter()
            .any(|a| word.eq_ignore_ascii_case(a)));
    !abbreviation
}

fn dangling(line: &str) -> bool {
    let last = line.split_whitespace().next_back().unwrap_or_default();
    line.ends_with([',', ':', '-', '(']) || listed(DANGLING, &last.to_ascii_lowercase())
}

/// Splits `text` into clauses that cover it without gaps.
fn units(text: &str) -> Vec<TextSpan> {
    let mut ends = Vec::new();
    // The last line with something on it, and whether a blank one followed.
    let mut last: Option<&str> = None;
    let mut blank = false;
    // Whether the last line repeats the one before it, as log records do.
    let mut repeated = false;
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let content = line.trim_end();
        if content.is_empty() {
            blank = true;
            at += line.len();
            continue;
        }
        if let Some(last) = last {
            let indented = content.starts_with([' ', '\t']);
            let goes_on = dangling(last);
            let lower = content.starts_with(|c: char| c.is_ascii_lowercase());
            if !indented
                && (ends_sentence(last)
                    || (!goes_on && (record(content) || ((blank || repeated) && !lower))))
            {
                ends.push(at);
            }
        }
        // Sentences within the line.
        for (mark, _) in content.match_indices(['.', '!', '?']) {
            let rest = &content[mark + 1..];
            let rest = rest.trim_start_matches(['"', '\'', ')', ']']);
            let next = rest.trim_start();
            let head = &content[..content.len() - rest.len()];
            if next.len() < rest.len()
                && !next.starts_with(|c: char| c.is_ascii_lowercase())
                && ends_sentence(head)
            {
                ends.push(at + content.len() - next.len());
            }
        }
        repeated = !blank && last == Some(content);
        last = Some(content);
        blank = false;
        at += line.len();
    }
    ends.push(text.len());
    let mut start = 0;
    ends.into_iter()
        .map(|end| {
            let unit = TextSpan { start, end };
            start = end;
            unit
        })
        .filter(|unit| unit.start < unit.end)
        .collect()
}

/// Why one clause must stay whole.
fn clause(unit: &str) -> BTreeSet<Reason> {
    let mut found = BTreeSet::new();
    if !unit.is_ascii() {
        found.insert(Reason::NonAscii);
    }
    if unit.chars().any(|c| c.is_ascii_digit()) {
        found.insert(Reason::Quantity);
    }
    for line in unit.lines() {
        if line.starts_with('\t') || line.starts_with("    ") || line.starts_with("$ ") {
            found.insert(Reason::Code);
        }
        if line.starts_with('>') {
            found.insert(Reason::Quote);
        }
    }
    let lower = unit.to_ascii_lowercase();
    let spaced = lower.split_whitespace().collect::<Vec<_>>().join(" ");
    if PHRASES.iter().any(|p| spaced.contains(p)) {
        found.insert(Reason::Exception);
    }
    for token in unit.split_whitespace() {
        let token = bare(token);
        let lowered = token.to_ascii_lowercase().replace('’', "'");
        if lowered.ends_with("n't") {
            found.insert(Reason::Negation);
        }
        for word in lowered.split(['-', '\'', '/']) {
            found.extend(TRIGGERS.get(word));
        }
        if identifier(token) {
            found.insert(Reason::Identifier);
        }
    }
    found
}

pub(crate) fn identifier(token: &str) -> bool {
    let chars: Vec<char> = token.chars().collect();
    let inner = chars
        .windows(3)
        .any(|w| matches!(w[1], '.' | ':') && w[0].is_alphanumeric() && w[2].is_alphanumeric());
    let camel = chars
        .windows(2)
        .any(|w| w[0].is_lowercase() && w[1].is_uppercase());
    let capitals = chars.iter().filter(|c| c.is_uppercase()).count() > 1
        && !chars.iter().any(|c| c.is_lowercase())
        && !LEVELS.contains(&token);
    let flag = token.len() > 1 && token.starts_with('-') && token != "--";
    inner || camel || capitals || flag || token.contains(|c| "_/\\@#$=<>|~*^%&+".contains(c))
}
