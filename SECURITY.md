# Security policy

## Reporting a vulnerability

[Open a private vulnerability report](https://github.com/lazyman-ian/devq/security/advisories/new)
for suspected security issues in devq, its release artifacts, or its installation
instructions. Keep sensitive details out of public issues and pull requests.

Include the affected version or commit, installation method, macOS version,
expected behavior, and observed impact. If possible, provide a small example
using synthetic files and commands. Omit credentials, private repositories,
full environment dumps, and raw agent payloads.

## Scope

Use the latest release or the current `main` branch when checking whether an
issue is still present. Reports about older versions are also useful when
you cannot test a newer build.

devq schedules local commands with the permissions of the invoking user.
It provides no sandbox. Only run commands you trust and keep your normal
tool permissions and approval rules in place. A hook that makes no scheduling
decision gives no assurance that a command is safe.
