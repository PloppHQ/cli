#!/usr/bin/env bash
# Tests scripts/release.sh without Apple (no notarization): a working tree with changes is refused; a build
# gives the tarball and SHA256SUMS, the binary in it is universal, signed with hardened runtime and prints
# its version, the checksum is right, and no path of the builder is in the binary (release.sh stops on one).
#
#   scripts/release-test.sh [--identity <name>] [--keep <folder>]
#     --identity   as release.sh (default its Developer ID; "-" ad hoc)
#     --keep       copy the release folder there (the install and formula tests use it)
set -euo pipefail
cd "$(dirname "$0")/.."

identity="Developer ID Application: Andreas Zeitler (44S2FAD7EU)" keep=""
while [ $# -gt 0 ]; do
  case "$1" in
    --identity) identity="$2"; shift 2 ;;
    --keep) keep="$2"; shift 2 ;;
    *) echo "release-test: unknown option $1" >&2; exit 2 ;;
  esac
done

fail() { echo "release-test: FAIL: $*" >&2; exit 1; }
ok() { echo "release-test: ok: $*"; }

version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
name="plopp-$version-macos-universal.tar.gz"
mkdir -p tmp
work=$(mktemp -d "$PWD/tmp/release-test.XXXXXX")
trap 'rm -rf "$work"' EXIT

# 1. A working tree with changes: refused before anything is built.
git clone -q . "$work/repo"
mkdir -p "$work/repo/scripts" && cp scripts/release.sh "$work/repo/scripts/release.sh"
touch "$work/repo/untracked"
if msg=$("$work/repo/scripts/release.sh" --out "$work/refused" 2>&1); then fail "a dirty tree was not refused"; fi
[[ "$msg" == *"the working tree has changes"* ]] || fail "dirty tree: wrong message: $msg"
[ ! -e "$work/refused" ] || fail "dirty tree: an output folder was made"
ok "a working tree with changes is refused"

# 1b. --notary without the tag v<version> on HEAD: refused before anything is built or sent.
rm "$work/repo/untracked" && git -C "$work/repo" add scripts/release.sh && git -C "$work/repo" -c user.name=t -c user.email=t@t commit -q --allow-empty -m t
if msg=$("$work/repo/scripts/release.sh" --notary none --out "$work/refused" 2>&1); then fail "--notary without a tag was not refused"; fi
[[ "$msg" == *"needs the tag v$version on HEAD"* ]] || fail "no tag: wrong message: $msg"
[ ! -e "$work/refused" ] || fail "no tag: an output folder was made"
ok "--notary without the tag v$version on HEAD is refused"

# 1c. --notary with --allow-dirty: refused (a published build comes from a clean tree).
if msg=$("$work/repo/scripts/release.sh" --notary none --allow-dirty --out "$work/refused" 2>&1); then fail "--notary --allow-dirty was not refused"; fi
[[ "$msg" == *"--allow-dirty"* ]] || fail "--notary --allow-dirty: wrong message: $msg"
ok "--notary with --allow-dirty is refused"

# 1d. --out on a folder with files outside tmp/: refused, the folder is kept.
mkdir -p "$work/keep" && touch "$work/keep/file"
if msg=$("$work/repo/scripts/release.sh" --out "$work/keep" 2>&1); then fail "a full --out outside tmp/ was not refused"; fi
[[ "$msg" == *"is not empty"* ]] || fail "--out: wrong message: $msg"
[ -f "$work/keep/file" ] || fail "--out: the folder was removed"
ok "a full --out folder outside tmp/ is refused and kept"

# 1e. A binary that holds a path of the builder: refused. A stand-in for cargo "builds" a small program with the
# home folder in it, the way a panic message holds the path of its source file.
mkdir "$work/fake"
cat > "$work/fake/cargo" <<'EOF'
#!/bin/sh
for a in arm64:aarch64 x86_64:x86_64; do
  dir="$CARGO_TARGET_DIR/${a#*:}-apple-darwin/release"
  mkdir -p "$dir"
  printf '#include <stdio.h>\nint main(void) { puts("%s/crate/src/lib.rs"); return 0; }\n' "$LEAK" |
    /usr/bin/clang -arch "${a%%:*}" -x c -o "$dir/plopp" - || exit 1
done
EOF
chmod +x "$work/fake/cargo"
for leak in "$HOME" /Users/someone; do
  if msg=$(PATH="$work/fake:$PATH" LEAK="$leak" CARGO_TARGET_DIR="$work/fake/target" "$work/repo/scripts/release.sh" --identity - --out "$work/refused" 2>&1); then
    fail "a binary with $leak was not refused"
  fi
  [[ "$msg" == *"the binary holds a path of the builder"* ]] || fail "path in the binary: wrong message: $msg"
  [ ! -e "$work/refused/$name" ] || fail "path in the binary: a tarball was made"
done
ok "a binary with a path of the builder is refused"

# 1f. Notarization whose wait lost the network after the upload (NSURLErrorDomain -1001, as in an app release run of
# 2026-12-17): release.sh asks `notarytool info <id>` until the status is final. A stand-in cargo builds a small program
# that prints the version; a stand-in xcrun answers only notarytool. HEAD has the tag, as --notary needs.
git -C "$work/repo" tag "v$version"
cat > "$work/fake/xcrun" <<'EOF'
#!/bin/bash
[ "$1" = notarytool ] || exec /usr/bin/xcrun "$@"
echo "$2 $3" >> "$NOTARY_DIR/calls"
case "$2" in
  submit) printf 'Submission ID received\n  id: 1111\nWaiting for processing to complete.\nError: The request timed out.\n'; exit 69 ;;
  info)
    n=$(wc -l < "$NOTARY_DIR/calls")
    if [ "$n" -lt 3 ]; then echo '  status: In Progress'; else echo "  status: $NOTARY_FINAL"; fi ;;
  log) echo 'the log of Apple' ;;
esac
EOF
cat > "$work/fake/cargo" <<EOF
#!/bin/sh
for a in arm64:aarch64 x86_64:x86_64; do
  dir="\$CARGO_TARGET_DIR/\${a#*:}-apple-darwin/release"
  mkdir -p "\$dir"
  printf '#include <stdio.h>\nint main(void) { puts("plopp $version"); return 0; }\n' | /usr/bin/clang -arch "\${a%%:*}" -x c -o "\$dir/plopp" - || exit 1
done
EOF
chmod +x "$work/fake/xcrun" "$work/fake/cargo"
notarized() { # $1: the final status; prints the output of release.sh, returns its status
  rm -rf "$work/notary" "$work/nrel" && mkdir "$work/notary"
  PATH="$work/fake:$PATH" CARGO_TARGET_DIR="$work/fake/target" NOTARY_DIR="$work/notary" NOTARY_FINAL="$1" \
    PLOPP_NOTARY_SLEEP=0 "$work/repo/scripts/release.sh" --identity - --notary test-profile --out "$work/nrel" 2>&1
}
msg=$(notarized Accepted) || fail "a lost wait, then Accepted: the release stopped: $msg"
[ "$(grep -c '^info 1111$' "$work/notary/calls")" = 2 ] || fail "a lost wait: notarytool info was not asked twice: $(cat "$work/notary/calls")"
[ -f "$work/nrel/$name" ] || fail "a lost wait, then Accepted: no tarball"
ok "a wait that lost the network: release.sh asks notarytool info until Accepted"
if msg=$(notarized Invalid); then fail "a lost wait, then Invalid: the release did not stop"; fi
[[ "$msg" == *"notarization was not accepted"* && "$msg" == *"the log of Apple"* ]] || fail "Invalid: wrong message: $msg"
[ ! -e "$work/nrel/$name" ] || fail "Invalid: a tarball was made"
ok "a wait that lost the network, then Invalid: Apple's log, and no tarball"
git -C "$work/repo" tag -d "v$version" >/dev/null

# 2. A build (--allow-dirty: this test also runs before its commit).
scripts/release.sh --identity "$identity" --out "$work/rel" --allow-dirty
rel="$work/rel"

files=$(cd "$rel" && find . -type f | sed 's|^\./||' | sort | tr '\n' ' ')
[ "$files" = "SHA256SUMS $name plopp.rb " ] || fail "files in the release folder: $files"
ok "release folder: $files"

(cd "$rel" && shasum -a 256 -c SHA256SUMS >/dev/null) || fail "SHA256SUMS does not match"
[ "$(wc -l < "$rel/SHA256SUMS" | tr -d ' ')" = 1 ] || fail "SHA256SUMS has not one line"
sum=$(cut -d' ' -f1 "$rel/SHA256SUMS")
[ "$(shasum -a 256 "$rel/$name" | cut -d' ' -f1)" = "$sum" ] || fail "the checksum is not the tarball's"
ok "checksum $sum"

listing=$(tar -tzf "$rel/$name" | sort | tr '\n' ' ')
[ "$listing" = "LICENSE plopp " ] || fail "tarball holds: $listing"
mkdir "$work/x" && tar -xzf "$rel/$name" -C "$work/x"
bin="$work/x/plopp"
ok "tarball holds $listing"

archs=$(lipo -archs "$bin")
[ "$archs" = "x86_64 arm64" ] || fail "architectures: $archs"
ok "architectures: $archs"

codesign --verify --strict "$bin" || fail "the signature is not valid"
sig=$(codesign -dv "$bin" 2>&1)
[[ "$sig" =~ flags=0x[0-9a-f]+\([a-z,-]*runtime ]] || fail "no hardened runtime: $sig"
[[ "$sig" == *"Identifier=app.plopp.cli"* ]] || fail "identifier: $sig"
if [ "$identity" != "-" ]; then
  auth=$(codesign -dvv "$bin" 2>&1)
  [[ "$auth" == *"Authority=$identity"* ]] || fail "not signed by $identity: $auth"
  [[ "$auth" == *"Timestamp="* ]] || fail "no secure timestamp: $auth"
fi
ok "signed (${identity}), hardened runtime, identifier app.plopp.cli"

# No home path, also not of another user; no cargo home (the crates' sources: the panic messages name them).
for p in /Users/ "$HOME/" "${CARGO_HOME:-$HOME/.cargo}/" .cargo/registry "$(pwd -P)/"; do
  n=$(LC_ALL=C strings -a "$bin" | LC_ALL=C grep -cF -- "$p" || true)
  [ "$n" = 0 ] || fail "the binary holds $p in $n strings"
done
ok "no path of the builder in the binary"

[ "$("$bin" --version)" = "plopp $version" ] || fail "--version: $("$bin" --version)"
ok "plopp --version: plopp $version"

grep -q "^  url \"https://github.com/PloppHQ/cli/releases/download/v$version/$name\"$" "$rel/plopp.rb" || fail "plopp.rb: url"
grep -q "^  sha256 \"$sum\"$" "$rel/plopp.rb" || fail "plopp.rb: sha256"
ok "plopp.rb: url and sha256 of this release"

if [ -n "$keep" ]; then rm -rf "$keep" && mkdir -p "$(dirname "$keep")" && cp -R "$rel" "$keep"; ok "kept in $keep"; fi
echo "release-test: all passed"
