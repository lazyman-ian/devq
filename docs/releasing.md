# Release procedure

1. Update the package version in Cargo.toml and Cargo.lock. Add release notes
   under a `## X.Y.Z` heading in the changelog. Use absolute links for
   GitHub release notes. Submit a release PR and merge it into main after
   required checks pass. Never push a release commit directly to main.
2. Confirm the release commit is on the remote main branch. Create a
   new annotated tag such as `v2.6.0` at the merged commit. Push only the tag.
   Version tags cannot be moved or removed. Fix mistakes in a new version.
3. The release workflow checks the version and ancestry, runs the CI suite on
   both Mac architectures, verifies the archives and publishes GitHub build
   provenance with the SHA-256 checksums. The publish job uses the release
   environment, restricted to version tags. Upload all assets before publishing.
   Published assets are immutable for releases made after enforcement began.
4. Check the [Homebrew Tap](https://github.com/lazyman-ian/homebrew-goku).
   Its workflow checks every six hours and verifies published archives before updating the formula.
   Run the Tap workflow manually to pick up a release ahead of its schedule.
   Confirm both installation tests pass and the published formula pins the
   release version and the two digests in `SHA256SUMS`.
5. For a breaking release, include the migration steps in the release notes.
   See the [1.x upgrade guide](upgrading.md) for the 2.0 transition.

The release includes the production executable and the optional Jest helper.
Never distribute the binary built with the `fixtures` feature.

## Release performance

Before publishing, the workflow measures the candidate and published stable
ancestors together on Apple Silicon and Intel, each on its own runner. It
checks against the previous release and the fixed v2.6.0 commit to catch
gradual slowdowns. An unpublished tag cannot become the next baseline.

Only a confirmed severe regression on either architecture blocks publication
on performance grounds. Both passes and the pooled result must exceed or
equal the relative and absolute limits. For example, CLI median latency must
rise by at least 25% **and** 1 ms. Smaller regressions, inconsistent passes
and noisy same-binary controls produce warnings. Improvements are shown in
the report. Missing or invalid measurements for the candidate or either
baseline are workflow errors. Fix the cause and rerun the check. Rerun all
jobs if another version has been published since the first attempt.

Expand the comparisons on each [release](https://github.com/lazyman-ian/devq/releases)
or download the Markdown and raw JSON per architecture. See the Actions summary and
30-day artifacts even when a regression blocks publication. To rehearse
without publishing, run [Release performance](https://github.com/lazyman-ian/devq/actions/workflows/performance.yml)
on a candidate branch. The benchmarks use isolated queues and synthetic
inputs. They measure CLI and scheduling costs, not real build throughput.

## Verify a download

Download the archive and SHA256SUMS from the same release. From their directory
run these commands, replacing the filename with the one you downloaded.

```sh
file=devq-2.6.0-aarch64-apple-darwin.tar.gz
awk -v name="$file" '$2 == name' SHA256SUMS | shasum -a 256 -c -
gh attestation verify "$file" --repo lazyman-ian/devq \
  --signer-workflow lazyman-ian/devq/.github/workflows/release.yml \
  --source-ref refs/tags/v2.6.0
```

GitHub provenance identifies the build workflow. It does not establish Apple
Developer ID signing or notarization.
