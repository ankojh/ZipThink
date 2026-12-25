# Policy editor and privacy controls

## What you get

- **Policies** (`/policies`): the emergency bypass switch, the workload policies,
  and an editor for each. `/policies/{id}/revisions` lists what was saved,
  exports it, and rolls back.
- **Privacy** (`/settings/privacy`): what is stored, how long content lives,
  what is still waiting to be removed, and deletion of captured content.

## The editor

Every field is either inherited or "set here". An absent field and a `false`,
`0` or empty list are different things, and the editor never turns one into
another. A value it cannot read is sent as typed, so the server refuses it.

The page does not merge policies itself. "Check draft" asks the server, which
answers with the effective value of each field and the layer that set it.

**Save revision** stores the draft. **Activate** makes it apply to new requests.
They are separate. A preview calls no provider and costs nothing. The comparison
link only opens the form, and comparisons use the installation policy.

## Example

Two people edit policy `build`. The first activates `strategy: input`. The
second, who started earlier, presses Save with `strategy: output`. The server
answers 409. The second draft stays on screen beside the new active values, and
nothing can be written until the differences have been chosen.

## API additions

- `GET /zipthink/v1/policies`: `version` and `installation`
  (`[{field, value, layer}]`). `GET /policies/{id}`: `version`.
- `POST /policies/{id}/validate`: `effective` and the canonical `document`.
- `POST /policies/{id}/revisions?expected_active=REVISION` (empty for none):
  409 if another revision is active. Without the parameter nothing changes.
- `POST /preview`: `options.policy_revision` plans with a stored revision of
  `options.policy`. It needs permission to manage policies, and no live request
  can use it.
- `GET /zipthink/v1/privacy`:
  `{storage, capture, content_ttl_ms, cleanup_pending, can_delete}`.

## Failures

| What happens | What the page does |
| --- | --- |
| Invalid field (400) | Shows the reason beside it and moves focus there. A failed import leaves the draft as it was. |
| Active revision moved (409) | Keeps the draft and asks for a review. It never retries by itself. |
| Needs a promotion approval | Activate is off. Nothing in this release gives approvals. |
| Unknown gateway version | No writes; history stays readable. |
| No permission (403) | Says so and offers no change. |
| Deletion refused | Says it was not deleted. |
| Connection lost during deletion | Says the result is unknown. |
| Bypass state unreadable | Says "unknown", not "off". |

## Limits

- Storage and capture are read from the configuration file at start. The page
  shows the lines to change; it writes no file.
- "Access is removed" does not mean erased from backups.
- The privacy page lists only recent runs. Delete older ones from their trace.
