# Security Policy

## Reporting a vulnerability

**Please report privately. Do not open a public issue for a security bug.**

The fastest route is GitHub's private advisory form:

> **Security** → **Report a vulnerability** on
> [github.com/kuldeepyadav001/Orion](https://github.com/kuldeepyadav001/Orion)

If that is unavailable to you, email **kuldeepyadav@orion.ai** with the subject
line `SECURITY: <short summary>` and the same detail. Email is not end-to-end
encrypted, so please do not attach anything you would mind an intermediary
reading, and say so if you need a channel that is.

Please do not open a public issue, pull request or discussion for a suspected
vulnerability. A public report gives an attacker a head start and forces a
premature disclosure.

### What to include

The more of this you can give, the faster it can be reproduced and fixed:

- Orion's version, and the platform (Windows, Linux, macOS) and architecture.
- What the bug does, and what an attacker gains from it.
- The exact steps to reproduce it, ideally from a clean profile.
- Any log output, screenshots or a screen recording.
- Whether the issue is already public anywhere.

A proof of concept is helpful but not required. A clear description of the
cause is just as valuable.

### What to expect

- An acknowledgement within **7 days**.
- An assessment within **14 days**, including a severity rating and a plan.
- A fix, or a mitigation and a date, for anything rated High or Critical.
- Credit in the release notes, unless you would rather not be named.

Orion is pre-release and has no users to protect yet, so there is no
published SLA yet. The aim is to be useful rather than to meet a clock.

### What is in scope

- The two-domain capability boundary: anything that lets content Orion
  **read** — a document, an email body, a web page — cause a tool to run.
- Anything that lets Orion modify its own permissions, allowlist, config,
  or read credentials, keys, `.env` files, Git hooks or shell rc files.
- Sandbox escapes, path-containment bypasses, or a symlink resolution order
  that lets a write land outside the intended directory.
- Egress from the agent's tool path to anything other than `127.0.0.1`.
- The action opt-in: any way to make Orion act on the machine without the
  user having enabled actions.
- Insecure parsing of a file a user imports — PDF, DOCX, XLSX, archives.
- The sidecar boundary: a way to reach the `llama-server` token, port, or
  filesystem paths from the webview.

### What is out of scope

- **A compromised host.** If malware is already running as your user, Orion
  offers nothing.
- **Malicious model weights** you supply yourself.
- **Your own instructions.** If you tell Orion to delete something and
  confirm it, it will.
- **Physical access** to an unlocked machine.
- Findings from automated scanners with no demonstrated impact.
- Denial of service by a deliberately enormous file you feed Orion yourself,
  unless it costs materially less effort than it should.

Report a DoS anyway if it is cheap to trigger, if it escapes the documented
limits, or if it affects a machine that did not ask for it.

## Supported versions

Orion is pre-release. Only the current `main` branch is supported, and there
is no stable release yet. Fixes land on `main`; there are no backports.

## The security model

The full threat model — the two domains, the capability tiers, the
implementation rules and what Orion explicitly does not protect against —
is in [`docs/SECURITY.md`](docs/SECURITY.md). It is worth reading before
reporting, because a large part of the design is about where the boundary
sits rather than about filtering inputs.
