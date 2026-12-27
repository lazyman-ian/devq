# Release procedure

1. Update the package version in Cargo.toml and Cargo.lock. Add release notes
   under a `## X.Y.Z` heading in the changelog. Use absolute links for
   GitHub release notes. Merge the tested change into main.
2. Confirm the release commit is on the remote main branch. Create an
   annotated tag such as `v2.0.0` at the reviewed commit. Push the tag.
3. The release workflow checks the version and ancestry, runs the CI suite on
   both Mac architectures, verifies the archives and publishes GitHub build
   provenance with the SHA-256 checksums. The publish job does not rebuild code.
4. Check the [Homebrew Tap](https://github.com/lazyman-ian/homebrew-goku).
   Its own workflow verifies published archives before updating the formula.
   Run the Tap workflow manually to pick up a release ahead of its schedule.
   Confirm both installation tests pass and the published formula pins the
   release version and the two digests in `SHA256SUMS`.
5. For a breaking release, include the migration steps in the release notes.
   See the [1.x upgrade guide](upgrading.md) for the 2.0 transition.

The release includes the production executable and the optional Jest helper.
Never distribute the binary built with the `fixtures` feature.

## Verify a download

Download the archive and SHA256SUMS from the same release. From their directory
run these commands, replacing the filename with the one you downloaded.

```sh
file=devq-2.0.0-aarch64-apple-darwin.tar.gz
awk -v name="$file" '$2 == name' SHA256SUMS | shasum -a 256 -c -
gh attestation verify "$file" --repo lazyman-ian/devq \
  --signer-workflow lazyman-ian/devq/.github/workflows/release.yml \
  --source-ref refs/tags/v2.0.0
```

GitHub provenance identifies the build workflow. It does not establish Apple
Developer ID signing or notarization.
