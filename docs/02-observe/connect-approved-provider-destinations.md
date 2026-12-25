# Connect approved provider destinations

`zipthink-providers` is the only way a request leaves the gateway. (An application that
[embeds ZipThink](../06-integrations/publish-the-embedded-rust-interface.md) may send through its own provider
instead, under the same checks of the connection and policy.) A connection in
the settings file fixes the origin, models, data classes, auth kind and the
server variable that holds the key. Clients cannot choose a URL or path, and
their keys, cookies and `X-ZipThink-*` headers are never forwarded.

`Transport::send_once` checks, in order: protocol, origin, the model named in the
body, the data class and `policy.privacy.allowed_connections`. Only then does it
read the variable. It reads it on every dispatch, so a rotated or removed key
takes effect at once; there is no fallback to another connection.

## Example

```yaml
- alias: claude
  provider: anthropic
  base_url: https://api.anthropic.com
  auth: {kind: api_key, env: ANTHROPIC_API_KEY}   # bearer sends Authorization: Bearer
  models: [the-exact-model-id]
  data_classes: [general, internal]   # optional; omitted means [general]
  renderer_fields: [status, findings] # optional; record fields a renderer may get, omitted means all
  api_version: "2023-06-01"           # optional; used when the client sends none
```

Only `anthropic-version`, `anthropic-beta`, `content-type` and `accept` are
copied from the client. Body bytes are unchanged. TLS is always verified against
the system trust store (`SSL_CERT_FILE` is honoured). Plain HTTP works only for
`provider: mock` and `provider: local` (a [local runtime](../06-integrations/connect-an-approved-local-inference-server.md))
on loopback; a mock may take a test key. There are no
redirects, retries, proxies, cookies or connection reuse.

Use a key or token the provider permits for API use. A subscription does not by
itself permit it.

## Failure response

| Failure | `delivery` / `retry` |
| --- | --- |
| Origin, model, data class or policy refused; key missing or invalid | `not_sent` / `never` |
| DNS or TCP connect failed (`connect_failed`) | `not_sent` / `safe` |
| Certificate or handshake failed (`tls_failed`) | `not_sent` / `never` |
| Connection lost or cancelled before a response | `unknown` / `ambiguous` |
| Redirect (`unexpected_redirect`; the target is not shown) | `unknown` / `never` |
| Body cut, cancelled or over the size limit | `incomplete` |

Errors never contain the URL, a header value or a body. Other 4xx and 5xx
responses are returned as responses, with safe headers and the request ID.

Nothing here has been checked against a live provider.
