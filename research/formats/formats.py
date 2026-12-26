"""Offline registry of the representations under study, and their checks.

Every encoder is a pure function of authored statements. Tokenizers are small
stand-ins and are not any provider's tokenizer.
"""

import json
import re

SCHEMA = {
    "type": "object",
    "required": ["records"],
    "properties": {
        "records": {
            "type": "array",
            "items": {"type": "object", "required": ["ref", "kind", "text"]},
        }
    },
}


def _labeled(statements):
    return "Labeled statements:\n" + "".join(
        "[%s] %s: %s\n" % (s["ref"], s["kind"].upper(), s["concise"]) for s in statements
    )


def _keyword(statements):
    return "".join("%s: %s\n" % (s["ref"], s["keywords"]) for s in statements)


def _prose(statements):
    return " ".join("%s [%s]" % (s["concise"], s["ref"]) for s in statements)


def _schema(statements):
    # The schema and the references travel with the records and are counted.
    return json.dumps(
        {
            "schema": SCHEMA,
            "records": [
                {"ref": s["ref"], "kind": s["kind"], "text": s["concise"]} for s in statements
            ],
        },
        separators=(",", ":"),
        ensure_ascii=False,
    )


# There is no extractive encoder: that arm is third party and stays disabled.
ENCODERS = {"labeled.1": _labeled, "keyword.1": _keyword, "prose.1": _prose, "schema.1": _schema}

# The extra instruction an output profile sends. It is charged as input.
OUTPUT_INSTRUCTIONS = {
    "labeled.1": "Answer as labeled statements: [ref] KIND: text.",
    "keyword.1": "Answer as keywords, one line per ref: ref: words.",
    "prose.1": "Answer in concise prose and cite each ref in brackets.",
    "schema.1": "Answer as JSON matching " + json.dumps(SCHEMA, separators=(",", ":")),
}


def _words(text):
    return len(re.findall(r"\w+|[^\w\s]", text))


def _quads(text):
    return (len(text.encode("utf-8")) + 3) // 4


TOKENIZERS = {"synthetic-a": _words, "synthetic-b": _quads}


def readable(text):
    """The text a reader sees: JSON escaping is undone, anything else is as is."""
    try:
        value = json.loads(text)
    except ValueError:
        return text
    found = []

    def walk(node):
        if isinstance(node, str):
            found.append(node)
        elif isinstance(node, dict):
            for child in node.values():
                walk(child)
        elif isinstance(node, list):
            for child in node:
                walk(child)

    walk(value)
    return "\n".join(found)


def check(text, obligations, refs):
    """Judge one representation against what it must keep."""
    seen = readable(text)
    cited = set(re.findall(r"\bS\d+\b", text))
    return {
        "missing_facts": [f for f in obligations["facts"] if f not in seen],
        "altered_bytes": [e for e in obligations["exact"] if e not in seen],
        "altered_scope": [p for p in obligations["scope"] if p not in seen],
        "missing_citations": sorted(set(refs) - cited),
        "invalid_citations": sorted(cited - set(refs)),
    }
