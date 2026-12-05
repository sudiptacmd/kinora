# Security policy

Kinora parses untrusted media files and network data, so we take security reports seriously.

## Supported versions

Security fixes are released for the latest stable version.

## Reporting a vulnerability

Please **do not open a public issue** for security problems. Report privately through GitHub:
[Report a vulnerability](https://github.com/sudiptacmd/kinora/security/advisories/new)
(Security tab, "Report a vulnerability").

Include the Kinora version, your operating system, and, if possible, a minimal file or steps that reproduce
the problem. We aim to acknowledge reports within 7 days and to ship a fix or mitigation within 90 days,
crediting reporters who want to be named.

## Scope

In scope: memory-safety or logic bugs in Kinora code, sandbox escapes from the decoder worker, bugs in
Watch Together's connection or authorization handling, and unsafe handling of subtitle or playlist files.
Vulnerabilities in FFmpeg itself should also be reported upstream (<https://ffmpeg.org/security.html>);
tell us so we can update the bundled libraries.

## Hardening notes

- Network playback and incoming Watch Together streams use separate decoder workers
  (`kinora --decoderd` and `kinora --decoderd-rt`). Local playback decodes in-process to support
  hardware acceleration. Set `KINORA_SANDBOX_LOCAL=1` to use the isolated software decoder for
  local files. `KINORA_NO_SANDBOX=1` is a debugging option for standalone network playback,
  previews and incoming cameras.
- Dependencies are checked in CI with `cargo deny` (RustSec advisories, licenses, sources).
