# Local setup and diagnostics

```sh
zipthink init                     # write private settings once
zipthink doctor --offline --json  # diagnose without any network traffic
```

Both take `--config PATH` and `--json`. The default is `$XDG_CONFIG_HOME/zipthink/config.yaml`, else `~/.config/zipthink/config.yaml`, never a file from the working directory.

- `init` writes [`config/example.yaml`](../../config/example.yaml) with mode 0600 (new directories 0700). It never changes an existing file and refuses a symlink or another user's file. Loading also refuses a file that others can write.
- The `mock` profile is selected and works without a key. The `claude` example reads `ANTHROPIC_API_KEY` from the server environment. To use it, export the key, list exact model IDs, add `claude` to `policy.privacy.allowed_connections`, set a spend cap above zero and set `selected: claude`.
- A credential is `not_required`, `missing` (unset or empty), `present_unverified`, `unsupported` or `verified`. Offline checks never report `verified`, and no network check exists yet. No live provider is verified.
- `doctor` reads only the configured variable names and never shows a value. It binds and releases the listen port without sending.

The settings are strict YAML: unknown keys are rejected. `policy` is an ordinary [installation policy](compile-installation-and-request-policies.md). Server code loads the same file with `zipthink_core::InstallationConfig`; later settings must be optional keys so that existing files keep loading.

## Example

```json
{"ready":true,"selected":"mock","config_path":"/home/a/.config/zipthink/config.yaml",
 "connections":[{"alias":"claude","provider":"anthropic","auth_kind":"api_key","env_name":"ANTHROPIC_API_KEY","models":[],"status":"missing","policy_problem":"not_allowed_by_policy","model_problem":"no_models_listed"}],
 "checks":[{"name":"connections.claude.credential","status":"missing","code":"variable_missing"}]}
```

(Lists shortened.)

## Failure response

| Exit | Meaning |
|---|---|
| 0 | Settings exist, or the selected profile is usable. Warnings may remain. |
| 1 | `init` could not write. No partial file is left. |
| 2 | Invalid usage, invalid or missing settings, or a refused target. |
| 3 | The selected connection is unavailable; see its failed checks. |

An invalid file names the field, never the value: `config: failed (not_loopback) at server.listen`. To recover, fix that field, or move the file away and run `init` again.
