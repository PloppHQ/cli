#!/usr/bin/env bash
# Tests install.sh against a local file server with a release folder of scripts/release.sh, laid out as
# GitHub serves releases (latest/download/<file>, download/v<version>/<file>). Runs with /bin/sh and /bin/dash.
#
#   scripts/install-test.sh <release folder>     (e.g. scripts/release-test.sh --keep tmp/rel; then tmp/rel)
set -euo pipefail
cd "$(dirname "$0")/.."
[ $# -eq 1 ] && [ -f "$1/SHA256SUMS" ] || { echo "usage: scripts/install-test.sh <release folder>" >&2; exit 2; }
rel=$(cd "$1" && pwd)
inst="$PWD/install.sh"

fail() { echo "install-test: FAIL: $*" >&2; exit 1; }
ok() { echo "install-test: ok: $*"; }

line=$(cat "$rel/SHA256SUMS")
name=${line##* }
version=${name#plopp-}; version=${version%-macos-universal.tar.gz}
port=47821

mkdir -p tmp
work=$(mktemp -d "$PWD/tmp/install-test.XXXXXX")
server=""
cleanup() { if [ -n "$server" ]; then kill "$server" 2>/dev/null; wait "$server" 2>/dev/null || true; fi; rm -rf "$work"; }
trap cleanup EXIT

# The served tree: a good release, and one with a wrong checksum.
for d in good/latest/download "good/download/v$version" bad/latest/download broken/latest/download; do mkdir -p "$work/www/$d"; done
cp "$rel/$name" "$rel/SHA256SUMS" "$work/www/good/latest/download/"
cp "$rel/$name" "$rel/SHA256SUMS" "$work/www/good/download/v$version/"
cp "$rel/$name" "$work/www/bad/latest/download/"
echo "0000000000000000000000000000000000000000000000000000000000000000  $name" > "$work/www/bad/latest/download/SHA256SUMS"
# A release whose plopp does not start (as a build for a newer macOS would), with a right checksum.
mkdir -p "$work/broken" && printf '#!/bin/sh\nexit 1\n' > "$work/broken/plopp" && chmod +x "$work/broken/plopp"
COPYFILE_DISABLE=1 tar -czf "$work/www/broken/latest/download/$name" -C "$work/broken" plopp
(cd "$work/www/broken/latest/download" && shasum -a 256 "$name" > SHA256SUMS)
python3 -m http.server "$port" --bind 127.0.0.1 --directory "$work/www" >"$work/server.log" 2>&1 &
server=$!
for _ in $(seq 50); do curl -fs "http://127.0.0.1:$port/good/latest/download/SHA256SUMS" >/dev/null && break; sleep 0.1; done
base="http://127.0.0.1:$port/good"

# A fake uname that says Linux, for the "macOS only" case.
mkdir -p "$work/linux"
printf '#!/bin/sh\necho Linux\n' > "$work/linux/uname" && chmod +x "$work/linux/uname"

# A stub curl that records its arguments and fails, for the default (HTTPS) case without PLOPP_BASE_URL.
mkdir -p "$work/stub"
printf '#!/bin/sh\nprintf "%%s\\n" "$@" > "%s/curl.args"\nexit 22\n' "$work" > "$work/stub/curl" && chmod +x "$work/stub/curl"

grep -q sudo install.sh && fail "install.sh mentions sudo"
ok "install.sh does not use sudo"

for shell in /bin/sh /bin/dash; do
  h="$work/home-${shell##*/}"
  mkdir -p "$h"
  run() { env -i HOME="$h" PATH="${P:-/usr/bin:/bin:/usr/sbin:/sbin}" PLOPP_BASE_URL="$base" ${V:+PLOPP_VERSION=$V} "$shell" -s -- "$@" < "$inst"; }

  # 1. Latest, default folder, as `curl … | sh`: the PATH help is printed.
  out=$(run 2>&1) || fail "$shell latest: $out"
  [ "$("$h/.local/bin/plopp" --version)" = "plopp $version" ] || fail "$shell: not installed to ~/.local/bin"
  [ "$(stat -f %Lp "$h/.local/bin/plopp")" = 755 ] || fail "$shell: mode is not 755"
  [[ "$out" == *"Installed plopp $version to $h/.local/bin/plopp"* ]] || fail "$shell: message: $out"
  [[ "$out" == *"is not on your PATH"* && "$out" == *"export PATH=\"$h/.local/bin:\$PATH\""* ]] || fail "$shell: no PATH help: $out"
  ok "$shell: latest to ~/.local/bin, mode 755, PATH help"

  # 2. Again, with the folder on PATH: replaced, no PATH help.
  out=$(P="$h/.local/bin:/usr/bin:/bin" run 2>&1) || fail "$shell again: $out"
  [[ "$out" != *"is not on your PATH"* ]] || fail "$shell: PATH help although the folder is on PATH"
  ok "$shell: second run replaces it; no PATH help when on PATH"

  # 3. A given version and folder (--dir); a folder that does not exist yet is made.
  out=$(V="$version" run --dir "$h/tools/bin" 2>&1) || fail "$shell --dir: $out"
  [ "$("$h/tools/bin/plopp" --version)" = "plopp $version" ] || fail "$shell: not installed to --dir"
  out=$(env -i HOME="$h" PATH=/usr/bin:/bin PLOPP_BASE_URL="$base" PLOPP_INSTALL_DIR="$h/env/bin" "$shell" -s < "$inst" 2>&1) || fail "$shell PLOPP_INSTALL_DIR: $out"
  [ -x "$h/env/bin/plopp" ] || fail "$shell: not installed to PLOPP_INSTALL_DIR"
  ok "$shell: PLOPP_VERSION with --dir, and PLOPP_INSTALL_DIR"

  # 4. A version that does not exist: fails, nothing installed.
  if out=$(V=9.9.9 run --dir "$h/none" 2>&1); then fail "$shell: a missing version installed"; fi
  [ ! -e "$h/none/plopp" ] || fail "$shell: missing version left a file"
  ok "$shell: a missing version fails ($(echo "$out" | tail -1))"

  # 5. A wrong checksum: fails, nothing installed.
  if out=$(env -i HOME="$h" PATH=/usr/bin:/bin PLOPP_BASE_URL="http://127.0.0.1:$port/bad" "$shell" -s -- --dir "$h/bad" < "$inst" 2>&1); then fail "$shell: a wrong checksum installed"; fi
  [[ "$out" == *"checksum"* ]] || fail "$shell: wrong checksum message: $out"
  [ ! -e "$h/bad/plopp" ] || fail "$shell: wrong checksum left a file"
  ok "$shell: a wrong checksum is refused"

  # 6. Not macOS: refused before any download.
  if out=$(P="$work/linux:/usr/bin:/bin" run --dir "$h/linux" 2>&1); then fail "$shell: installed on Linux"; fi
  [[ "$out" == *"macOS"* ]] || fail "$shell: Linux message: $out"
  [ ! -e "$h/linux" ] || fail "$shell: Linux made the folder"
  ok "$shell: not macOS is refused"

  # 7. A folder that cannot be written: fails with a hint, no sudo.
  mkdir -p "$h/ro" && chmod 555 "$h/ro"
  if out=$(run --dir "$h/ro" 2>&1); then fail "$shell: wrote into a read-only folder"; fi
  chmod 755 "$h/ro"
  [[ "$out" == *"--dir"* ]] || fail "$shell: read-only message: $out"
  ok "$shell: a folder that cannot be written is refused"

  # 8. A plopp that does not start: the installed one stays, no temp file is left.
  if out=$(env -i HOME="$h" PATH=/usr/bin:/bin PLOPP_BASE_URL="http://127.0.0.1:$port/broken" "$shell" -s < "$inst" 2>&1); then fail "$shell: a plopp that does not start was installed"; fi
  [[ "$out" == *"does not start"* ]] || fail "$shell: broken message: $out"
  [ "$("$h/.local/bin/plopp" --version)" = "plopp $version" ] || fail "$shell: the broken plopp replaced the good one"
  [ -z "$(find "$h/.local/bin" -name '.plopp.new.*')" ] || fail "$shell: a temp file was left"
  ok "$shell: a plopp that does not start does not replace the installed one"

  # 9. A relative folder with a trailing slash: installed and named as an absolute path.
  out=$(cd "$h" && run --dir rel/bin/ 2>&1) || fail "$shell relative --dir: $out"
  [[ "$out" == *"Installed plopp $version to $h/rel/bin/plopp"* ]] || fail "$shell: relative --dir message: $out"
  [[ "$out" == *"export PATH=\"$h/rel/bin:\$PATH\""* ]] || fail "$shell: relative --dir PATH help: $out"
  ok "$shell: a relative --dir becomes an absolute path"

  # 10. The default: only HTTPS, also after redirects, from the latest GitHub release.
  rm -f "$work/curl.args"
  if env -i HOME="$h" PATH="$work/stub:/usr/bin:/bin" "$shell" -s -- --dir "$h/https" < "$inst" >/dev/null 2>&1; then fail "$shell: the stub curl did not fail"; fi
  args=$(tr '\n' ' ' < "$work/curl.args")
  [[ "$args" == *"--proto =https --proto-redir =https --tlsv1.2 "* ]] || fail "$shell: default curl options: $args"
  [[ "$args" == *" https://github.com/PloppHQ/cli/releases/latest/download/SHA256SUMS "* ]] || fail "$shell: default URL: $args"
  ok "$shell: by default only HTTPS from github.com/PloppHQ/cli/releases/latest"

  # 11. Unknown option: usage error.
  if run --nope >/dev/null 2>&1; then fail "$shell: unknown option accepted"; fi
  ok "$shell: unknown option refused"
done

shellcheck -s sh install.sh || fail "shellcheck"
ok "shellcheck -s sh install.sh"
echo "install-test: all passed"
