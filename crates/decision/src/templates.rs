//! Deterministic text for a [`ValidatedDecision`]: no model, no I/O.
//!
//! [`render`] builds a [`RenderPlan`] from the decision and a [`Template`] and
//! writes it as [`plain_text`] and [`browser_html`]. A plan holds every field
//! of the decision exactly once, or there is no plan and so no text.
//!
//! Claims, advice, targets and unknowns are model output and therefore
//! untrusted. Each stays on its own line behind fixed wording: control and
//! direction characters, backslashes and brackets are written as escapes
//! ([`escape_text`]), so none can start a line or pose as a citation, and the
//! browser form is HTML-escaped on top of that. Artifacts are never read: the
//! text names their type and size, and [`Rendered::artifact_refs`] carries the
//! links for [`crate::Artifacts::read`].
//!
//! A wording or layout change is a new revision beside the old one.

use std::fmt::{self, Write};

use zipthink_core::ActionState;

use crate::{
    artifacts::ArtifactLink,
    client::Audience,
    profiles::Slot,
    types::{Citation, Status, Task},
    validate::{Support, ValidatedDecision},
};

/// The newest template revision. Older ones stay selectable.
pub const LATEST_REVISION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    Short,
    /// The same facts, with what each heading and label means.
    Explanatory,
}

/// Which template of the decision's task to use. The evidence plays no part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TemplateId {
    pub form: Form,
    pub revision: u32,
}

/// Where a field is shown. Actions have two places, so that only a confirmed
/// one stands among the completed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Findings,
    Exceptions,
    Recommendations,
    Completed,
    NotCompleted,
    Unknowns,
    NeedsContext,
    Artifacts,
}

impl Part {
    pub fn slot(self) -> Slot {
        match self {
            Self::Findings => Slot::Findings,
            Self::Exceptions => Slot::Exceptions,
            Self::Recommendations => Slot::Recommendations,
            Self::Completed | Self::NotCompleted => Slot::ActionsTaken,
            Self::Unknowns => Slot::Unknowns,
            Self::NeedsContext => Slot::NeedsContext,
            Self::Artifacts => Slot::Artifacts,
        }
    }
}

/// One heading of a template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heading {
    pub part: Part,
    pub title: &'static str,
    /// What the section's items are, in an explanatory template.
    pub note: Option<&'static str>,
}

/// The layout and wording of one task, form and revision. Which fields are
/// required is not said here: that is the profile's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    pub task: Task,
    pub id: TemplateId,
    pub audience: Audience,
    /// In reading order, after the status.
    pub headings: Vec<Heading>,
    wording: &'static Wording,
}

#[derive(Debug, PartialEq, Eq)]
struct Wording {
    supported: &'static str,
    uncertain: &'static str,
    proposed: &'static str,
    confirmed: &'static str,
    requested: &'static str,
    failed: &'static str,
    unresolved: &'static str,
    unknown: &'static str,
    wanted: &'static str,
    attachment: &'static str,
    sources: &'static str,
}

static WORDING_1: Wording = Wording {
    supported: "Source states",
    uncertain: "Unverified claim",
    proposed: "Proposed",
    confirmed: "Completed (confirmed by a trusted result)",
    requested: "Requested, no result; not known to have run",
    failed: "Failed (reported by a trusted result)",
    unresolved: "Unresolved; not known whether it ran or succeeded",
    unknown: "Open",
    wanted: "Needed",
    attachment: "Attachment",
    sources: "Cited source",
};

/// The template of `task`, or `None` for a revision that does not exist.
pub fn template(task: Task, id: TemplateId) -> Option<Template> {
    if id.revision != 1 {
        return None;
    }
    let findings = match task {
        Task::ExplainCiFailure => "What was found",
        Task::Review => "Review findings",
        Task::CitedAnswer | Task::ShortAnswer => "Answer",
    };
    let headings = [
        (
            Part::Findings,
            findings,
            "\"Source states\" means the cited lines say this, not that it is true. \
             An \"Unverified claim\" was not shown to be in them.",
        ),
        (
            Part::Exceptions,
            "Exceptions and limits",
            "Each of these limits a statement above.",
        ),
        (
            Part::Recommendations,
            "Proposed next steps",
            "Suggestions only. Listing a step does not mean it was carried out.",
        ),
        (
            Part::Completed,
            "Completed actions",
            "Each is backed by a trusted result.",
        ),
        (
            Part::NotCompleted,
            "Actions not completed",
            "None of these is known to have succeeded.",
        ),
        (
            Part::Unknowns,
            "Remaining uncertainty",
            "These questions are not settled.",
        ),
        (
            Part::Artifacts,
            "Attached files",
            "Files are delivered separately, byte for byte.",
        ),
    ];
    Some(Template {
        task,
        id,
        audience: Audience::Human,
        headings: headings
            .into_iter()
            .map(|(part, title, note)| Heading {
                part,
                title,
                note: (id.form == Form::Explanatory).then_some(note),
            })
            .collect(),
        wording: &WORDING_1,
    })
}

pub(crate) fn status_line(status: Status) -> &'static str {
    match status {
        Status::Answered => "Status: answered.",
        Status::Diagnosed => "Status: diagnosed, not verified.",
        Status::Verified => "Status: verified.",
        Status::Conflict => "Status: conflict. The evidence disagrees and this is not resolved.",
        Status::Uncertain => "Status: uncertain. Do not treat this as verified.",
        Status::Incomplete => "Status: incomplete. Information that is needed is missing.",
        Status::ClarificationNeeded => {
            "Status: clarification needed. Your answer is needed to continue."
        }
        Status::Refused => "Status: refused. The request was declined.",
    }
}

pub(crate) fn confirmation(task: Task, status: Status) -> Option<&'static str> {
    match (status, task) {
        (Status::Refused, _) => None,
        (Status::Verified, _) => {
            Some("Confirmation: a check passed after the change, by trusted results.")
        }
        (_, Task::ExplainCiFailure) => Some("Confirmation is absent: no fix is verified."),
        _ => Some("Confirmation is absent: this result is not verified."),
    }
}

/// What one item shows: a literal of the record, or a reference.
#[derive(Clone, PartialEq, Eq)]
pub enum Value {
    /// Unescaped, exactly as in the record.
    Text(String),
    /// A context request of the record.
    Context {
        handle: String,
        revision: u32,
    },
    Artifact(ArtifactLink),
}

#[derive(Clone, PartialEq, Eq)]
pub struct Item {
    field: String,
    wording: &'static str,
    value: Value,
    citations: Vec<Citation>,
}

impl Item {
    /// The record field, such as `findings[0]`.
    pub fn field(&self) -> &str {
        &self.field
    }

    /// The fixed words that say what the value is.
    pub fn wording(&self) -> &'static str {
        self.wording
    }

    pub fn value(&self) -> &Value {
        &self.value
    }

    pub fn citations(&self) -> &[Citation] {
        &self.citations
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Section {
    heading: Heading,
    items: Vec<Item>,
}

impl Section {
    pub fn heading(&self) -> &Heading {
        &self.heading
    }

    pub fn items(&self) -> &[Item] {
        &self.items
    }
}

/// Everything a rendering says, in order. Only [`RenderPlan::new`] makes one.
#[derive(Clone, PartialEq, Eq)]
pub struct RenderPlan {
    id: TemplateId,
    audience: Audience,
    status: &'static str,
    confirmation: Option<&'static str>,
    sections: Vec<Section>,
    /// Cited aliases and their revisions, in an explanatory rendering.
    sources: Vec<(String, u32)>,
    source_wording: &'static str,
}

impl fmt::Debug for RenderPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RenderPlan({} fields)", self.field_ids().count())
    }
}

/// Why there is no text. It names contract fields, never content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderError {
    UnknownTemplate,
    /// The template is for another task.
    WrongTask,
    /// The profile does not allow the decision's status.
    StatusNotAllowed,
    /// The template has no part for a field that is required or filled.
    Unmapped(Slot),
    /// The template lists a part twice.
    Duplicate(Slot),
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownTemplate => f.write_str("no such template revision"),
            Self::WrongTask => f.write_str("the template is for another task"),
            Self::StatusNotAllowed => f.write_str("the profile does not allow the status"),
            Self::Unmapped(slot) => write!(f, "the template cannot show {}", slot.field()),
            Self::Duplicate(slot) => write!(f, "the template shows {} twice", slot.field()),
        }
    }
}

impl std::error::Error for RenderError {}

/// The decision's fields, each with the part it belongs in.
fn items(decision: &ValidatedDecision, wording: &Wording) -> Vec<(Part, Item)> {
    let mut found = Vec::new();
    let mut add = |part: Part, at: usize, words, value, citations: &[Citation]| {
        let item = Item {
            field: format!("{}[{at}]", part.slot().field()),
            wording: words,
            value,
            citations: citations.to_vec(),
        };
        found.push((part, item));
    };
    let claims = [
        (Part::Findings, decision.findings().collect::<Vec<_>>()),
        (Part::Exceptions, decision.exceptions().collect()),
    ];
    for (part, claims) in claims {
        for (at, (finding, support)) in claims.into_iter().enumerate() {
            let words = match support {
                Support::Supported => wording.supported,
                Support::Uncertain => wording.uncertain,
            };
            let value = Value::Text(finding.claim.clone());
            add(part, at, words, value, &finding.evidence);
        }
    }
    for (at, text) in decision.recommendations().iter().enumerate() {
        let value = Value::Text(text.clone());
        add(Part::Recommendations, at, wording.proposed, value, &[]);
    }
    for (at, claim) in decision.actions_taken().iter().enumerate() {
        let (part, words) = match claim.state {
            ActionState::Confirmed => (Part::Completed, wording.confirmed),
            ActionState::Requested => (Part::NotCompleted, wording.requested),
            ActionState::Failed => (Part::NotCompleted, wording.failed),
            // Also any state added later: it is not known to have succeeded.
            _ => (Part::NotCompleted, wording.unresolved),
        };
        add(part, at, words, Value::Text(claim.target.clone()), &[]);
    }
    for (at, text) in decision.unknowns().iter().enumerate() {
        let value = Value::Text(text.clone());
        add(Part::Unknowns, at, wording.unknown, value, &[]);
    }
    for (at, wanted) in decision.needs_context().iter().enumerate() {
        let value = Value::Context {
            handle: wanted.handle.clone(),
            revision: wanted.revision,
        };
        add(Part::NeedsContext, at, wording.wanted, value, &[]);
    }
    for (at, link) in decision.artifacts().iter().enumerate() {
        let value = Value::Artifact(link.clone());
        add(Part::Artifacts, at, wording.attachment, value, &[]);
    }
    found
}

impl RenderPlan {
    pub fn new(decision: &ValidatedDecision, template: &Template) -> Result<Self, RenderError> {
        if template.task != decision.task() {
            return Err(RenderError::WrongTask);
        }
        let rule = decision
            .obligations()
            .ok_or(RenderError::StatusNotAllowed)?;
        let mut sections: Vec<Section> = Vec::new();
        for heading in &template.headings {
            if sections.iter().any(|s| s.heading.part == heading.part) {
                return Err(RenderError::Duplicate(heading.part.slot()));
            }
            sections.push(Section {
                heading: heading.clone(),
                items: Vec::new(),
            });
        }
        for &slot in rule.require {
            if !sections.iter().any(|s| s.heading.part.slot() == slot) {
                return Err(RenderError::Unmapped(slot));
            }
        }
        for (part, item) in items(decision, template.wording) {
            sections
                .iter_mut()
                .find(|s| s.heading.part == part)
                .ok_or(RenderError::Unmapped(part.slot()))?
                .items
                .push(item);
        }
        sections.retain(|s| !s.items.is_empty());
        let sources = match template.id.form {
            Form::Short => Vec::new(),
            Form::Explanatory => decision
                .revisions()
                .iter()
                .map(|(alias, revision)| (alias.clone(), *revision))
                .collect(),
        };
        Ok(Self {
            id: template.id,
            audience: template.audience,
            status: status_line(decision.status()),
            confirmation: confirmation(decision.task(), decision.status()),
            sections,
            sources,
            source_wording: template.wording.sources,
        })
    }

    pub fn template(&self) -> TemplateId {
        self.id
    }

    pub fn audience(&self) -> Audience {
        self.audience
    }

    /// The fixed sentence for the status a reader may be told.
    pub fn status_wording(&self) -> &'static str {
        self.status
    }

    pub fn confirmation_wording(&self) -> Option<&'static str> {
        self.confirmation
    }

    /// Only the sections that have items.
    pub fn sections(&self) -> &[Section] {
        &self.sections
    }

    /// `status`, then every field in the order it is shown.
    pub fn field_ids(&self) -> impl Iterator<Item = &str> {
        let items = self.sections.iter().flat_map(|s| &s.items);
        std::iter::once("status").chain(items.map(Item::field))
    }

    pub fn artifact_refs(&self) -> impl Iterator<Item = &ArtifactLink> {
        let items = self.sections.iter().flat_map(|s| &s.items);
        items.filter_map(|item| match &item.value {
            Value::Artifact(link) => Some(link),
            _ => None,
        })
    }
}

/// An untrusted literal as it appears in [`plain_text`]: on one line, in
/// logical order and with no bracket of its own. Reversible.
pub fn escape_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' | '[' | ']' => out.extend(['\\', c]),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            // Controls, line separators and direction marks.
            c if c.is_control()
                || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}') =>
            {
                out.extend(c.escape_unicode());
            }
            c => out.push(c),
        }
    }
    out
}

pub(crate) fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// The label before the value, and the value escaped for one line.
fn shown(at: usize, item: &Item) -> (String, String) {
    match &item.value {
        Value::Text(text) => (item.wording.into(), escape_text(text)),
        Value::Context { handle, revision } => (
            item.wording.into(),
            format!("{} (revision {revision})", escape_text(handle)),
        ),
        Value::Artifact(link) => (
            format!("{} {}", item.wording, at + 1),
            format!("{}, {} bytes", escape_text(&link.media_type), link.length),
        ),
    }
}

/// The plan as lines of text.
pub fn plain_text(plan: &RenderPlan) -> String {
    let mut out = format!("{}\n", plan.status);
    if let Some(line) = plan.confirmation {
        let _ = writeln!(out, "{line}");
    }
    for section in &plan.sections {
        let _ = writeln!(out, "\n{}", section.heading.title);
        if let Some(note) = section.heading.note {
            let _ = writeln!(out, "{note}");
        }
        for (at, item) in section.items.iter().enumerate() {
            let (label, value) = shown(at, item);
            let _ = write!(out, "- {label}: {value}");
            for citation in &item.citations {
                let _ = write!(out, " [{}]", citation.as_str());
            }
            out.push('\n');
        }
    }
    if !plan.sources.is_empty() {
        out.push('\n');
        for (alias, revision) in &plan.sources {
            let words = plan.source_wording;
            let _ = writeln!(out, "{words}: {alias}, revision {revision}");
        }
    }
    out
}

/// The plan as an HTML fragment with no markup, link or attribute taken from
/// the record.
pub fn browser_html(plan: &RenderPlan) -> String {
    let paragraph = |out: &mut String, text: &str| {
        let _ = writeln!(out, "<p>{}</p>", escape_html(text));
    };
    let mut out = String::from("<article>\n");
    paragraph(&mut out, plan.status);
    if let Some(line) = plan.confirmation {
        paragraph(&mut out, line);
    }
    for section in &plan.sections {
        let title = escape_html(section.heading.title);
        let _ = writeln!(out, "<section>\n<h2>{title}</h2>");
        if let Some(note) = section.heading.note {
            paragraph(&mut out, note);
        }
        out.push_str("<ul>\n");
        for (at, item) in section.items.iter().enumerate() {
            let (label, value) = shown(at, item);
            let (label, value) = (escape_html(&label), escape_html(&value));
            let _ = write!(out, "<li>{label}: <bdi>{value}</bdi>");
            for citation in &item.citations {
                let _ = write!(out, " <cite>[{}]</cite>", escape_html(citation.as_str()));
            }
            out.push_str("</li>\n");
        }
        out.push_str("</ul>\n</section>\n");
    }
    for (alias, revision) in &plan.sources {
        let words = plan.source_wording;
        paragraph(&mut out, &format!("{words}: {alias}, revision {revision}"));
    }
    out.push_str("</article>\n");
    out
}

/// One finished rendering.
#[derive(Clone, PartialEq, Eq)]
pub struct Rendered {
    pub text: String,
    /// The same content as safe HTML.
    pub html: String,
    /// `status`, then each record field in the order shown.
    pub emitted_field_ids: Vec<String>,
    /// As in the record. Reading one needs the run's scope.
    pub artifact_refs: Vec<ArtifactLink>,
}

impl fmt::Debug for Rendered {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Rendered({} fields)", self.emitted_field_ids.len())
    }
}

/// Renders with a given template. It returns all of the text or an error.
pub fn render_with(
    decision: &ValidatedDecision,
    template: &Template,
) -> Result<Rendered, RenderError> {
    let plan = RenderPlan::new(decision, template)?;
    Ok(Rendered {
        text: plain_text(&plan),
        html: browser_html(&plan),
        emitted_field_ids: plan.field_ids().map(str::to_owned).collect(),
        artifact_refs: plan.artifact_refs().cloned().collect(),
    })
}

/// Renders with the template of the decision's task.
pub fn render(decision: &ValidatedDecision, id: TemplateId) -> Result<Rendered, RenderError> {
    let template = template(decision.task(), id).ok_or(RenderError::UnknownTemplate)?;
    render_with(decision, &template)
}
