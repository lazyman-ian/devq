# Working on devq

- Start from current `origin/main` on a topic branch. Send every update through a pull request, including docs, workflows and release preparation. Never push to `main` or bypass its rules.
- Follow [CONTRIBUTING.md](CONTRIBUTING.md) for checks and [the release procedure](docs/releasing.md) for tags. Keep local configuration, logs and machine-specific adapters out of Git.
- For scheduling changes, preserve foreground ownership, signal forwarding, exit codes, lock lifetimes and queue compatibility. Use isolated fixtures. Test the competing and interrupted cases.
- For the website, edit the original Markdown or `site/` sources. Register new routes in `site/pages.mjs`, preserve the README guide markers, and review the paired Chinese sources. Follow the production and browser checks in CONTRIBUTING.md. After deployment, verify the published revision.
- Pin external Actions to full commit SHAs. Coordinate changes to required job names with the main ruleset so every PR can report the required checks.

<!-- agent-discipline-v1 -->
## Verification

Run `./scripts/check.sh` on macOS for the Rust gate. Preserve the command's exit status when capturing logs. Check the staged diff and committed paths against the intended edits. Report observed results separately from skipped or blocked checks.

Before squash merging, verify the PR title, current head and main target, and resolve review threads. The GitHub ruleset requires both macOS jobs, both CodeQL jobs, dependency review and the documentation build. CodeQL results must also meet the ruleset thresholds. Wait for `PR review / P0-P1` on the latest head. Fix blocking findings and push for re-review. If only `cleanup` failed on an unchanged PR and base, retry failed jobs on the latest review run to avoid another model call. Retry an incomplete model review from main. Check the advisory summary and resolve discussions with replies. No separate Codex bot request or approval is required. After merge, confirm the commit on main and inspect any affected deployment.
<!-- end-agent-discipline -->
