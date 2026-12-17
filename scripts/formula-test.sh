#!/usr/bin/env bash
# Tests the Homebrew formula of a release folder (scripts/release.sh writes <out>/plopp.rb): brew style and
# brew audit on it as it will be in PloppHQ/homebrew-tap, brew install from a local copy of the tarball
# and brew test. Uses a local tap plopp-test/local, removed at the end (also plopp, if it installed it).
#
#   scripts/formula-test.sh <release folder>
# Docs: https://docs.brew.sh/Formula-Cookbook, https://docs.brew.sh/How-to-Create-and-Maintain-a-Tap
set -euo pipefail
cd "$(dirname "$0")/.."
[ $# -eq 1 ] && [ -f "$1/plopp.rb" ] || { echo "usage: scripts/formula-test.sh <release folder>" >&2; exit 2; }
rel=$(cd "$1" && pwd)
command -v brew >/dev/null || { echo "formula-test: brew is not installed" >&2; exit 1; }

fail() { echo "formula-test: FAIL: $*" >&2; exit 1; }
ok() { echo "formula-test: ok: $*"; }

export HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_ANALYTICS=1 HOMEBREW_NO_INSTALL_CLEANUP=1 HOMEBREW_NO_ENV_HINTS=1
brew list --formula plopp >/dev/null 2>&1 && fail "a formula plopp is installed already; uninstall it first"
tap=plopp-test/local
taproot="$(brew --repository)/Library/Taps/plopp-test/homebrew-local"
port=47822
mkdir -p tmp
work=$(mktemp -d "$PWD/tmp/formula-test.XXXXXX")
server=""
cleanup() {
  if [ -n "$server" ]; then kill "$server" 2>/dev/null; wait "$server" 2>/dev/null || true; fi
  brew uninstall --formula "$tap/plopp" >/dev/null 2>&1 || true
  brew untrust --formula "$tap/plopp" >/dev/null 2>&1 || true
  brew untap "$tap" >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

brew tap-new --no-git "$tap" >/dev/null
cp "$rel/plopp.rb" "$taproot/Formula/plopp.rb"

# 1. Style of the formula as it will be published.
brew style "$tap/plopp" || fail "brew style"
ok "brew style"

# 2. Install from a local copy of the release, as users will: the fully qualified name, no brew trust
#    (Homebrew 6+ trusts a formula installed by its full name; other commands refuse an untrusted tap).
name=$(sed -n 's|^  url ".*/\(plopp-.*\.tar\.gz\)"$|\1|p' "$rel/plopp.rb")
mkdir -p "$work/www" && cp "$rel/$name" "$work/www/"
python3 -m http.server "$port" --bind 127.0.0.1 --directory "$work/www" >"$work/server.log" 2>&1 &
server=$!
for _ in $(seq 50); do curl -fs -o /dev/null "http://127.0.0.1:$port/$name" && break; sleep 0.1; done
sed -i '' "s|^  url \".*\"$|  url \"http://127.0.0.1:$port/$name\"|" "$taproot/Formula/plopp.rb"

brew install --formula "$tap/plopp" || fail "brew install $tap/plopp"
bin="$(brew --prefix)/bin/plopp"
version=${name#plopp-}; version=${version%-macos-universal.tar.gz}
[ "$("$bin" --version)" = "plopp $version" ] || fail "$bin --version"
mkdir "$work/x" && tar -xzf "$rel/$name" -C "$work/x" plopp
cdhash() { codesign -dvvv "$1" 2>&1 | sed -n 's/^CDHash=//p'; }
[ -n "$(cdhash "$bin")" ] && [ "$(cdhash "$bin")" = "$(cdhash "$work/x/plopp")" ] || fail "brew changed the signature of $bin"
ok "brew install $tap/plopp (no brew trust): $bin says plopp $version, signature intact"
brew test "$tap/plopp" || fail "brew test"
ok "brew test"

# 3. Audit of the published form (the GitHub url).
cp "$rel/plopp.rb" "$taproot/Formula/plopp.rb"
brew audit --strict --formula "$tap/plopp" || fail "brew audit --strict"
ok "brew audit --strict"
echo "formula-test: all passed"
