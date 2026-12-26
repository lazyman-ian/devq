#!/bin/bash
# Package only the native production executable and its documented resources.
set -euo pipefail
cd "$(dirname "$0")/.."
binary="${CARGO_TARGET_DIR:-target}/release/devq"
version="$(awk -F '"' '/^version = / {print $2; exit}' Cargo.toml)"
[[ "$("$binary" --version)" == "devq $version" ]]
target="$(rustc -vV | awk '/^host: / {print $2}')"
case "$target" in
  aarch64-apple-darwin) arch=arm64 ;;
  x86_64-apple-darwin) arch=x86_64 ;;
  *) echo "Unsupported target $target" >&2; exit 1 ;;
esac
[[ "$(lipo -archs "$binary")" == "$arch" ]]
name="devq-$version-$target"
mkdir -p dist
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/$name"
install -m 755 "$binary" "$tmp/$name/devq"
install -m 644 assets/dev_limit_jest.cjs README.md LICENSE "$tmp/$name/"
cp -R examples docs "$tmp/$name/"
export COPYFILE_DISABLE=1
tar --exclude='.DS_Store' -czf "dist/$name.tar.gz" -C "$tmp" "$name"
mkdir "$tmp/verify" "$tmp/home"
tar -xzf "dist/$name.tar.gz" -C "$tmp/verify"
cli="$tmp/verify/$name/devq"
HOME="$tmp/home" "$cli" status --json >/dev/null
HOME="$tmp/home" "$cli" plugins --json
test -f "$tmp/verify/$name/dev_limit_jest.cjs"
shasum -a 256 "dist/$name.tar.gz"
