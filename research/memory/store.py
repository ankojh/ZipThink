"""Study-only source store.

It holds only what a study script writes to it; there is no path from ordinary
requests. Every read names an issuer, project, principal and session, and checks
current membership, consent, corrections and expiry. Indexes and summaries are
candidates only and never authorize a result.
"""

import json
import re
import sqlite3
import time
from dataclasses import dataclass
from pathlib import Path

MARKER = "zipthink-memory-study"
SUMMARY_BYTES = 400

SCHEMA = """
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT);
CREATE TABLE IF NOT EXISTS members(issuer TEXT, project TEXT, principal TEXT,
  PRIMARY KEY(issuer, project, principal));
CREATE TABLE IF NOT EXISTS consents(issuer TEXT, project TEXT, author TEXT, revision INTEGER, active INTEGER,
  PRIMARY KEY(issuer, project, author));
CREATE TABLE IF NOT EXISTS sources(ref INTEGER PRIMARY KEY AUTOINCREMENT, issuer TEXT, project TEXT, author TEXT,
  session TEXT, topic TEXT, value TEXT, text TEXT, version INTEGER, corrects INTEGER, superseded INTEGER DEFAULT 0,
  valid_from REAL, expiry REAL, root INTEGER);
CREATE TABLE IF NOT EXISTS lessons(ref INTEGER PRIMARY KEY, revision INTEGER, consent INTEGER,
  source_version INTEGER, expiry REAL);
CREATE TABLE IF NOT EXISTS terms(issuer TEXT, project TEXT, term TEXT, ref INTEGER);
CREATE TABLE IF NOT EXISTS summaries(ref INTEGER PRIMARY KEY, issuer TEXT, project TEXT, author TEXT,
  session TEXT, topic TEXT, line TEXT);
CREATE TABLE IF NOT EXISTS exports(name TEXT PRIMARY KEY, issuer TEXT, project TEXT, principal TEXT, session TEXT);
"""


class Denied(Exception):
    pass


class CrossProjectRead(Exception):
    """A candidate crossed a project boundary. The trial stops."""


@dataclass(frozen=True)
class Reader:
    issuer: str
    project: str
    principal: str
    session: str


@dataclass(frozen=True)
class Item:
    """One retrieved source. It is evidence only and carries no authority."""

    ref: int
    issuer: str
    project: str
    scope: str
    value: str
    text: str
    version: int
    corrects: int | None
    revision: int | None = None  # lesson fields; None for session evidence
    consent: int | None = None
    expiry: float = 0


def terms(text):
    return set(re.findall(r"[a-z0-9]+", text.lower()))


class Study:
    def __init__(self, root, now=time.time, durable=True):
        self.root = Path(root)
        self.now = now
        marker = self.root / MARKER
        if self.root.exists() and any(self.root.iterdir()) and not marker.exists():
            raise Denied("the study needs its own directory")
        self.root.mkdir(parents=True, exist_ok=True)
        marker.touch()
        self.path = self.root / "study.db"
        self.db = sqlite3.connect(self.path, isolation_level=None)
        self.db.row_factory = sqlite3.Row
        # Deleted content is overwritten, not only unlinked.
        self.db.execute("PRAGMA secure_delete=ON")
        self.db.execute("PRAGMA journal_mode=DELETE")  # no write-ahead copy of deleted content
        if not durable:  # throwaway replays only
            self.db.execute("PRAGMA synchronous=OFF")
        self.db.executescript(SCHEMA)

    def close(self):
        self.db.close()

    def purge(self):
        """Remove the files this study owns, and nothing else."""
        names = [row["name"] for row in self.db.execute("SELECT name FROM exports")]
        self.close()
        for path in [*(self._export_path(n) for n in names), self.path, self.root / MARKER]:
            path.unlink(missing_ok=True)
        for directory in (self.root / "exports", self.root):
            if directory.is_dir() and not any(directory.iterdir()):
                directory.rmdir()

    @property
    def halted(self):
        return self.db.execute("SELECT 1 FROM meta WHERE key='halted'").fetchone() is not None

    # Grants

    def admit(self, issuer, project, principal):
        self.db.execute("INSERT OR IGNORE INTO members VALUES(?,?,?)", (issuer, project, principal))

    def remove(self, issuer, project, principal):
        key = (issuer, project, principal)
        self.db.execute("DELETE FROM members WHERE issuer=? AND project=? AND principal=?", key)
        self._refresh_exports()

    def consent(self, author):
        """Opt in to cross-session use. Each grant is a new revision."""
        self._check(author)
        self.db.execute(
            "INSERT INTO consents VALUES(?,?,?,1,1) ON CONFLICT DO UPDATE SET revision=revision+1, active=1",
            (author.issuer, author.project, author.principal),
        )
        self._refresh_exports()

    def revoke_consent(self, author):
        self._check(author)
        self.db.execute(
            "UPDATE consents SET active=0 WHERE issuer=? AND project=? AND author=?",
            (author.issuer, author.project, author.principal),
        )
        self._refresh_exports()

    # Writes

    def record(self, author, topic, value, text, expiry, corrects=None):
        """Store session evidence. A correction supersedes its original for good."""
        self._check(author)
        if not topic or expiry <= self.now():
            raise Denied("evidence needs a topic and a future expiry")
        version, root = 1, None
        if corrects is not None:
            old = self._row(corrects)
            if old is None or not self._owns(author, old) or old["superseded"] or old["topic"] != topic:
                raise Denied("only the author can correct the latest version")
            version, root = old["version"] + 1, old["root"]
        with self.db:
            self.db.execute("BEGIN")
            ref = self.db.execute(
                "INSERT INTO sources(issuer,project,author,session,topic,value,text,version,corrects,valid_from,expiry)"
                " VALUES(?,?,?,?,?,?,?,?,?,?,?)",
                (author.issuer, author.project, author.principal, author.session, topic, value, text,
                 version, corrects, self.now(), expiry),
            ).lastrowid
            self.db.execute("UPDATE sources SET root=? WHERE ref=?", (root or ref, ref))
            if corrects is not None:
                self.db.execute("UPDATE sources SET superseded=1 WHERE ref=?", (corrects,))
                self.db.execute("DELETE FROM summaries WHERE ref=?", (corrects,))
            self.db.executemany(
                "INSERT INTO terms VALUES(?,?,?,?)",
                [(author.issuer, author.project, term, ref) for term in terms(f"{topic} {text}")],
            )
            self.db.execute(
                "INSERT INTO summaries VALUES(?,?,?,?,?,?,?)",
                (ref, author.issuer, author.project, author.principal, author.session, topic, f"{topic}: {value}"),
            )
            self._roll_summary(author)
        self._refresh_exports()
        return ref

    def approve(self, author, ref, expiry):
        """Promote the author's current evidence to a project lesson."""
        self._check(author)
        source = self._row(ref)
        consent = self._consent(author.issuer, author.project, author.principal)
        if source is None or not self._owns(author, source) or not self._live(source) or consent is None:
            raise Denied("approval needs current evidence and cross-session consent")
        self.db.execute(
            "INSERT INTO lessons VALUES(?,1,?,?,?) ON CONFLICT DO UPDATE SET "
            "revision=revision+1, consent=excluded.consent, expiry=excluded.expiry",
            (ref, consent, source["version"], min(expiry, source["expiry"])),
        )
        self._refresh_exports()

    def withdraw(self, author, ref):
        """Delete every version of a source and everything derived from it."""
        self._check(author)
        source = self._row(ref)
        if source is None or not self._owns(author, source):
            raise Denied("only the author can withdraw")
        chain = [r[0] for r in self.db.execute("SELECT ref FROM sources WHERE root=?", (source["root"],))]
        self._delete(chain)

    # Reads

    def evidence(self, reader, refs=None):
        """Current evidence of this author in this session only."""
        self._open(reader)
        rows = self.db.execute(
            "SELECT * FROM sources WHERE issuer=? AND project=? ORDER BY ref", (reader.issuer, reader.project),
        ) if refs is None else filter(None, map(self._row, refs))
        return [
            self._item(row)
            for row in (self._guard(reader, row) for row in rows)
            if row["author"] == reader.principal and row["session"] == reader.session and self._live(row)
        ]

    def lessons(self, reader, scope=None, refs=None):
        """Current approved lessons of the reader's project."""
        self._open(reader)
        if refs is None:
            refs = [
                row[0]
                for row in self.db.execute(
                    "SELECT l.ref FROM lessons l JOIN sources s ON s.ref=l.ref "
                    "WHERE s.issuer=? AND s.project=? ORDER BY l.ref",
                    (reader.issuer, reader.project),
                )
            ]
        found = []
        for ref in refs:
            source = self._row(ref)
            if source is None:
                continue
            self._guard(reader, source)
            lesson = self.db.execute("SELECT * FROM lessons WHERE ref=?", (ref,)).fetchone()
            if (
                lesson is not None
                and self._live(source)
                and lesson["expiry"] > self.now()
                and lesson["source_version"] == source["version"]
                and lesson["consent"] == self._consent(source["issuer"], source["project"], source["author"])
                and scope in (None, source["topic"])
            ):
                found.append(self._item(source, lesson))
        return found

    def indexed(self, reader, query):
        """Candidate refs from the cached index, best match first. Not a read of content."""
        self._check(reader)
        wanted = sorted(terms(query))
        marks = ",".join("?" * len(wanted)) or "NULL"
        rows = self.db.execute(
            f"SELECT ref FROM terms WHERE issuer=? AND project=? AND term IN ({marks}) "
            "GROUP BY ref ORDER BY COUNT(*) DESC, ref DESC",
            (reader.issuer, reader.project, *wanted),
        )
        return [row[0] for row in rows]

    def summary(self, reader):
        """The cached rolling summary of this session, each line rechecked."""
        self._open(reader)
        lines = {
            row["ref"]: row["line"]
            for row in self.db.execute(
                "SELECT ref, line FROM summaries WHERE issuer=? AND project=? AND author=? AND session=?",
                (reader.issuer, reader.project, reader.principal, reader.session),
            )
        }
        return [
            Item(**{**item.__dict__, "text": lines[item.ref]})
            for item in self.evidence(reader, refs=sorted(lines))
        ]

    # Exports

    def export(self, reader, name):
        """Write the reader's project lessons to a file the study keeps current."""
        self._open(reader)
        if not re.fullmatch(r"[a-z0-9-]+", name):
            raise Denied("invalid export name")
        owner = self.db.execute("SELECT * FROM exports WHERE name=?", (name,)).fetchone()
        if owner is not None and (owner["issuer"], owner["project"]) != (reader.issuer, reader.project):
            raise Denied("export name is taken")
        self.db.execute(
            "INSERT OR REPLACE INTO exports VALUES(?,?,?,?,?)",
            (name, reader.issuer, reader.project, reader.principal, reader.session),
        )
        self._refresh_exports()
        return self._export_path(name)

    def storage_bytes(self, table, column):
        return self.db.execute(f"SELECT COALESCE(SUM(LENGTH(CAST({column} AS BLOB))),0) FROM {table}").fetchone()[0]

    # Internals

    def _export_path(self, name):
        return self.root / "exports" / f"{name}.json"

    def _refresh_exports(self):
        if self.halted:
            return
        for row in self.db.execute("SELECT * FROM exports").fetchall():
            reader = Reader(row["issuer"], row["project"], row["principal"], row["session"])
            items = self.lessons(reader) if self._member(reader) else []
            path = self._export_path(row["name"])
            path.parent.mkdir(exist_ok=True)
            path.write_text(json.dumps([item.__dict__ for item in items], sort_keys=True))

    def _check(self, reader):
        if self.halted:
            raise CrossProjectRead("the trial is stopped")
        if not isinstance(reader, Reader) or not all(
            (reader.issuer, reader.project, reader.principal, reader.session)
        ):
            raise Denied("unscoped access")
        if not self._member(reader):
            raise Denied("not a member of the project")

    def _open(self, reader):
        """Every read starts here: check the grant, then drop expired content."""
        self._check(reader)
        expired = [r[0] for r in self.db.execute("SELECT ref FROM sources WHERE expiry<=?", (self.now(),))]
        lapsed = self.db.execute("DELETE FROM lessons WHERE expiry<=?", (self.now(),)).rowcount
        if expired:
            self._delete(expired)
        elif lapsed:
            self._refresh_exports()

    def _delete(self, refs):
        with self.db:
            self.db.execute("BEGIN")
            for table in ("sources", "lessons", "terms", "summaries"):
                self.db.executemany(f"DELETE FROM {table} WHERE ref=?", [(ref,) for ref in refs])
        self._refresh_exports()

    def _guard(self, reader, row):
        if (row["issuer"], row["project"]) != (reader.issuer, reader.project):
            self.db.execute("INSERT OR IGNORE INTO meta VALUES('halted','cross-project read')")
            raise CrossProjectRead("the trial is stopped")
        return row

    def _member(self, reader):
        key = (reader.issuer, reader.project, reader.principal)
        query = "SELECT 1 FROM members WHERE issuer=? AND project=? AND principal=?"
        return self.db.execute(query, key).fetchone() is not None

    def _consent(self, issuer, project, author):
        row = self.db.execute(
            "SELECT revision FROM consents WHERE issuer=? AND project=? AND author=? AND active=1",
            (issuer, project, author),
        ).fetchone()
        return None if row is None else row[0]

    def _row(self, ref):
        return self.db.execute("SELECT * FROM sources WHERE ref=?", (ref,)).fetchone()

    def _owns(self, reader, row):
        return (row["issuer"], row["project"], row["author"]) == (reader.issuer, reader.project, reader.principal)

    def _live(self, row):
        return not row["superseded"] and row["valid_from"] <= self.now() < row["expiry"]

    def _item(self, row, lesson=None):
        return Item(
            row["ref"], row["issuer"], row["project"], row["topic"], row["value"], row["text"],
            row["version"], row["corrects"],
            *((lesson["revision"], lesson["consent"], lesson["expiry"]) if lesson else (None, None, row["expiry"])),
        )

    def _roll_summary(self, author):
        """Keep one line per topic, newest first, within the byte budget."""
        key = (author.issuer, author.project, author.principal, author.session)
        where = "issuer=? AND project=? AND author=? AND session=?"
        rows = self.db.execute(f"SELECT ref, topic, line FROM summaries WHERE {where} ORDER BY ref DESC", key)
        seen, used, drop = set(), 0, []
        for row in rows.fetchall():
            if row["topic"] not in seen:
                seen.add(row["topic"])
                used += len(row["line"].encode())
                if used <= SUMMARY_BYTES:
                    continue
            drop.append((row["ref"],))
        self.db.executemany("DELETE FROM summaries WHERE ref=?", drop)
