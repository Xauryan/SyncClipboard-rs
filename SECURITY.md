# Security Policy

## Supported Versions

| Version | Supported |
| --- | :---: |
| `1.x` (`main`) | ✅ |

## Reporting a Vulnerability

Please **do not** report security vulnerabilities through public GitHub issues.

Instead, use [GitHub Private Vulnerability Reporting](https://github.com/Xauryan/SyncClipboard-rs/security/advisories/new) on this repository with:
- A clear description of the issue and affected component (`sc-server`, `sc-core`, `sc-protocol`, `sc-worker`, platform shell, or E2EE vault).
- Reproduction steps or a minimal proof of concept.
- Potential impact and any suggested remediation.

## Security Architecture Summary

- **Transport**: All client-server traffic requires **TLS 1.3** with explicit `SPKI SHA-256` pinning distributed out-of-band in the one-time pairing URI (no silent TOFU). Non-loopback servers reject plaintext operation and browser `Origin` headers.
- **E2EE Spaces**: Physically separated from plain spaces (`space_mode = 1`). Uses Ed25519 signed `SRK Epoch` transitions, RFC 9180 HPKE per-device key wrapping, per-item random `DEK`, 64 KiB `XChaCha20-Poly1305 STREAM` attachments, sealed client databases (`e2ee_<space>.db`), `ZeroizeOnDrop`, and Linux `PR_SET_DUMPABLE=0`.
- **Untrusted Input Isolation**: Strict bounds on `minicbor` frames/nesting, `zstd` 32x expansion ratio, image pre-decode pixel dimensions, 10 GiB / 100k-entry `TreeManifest` DAG expansion, `ammonia` HTML sanitization (stripping scripts and external `src`/`\\smb` NTLM vectors), external symlink rejection, and local IPC peer UID / Owner SID verification.
- **Out-of-Scope Boundaries**: Plaintext copied into the OS clipboard or explicitly exported to user files is outside SyncClipboard-rs's encrypted storage boundary.
