#!/usr/bin/env bash
# Builds a release of the plopp CLI on this Mac: one universal binary (Apple silicon and Intel),
# signed with hardened runtime and a secure timestamp, optionally notarized; the tarball
# plopp-<version>-macos-universal.tar.gz (plopp, LICENSE), SHA256SUMS and the Homebrew formula plopp.rb. Nothing is published: the last
# lines print the commands that publish.
#
#   scripts/release.sh [options]
#     --identity <name>    codesign identity; default "Developer ID Application: Andreas Zeitler (44S2FAD7EU)";
#                          "-" signs ad hoc (local tests only)
#     --notary <profile>   notarytool keychain profile (xcrun notarytool store-credentials); sends a zip of
#                          the binary to Apple; needs the tag v<version> on HEAD. Without it nothing
#                          leaves this Mac.
#     --out <folder>       default tmp/release/<version>
#     --allow-dirty        build from a working tree with changes (tests only)
#
# A bare binary cannot be stapled: Gatekeeper gets the ticket online at the first start of a quarantined copy.
# Docs: https://developer.apple.com/documentation/apple-silicon/building-a-universal-macos-binary,
# https://developer.apple.com/documentation/security/customizing-the-notarization-workflow,
# https://developer.apple.com/forums/thread/669188,
# https://doc.rust-lang.org/rustc/remap-source-paths.html,
# https://doc.rust-lang.org/cargo/reference/config.html#buildrustflags
set -euo pipefail
cd "$(dirname "$0")/.."

identity="Developer ID Application: Andreas Zeitler (44S2FAD7EU)"
notary="" out="" dirty=0
while [ $# -gt 0 ]; do
  case "$1" in
    --identity) identity="$2"; shift 2 ;;
    --notary) notary="$2"; shift 2 ;;
    --out) out="$2"; shift 2 ;;
    --allow-dirty) dirty=1; shift ;;
    *) echo "release: unknown option $1" >&2; exit 2 ;;
  esac
done

fail() { echo "release: $*" >&2; exit 1; }

[ -n "$notary" ] && [ "$dirty" -eq 1 ] && fail "--notary and --allow-dirty together: a release is built from a clean tree"
if [ "$dirty" -eq 0 ] && [ -n "$(git status --porcelain)" ]; then fail "the working tree has changes; commit them first"; fi
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "no MAJOR.MINOR.PATCH version in Cargo.toml: $version"
if [ -n "$notary" ]; then
  tagged=$(git rev-parse -q --verify "v$version^{commit}" || true)
  [ "$tagged" = "$(git rev-parse HEAD)" ] || fail "a release needs the tag v$version on HEAD (git tag v$version)"
fi
out=${out:-"tmp/release/$version"}
# The folder is emptied below: outside tmp/ only when it is empty or new.
if [ -d "$out" ] && [ -n "$(ls -A "$out")" ] && [[ "$(cd "$out" && pwd -P)/" != "$(pwd -P)/tmp/"* ]]; then
  fail "--out $out is not empty and not under tmp/; choose a new folder"
fi
name="plopp-$version-macos-universal.tar.gz"
# (Outputs are read into variables first: `grep -q` in a pipe ends early, and pipefail then fails the pipe.)
targets=$(rustup target list --installed)
for t in aarch64-apple-darwin x86_64-apple-darwin; do
  [[ "$targets" == *"$t"* ]] || fail "rustup target add $t"
done

echo "release: plopp $version, signed by \"$identity\"${notary:+, notarized with profile $notary}"
rm -rf "$out" && mkdir -p "$out" tmp
stage=$(mktemp -d "$PWD/tmp/release-stage.XXXXXX")
trap 'rm -rf "$stage"' EXIT

# 1. Both architectures, then one universal binary. Panic messages hold the paths of the source files: the folders
# of this Mac are replaced, because the binary is public. rustc uses the last match, so the longer paths come last.
# (Cargo's own option for this, trim-paths, is not stable in the pinned toolchain.) The encoded variable takes
# paths with spaces, and wins over RUSTFLAGS and the rustflags of a cargo config.
repo=$(pwd -P) cargo_home=${CARGO_HOME:-$HOME/.cargo}
sep=$'\x1f'
export CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$HOME=/home${sep}--remap-path-prefix=$cargo_home=/cargo${sep}--remap-path-prefix=$repo=/plopp-cli"
cargo build --release --locked --target aarch64-apple-darwin --target x86_64-apple-darwin
td="${CARGO_TARGET_DIR:-target}"
lipo -create -output "$stage/plopp" "$td/aarch64-apple-darwin/release/plopp" "$td/x86_64-apple-darwin/release/plopp"
archs=$(lipo -archs "$stage/plopp")
[ "$archs" = "x86_64 arm64" ] || fail "the binary is not universal ($archs)"
for p in /Users/ "$HOME/" "$cargo_home/" "$repo/"; do
  if LC_ALL=C grep -aqF -- "$p" "$stage/plopp"; then fail "the binary holds a path of the builder: $p"; fi
done

# 2. The signature: hardened runtime (notarization needs it), a secure timestamp (not for ad hoc).
ts=--timestamp
[ "$identity" = "-" ] && ts=--timestamp=none
codesign --force --options runtime "$ts" --identifier app.plopp.cli --sign "$identity" "$stage/plopp"
codesign --verify --strict "$stage/plopp" || fail "the signature is not valid"
sig=$(codesign -dv "$stage/plopp" 2>&1)
[[ "$sig" =~ flags=0x[0-9a-f]+\([a-z,-]*runtime ]] || fail "no hardened runtime"
[ "$("$stage/plopp" --version)" = "plopp $version" ] || fail "the binary does not say plopp $version"

# 3. Notarization (only with --notary): Apple takes a zip; the ticket is not stapled (a Mach-O cannot hold one).
if [ -n "$notary" ]; then
  ditto -c -k --keepParent "$stage/plopp" "$stage/plopp-notarize.zip"
  log="$out/notary.log"
  xcrun notarytool submit "$stage/plopp-notarize.zip" --keychain-profile "$notary" --wait --timeout 30m | tee "$log" || true
  # When the upload worked but the wait lost the network, the log has the id and no final status. Then ask
  # `notarytool info <id>` (one short request each time) until the status is final: at most PLOPP_NOTARY_TRIES times
  # (default 60), PLOPP_NOTARY_SLEEP seconds apart (default 30).
  laststatus() { awk '$1 == "status:" {s = $0} END {sub(/^ *status: */, "", s); print s}' "$log"; }
  id=$(awk '$1 == "id:" {print $2; exit}' "$log")
  status=$(laststatus) tries=0
  while [ -n "$id" ] && { [ -z "$status" ] || [ "$status" = "In Progress" ]; }; do
    [ "$tries" -lt "${PLOPP_NOTARY_TRIES:-60}" ] || fail "no final notarization status after $tries checks (submission $id; see $log)"
    [ "$tries" -eq 0 ] || sleep "${PLOPP_NOTARY_SLEEP:-30}"
    tries=$((tries + 1))
    xcrun notarytool info "$id" --keychain-profile "$notary" 2>&1 | tee -a "$log" || true
    status=$(laststatus)
  done
  if [ "$status" != Accepted ]; then
    [ -z "$id" ] || xcrun notarytool log "$id" --keychain-profile "$notary" >&2 || true # Apple's reasons
    fail "notarization was not accepted (see above and $log)"
  fi
fi

# 4. The tarball (no AppleDouble files) and its checksum.
cp LICENSE "$stage/LICENSE"
COPYFILE_DISABLE=1 tar -czf "$out/$name" -C "$stage" plopp LICENSE
(cd "$out" && shasum -a 256 "$name" > SHA256SUMS)
sum=$(cut -d' ' -f1 "$out/SHA256SUMS")

# 5. The Homebrew formula for the tap (PloppHQ/homebrew-tap): this release's url and sha256.
sed -e "s|^  url \".*\"$|  url \"https://github.com/PloppHQ/cli/releases/download/v$version/$name\"|" \
    -e "s|^  sha256 \".*\"$|  sha256 \"$sum\"|" dist/homebrew-tap/Formula/plopp.rb > "$out/plopp.rb"

echo "release: done: $out"
ls -l "$out"
if [ -n "$notary" ] && [ "$identity" != "-" ]; then
  # No "git push" of the tag here: the local tag can name a commit of another history, and a push would publish
  # all of it. --verify-tag makes gh stop unless the tag is already on GitHub.
  echo "release: to publish:"
  # A 0.x version is a public preview. It is still the latest release (install.sh reads releases/latest), never a prerelease.
  title="plopp $version"
  [[ "$version" != 0.* ]] || title="$title (preview)"
  echo "  /opt/homebrew/bin/gh release create v$version --repo PloppHQ/cli --verify-tag --latest --title '$title' --notes '$title' $out/$name $out/SHA256SUMS"
  echo "  then copy $out/plopp.rb to Formula/plopp.rb in PloppHQ/homebrew-tap, commit and push"
else
  echo "release: a test build (not notarized or signed ad hoc): do not publish"
fi
