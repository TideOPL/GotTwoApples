# Security Policy

## Scope

Security reports are relevant for any component in this repository, including:
- The `dxgi.dll` proxy and in-game trainer (`menyoo-dx12`, `proxy/`)
- The co-op UDP server (`gottwoapples-server`) and wire-protocol parser (`gottwoapples-coop-proto`)
- Plugin loading (`menyoo-plugin-sdk`) and installer scripts

In particular, remote crashes, denial-of-service packets, memory safety issues, or unintended code execution via the co-op network protocol are high-priority security issues.

## Reporting a Vulnerability

**Please do not open a public GitHub issue for security vulnerabilities.**

Report vulnerabilities privately through **GitHub Security Advisories** (**Security → Advisories → Report a vulnerability** on this repository).

Please include:
- A clear description of the issue and its impact
- Steps to reproduce (or a minimal proof-of-concept packet / input)
- The GotTwoApples version or commit you tested
- Any suggested fix or mitigation, if you have one

We will acknowledge receipt as soon as possible, coordinate a fix, and credit reporters who wish to be credited once a fix is ready.
