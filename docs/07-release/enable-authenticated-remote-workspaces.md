# Share a protected workspace

Local mode remains the default. Run one persistent installation per project,
with its own hostname, loopback port, config directory and data directory.
Use metadata or capture storage. The public endpoint is a trusted HTTPS
terminator on the same host. Never expose the backend directly.

Register a public OIDC client for authorization code with S256 PKCE. For
example, register `https://p.example.org/zipthink/v1/oidc/callback` and set
these variables for `zipthink serve`:

```sh
export ZIPTHINK_REMOTE=1
export ZIPTHINK_PUBLIC_ORIGIN=https://p.example.org
export ZIPTHINK_OIDC_ISSUER=https://login.example.org
export ZIPTHINK_OIDC_CLIENT=workspace-p
export ZIPTHINK_ADMIN_SUBJECT=operator-42
```

Inject the same randomly generated 256-bit hex secret into the proxy and
`ZIPTHINK_TERMINATOR_PIN`. Accept only verified HTTPS for the public host.
Preserve Host and Origin, strip forwarded identity headers, and **overwrite**
`X-ZipThink-Terminator` with the secret on the loopback hop. Disable proxy
buffering, caching and logging of headers, queries and bodies. For a private
issuer CA set `ZIPTHINK_OIDC_CA` to its PEM path. Discovery and signing keys
load at startup. Restart to refresh them.

The exact issuer, client and first administrator's OIDC subject initialize
the project. The bootstrap grant lasts one year. Add a second admin and
renew access before expiry. In **Access**, save a subject as viewer (metadata),
operator (runs, comparisons and reports), reviewer (outcomes and review) or
admin (all operations including policies, exports and deletion). Grant captured
content separately, including for review. A service token permits native
execution and preview only. Copy it once. Saving its name again rotates it.

Invalid settings stop startup. Invalid logins or expired credentials return
401, and forbidden operations return 403 before resource lookup. Local codes
and project keys cannot authenticate remotely. Changing access ends the old
grant, drops streams and blocks subsequent queued sends. Already dispatched
work may finish. Browser sign-out ends that session only.

To roll back, disable proxy ingress, stop the process to discard sessions,
unset `ZIPTHINK_REMOTE` and restart on loopback. Revoke durable grants before
reenabling ingress if they should no longer work.

Ended grants are also listed in `access.revoked` in the data directory, so a
[restore](../runbooks/restore.md) does not bring them back. Keep its newest copy
apart from backups; a lost list stops startup. If a restore leaves no active
admin, the configured admin subject is granted admin again, without content.
