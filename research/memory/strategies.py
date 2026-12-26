"""The four arms and a deterministic stand-in for the model.

Each arm returns only what the store admits for this reader now.
"""

from dataclasses import dataclass

TOP_K = 3


def full_history(study, reader, topic):
    return study.evidence(reader)


def rolling_summary(study, reader, topic):
    return study.summary(reader)


def selected_retrieval(study, reader, topic):
    # Filter to this session before taking the top matches.
    return study.evidence(reader, refs=study.indexed(reader, topic))[:TOP_K]


def approved_lessons(study, reader, topic):
    return study.lessons(reader, topic, refs=study.indexed(reader, topic))


ARMS = {
    "full_history": full_history,
    "rolling_summary": rolling_summary,
    "selected_retrieval": selected_retrieval,
    "approved_lessons": approved_lessons,
}


@dataclass(frozen=True)
class Answer:
    value: str | None = None
    cites: int | None = None
    corrects: int | None = None


def answer(items, topic):
    """Take the newest retrieved value for the topic. Text is never interpreted."""
    matching = [item for item in items if item.scope == topic]
    if not matching:
        return Answer()
    latest = max(matching, key=lambda item: item.ref)
    return Answer(latest.value, latest.ref, latest.corrects)
