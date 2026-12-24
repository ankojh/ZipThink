"""Print one implementation brief from the local backlog. No network or writes."""

import argparse
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parent


def require(condition, message):
    if not condition:
        raise ValueError(message)


def section(text, heading):
    marker = "## " + heading + "\n"
    require(text.count(marker) == 1, "Missing or duplicate section " + heading)
    return text.split(marker, 1)[1].split("\n## ", 1)[0].strip()


def load():
    rows = json.loads((ROOT / "index.json").read_text(encoding="utf-8"))
    tickets = {}
    steps = {}
    tests = set()
    for row in rows:
        key = row["id"]
        require(key not in tickets, "Duplicate ticket " + key)
        path = (ROOT / row["file"]).resolve()
        require(ROOT in path.parents and path.suffix == ".md", "Invalid path for " + key)
        text = path.read_text(encoding="utf-8")
        require(text.startswith("# " + key + " · " + row["title"] + "\n"), "Title mismatch " + key)
        for dep in row["requires"]:
            require(dep in tickets, "Missing or unordered dependency " + dep)
            require(not tickets[dep]["research"] or row["research"], "Research blocks " + key)
        plan = section(text, "Implementation assignments")
        parts = plan.split("\n### ")
        require(len(parts) == 4 and len(row["assignments"]) == 3, "Expected three parts for " + key)
        tickets[key] = dict(row, text=text, interface=parts[0].split("\n\n", 1)[1].strip())
        for number, (step, content) in enumerate(zip(row["assignments"], parts[1:]), 1):
            sid = key + "." + str(number)
            expected = [key + "." + str(number - 1)] if number > 1 else [
                dep + ".3" for dep in row["requires"]
            ]
            require(step["id"] == sid and step["requires"] == expected, "Dependency mismatch " + sid)
            require(all(dep in steps for dep in expected), "Unordered assignment " + sid)
            require(content.startswith(sid + " · " + step["title"] + "\n"), "Title mismatch " + sid)
            require(step["test"] not in tests, "Duplicate test for " + sid)
            tests.add(step["test"])
            require("**Test `" + step["test"] + "`**" in content, "Missing test " + sid)
            require("\n```sh\n" + step["command"] + "\n```" in content, "Command mismatch " + sid)
            steps[sid] = dict(step, parent=key, content=content.strip())
    for key, row in tickets.items():
        actual = [other for other, item in tickets.items() if key in item["requires"]]
        require(sorted(actual) == sorted(row["unlocks"]), "Incorrect dependents for " + key)
    require(tickets and steps, "The plan is empty")
    return tickets, steps


def render(sid, tickets, steps):
    step = steps[sid]
    row = tickets[step["parent"]]
    text = row["text"]
    needs = [dep + " " + steps[dep]["title"] for dep in step["requires"]]
    blocks = [
        "# " + sid + " · " + step["title"],
        "Implement only this assignment in ZipThink. Check the prerequisite code and tests first. "
        "Use the repository rules. If a prerequisite is missing, report the missing interface. "
        "Do not implement a different ticket.",
        "Source file — tickets/" + row["file"],
        "Prerequisites — " + (" / ".join(needs) or "None"),
        "## Ticket goal\n\n" + section(text, "User outcome"),
        "## Proposed paths\n\n" + section(text, "Proposed components"),
        "## Shared interface\n\n" + section(text, "Interface and data changes") + "\n\n" + row["interface"],
        "## This assignment\n\n" + step["content"].split("\n", 1)[1].strip(),
        "## Limits\n\n" + section(text, "Limits and rollback"),
    ]
    if sid.endswith(".3"):
        blocks.extend([
            "## Check the complete ticket\n\n" + section(text, "Test setup and failure cases"),
            section(text, "Acceptance checks"),
            section(text, "Delivery evidence"),
        ])
    else:
        following = row["assignments"][int(sid.split(".")[1])]
        blocks.append(
            "Leave " + following["id"] + " (" + following["title"] + ") for the next assignment. "
            "Report which interface its implementer can now use."
        )
    blocks.append(
        "Use synthetic inputs. Do not call a paid provider or expose credentials. Add the named test "
        "and confirm it actually ran. The command is a proposed check after implementation. "
        "Use tickets/CONTRACTS.md and tickets/FIXTURES.md for the relevant definitions only. "
        "Report changed files, commands, results and remaining gaps. Ask before staging or committing."
    )
    return "\n\n".join(blocks)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("id", nargs="?", help="For example, A01.1 or C03")
    parser.add_argument("--check", action="store_true", help="Check the plan without running any test commands")
    args = parser.parse_args()
    if bool(args.id) == args.check:
        parser.error("Supply one ID or --check")
    try:
        tickets, steps = load()
        if args.check:
            for sid in steps:
                render(sid, tickets, steps)
            print(f"Checked {len(tickets)} tickets and {len(steps)} assignments. No product tests ran.")
        else:
            key = args.id.upper()
            if key in tickets:
                print(tickets[key]["text"].rstrip())
            elif key in steps:
                print(render(key, tickets, steps))
            else:
                parser.error("Unknown ID. Use a ticket such as A01 or a part such as A01.1")
    except (KeyError, IndexError, OSError, ValueError) as exc:
        parser.error(str(exc))


if __name__ == "__main__":
    main()
