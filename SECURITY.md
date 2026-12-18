# Security Policy

## Supported Versions

`ferrimock` is pre-1.0. Security fixes land on `main` and ship in the next
release; only the latest released `0.x` version is supported.

| Version | Supported |
| ------- | --------- |
| Latest (`0.11.x`) | Yes |
| Earlier `0.x` releases | No |

## Reporting a Vulnerability

Please report security vulnerabilities privately through
[GitHub Security Advisories](https://github.com/salamaashoush/ferrimock/security/advisories/new)
rather than opening a public issue.

Include:

- The affected version (`ferrimock --version` or crate/npm version)
- The affected component (engine, CLI, MITM proxy, QuickJS scripting, HAR loader, `ferrimock-verify`, Node/Bun NAPI addon, or Playwright adapter)
- A minimal reproduction (YAML spec, HAR archive, or test case) and expected vs. actual security impact

We aim to acknowledge reports within 72 hours and coordinate a fix and disclosure
timeline before public release.

## Security Scope

Reports are especially valuable in the following areas:

- **MITM / VCR proxy & CA handling** — Certificate authority key handling,
  host-scoping bypasses in selective MITM mode, header/body smuggling, or
  unintended upstream forwarding.
- **QuickJS scripting sandbox (`scripting` feature)** — Escapes from the
  `ferrijs` QuickJS VM, unauthorized filesystem or network access (outbound
  `fetch` is disabled by design), memory/CPU limit bypasses, or host-process
  compromise when executing untrusted mock handlers.
- **HAR archive decompression & parsing** — Zip bombs, gzip decompression
  expansion attacks bypassing size limits, path traversal in `.har.zip`
  entries, or panics/DoS on malformed archives.
- **Formal verification (`ferrimock check --against --safe`)** — Bypassing
  `--safe` read-only guarantees so that mutating HTTP methods (`POST`, `PUT`,
  `PATCH`, `DELETE`) or unsafe MCP tool calls reach a live target, or SSRF /
  unexpected host redirection during live checks.
- **Memory safety & panics** — The workspace enforces `#![deny(unsafe_code)]`;
  any unsoundness in dependencies or DoS via untrusted mock/request input is
  in scope.
