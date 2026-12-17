#!/bin/sh
# Installs the plopp command line tool on a Mac: https://plopp.app
#
#   curl -fsSL https://plopp.app/install | sh
#   curl -fsSL https://plopp.app/install | sh -s -- --dir ~/bin
#
# Options and environment:
#   --dir <folder>, PLOPP_INSTALL_DIR   where plopp goes (default ~/.local/bin; made when missing)
#   PLOPP_VERSION                       a version, for example 1.0.0 (default: the latest release)
#   PLOPP_BASE_URL                      the releases location (default https://github.com/PloppHQ/cli/releases)
#
# It downloads plopp-<version>-macos-universal.tar.gz and SHA256SUMS, checks the SHA-256 and copies
# plopp into the folder. It never asks for an administrator password.
set -eu

die() {
  echo "plopp install: $*" >&2
  exit 1
}

# Downloads $1 to $2. Only HTTPS, also after redirects, unless PLOPP_BASE_URL is set (tests).
fetch() {
  if [ -n "${PLOPP_BASE_URL:-}" ]; then
    curl -fsSL -o "$2" "$1" || die "could not download $1"
  else
    curl -fsSL --proto '=https' --proto-redir '=https' --tlsv1.2 -o "$2" "$1" || die "could not download $1"
  fi
}

main() {
  dir=${PLOPP_INSTALL_DIR:-"$HOME/.local/bin"}
  version=${PLOPP_VERSION:-}
  base=${PLOPP_BASE_URL:-https://github.com/PloppHQ/cli/releases}
  while [ $# -gt 0 ]; do
    case "$1" in
      --dir)
        [ $# -ge 2 ] || die "--dir needs a folder"
        dir=$2
        shift 2
        ;;
      -h | --help)
        echo "Installs plopp. Options: --dir <folder> (default ~/.local/bin)."
        echo "Environment: PLOPP_INSTALL_DIR, PLOPP_VERSION (default: the latest). See https://plopp.app/install"
        exit 0
        ;;
      *) die "unknown option $1 (options: --dir <folder>)" ;;
    esac
  done

  [ "$(uname -s)" = Darwin ] || die "plopp runs on macOS only"
  for tool in curl shasum tar; do
    command -v "$tool" >/dev/null 2>&1 || die "$tool is missing"
  done

  if [ -n "$version" ]; then
    url="$base/download/v$version"
  else
    url="$base/latest/download"
  fi

  tmp=$(mktemp -d "${TMPDIR:-/tmp}/plopp-install.XXXXXX")
  trap 'rm -rf "$tmp"' EXIT
  trap 'exit 1' INT TERM

  # SHA256SUMS names the tarball, so the latest version needs no API call.
  fetch "$url/SHA256SUMS" "$tmp/SHA256SUMS"
  line=$(grep -e '-macos-universal\.tar\.gz$' "$tmp/SHA256SUMS" | head -n 1 || true)
  [ -n "$line" ] || die "no macOS tarball in $url/SHA256SUMS"
  sum=${line%% *}
  name=${line##* }
  name=${name#\*}
  case "$name" in
    */* | *..*) die "unexpected file name in SHA256SUMS: $name" ;;
    plopp-*-macos-universal.tar.gz) ;;
    *) die "unexpected file name in SHA256SUMS: $name" ;;
  esac
  if [ -n "$version" ] && [ "$name" != "plopp-$version-macos-universal.tar.gz" ]; then
    die "SHA256SUMS of $version names $name"
  fi

  fetch "$url/$name" "$tmp/$name"
  got=$(shasum -a 256 "$tmp/$name" | cut -d ' ' -f 1)
  [ "$got" = "$sum" ] || die "the checksum of $name is wrong (expected $sum, got $got); nothing was installed"

  mkdir "$tmp/x"
  tar -xzf "$tmp/$name" -C "$tmp/x" plopp || die "could not unpack $name"
  [ -f "$tmp/x/plopp" ] || die "$name holds no plopp"
  chmod 755 "$tmp/x/plopp"
  # Before anything is replaced: a plopp that does not start on this Mac is not installed.
  installed=$("$tmp/x/plopp" --version 2>/dev/null) || die "the downloaded plopp does not start on this Mac; nothing was installed"

  mkdir -p "$dir" 2>/dev/null || die "could not make $dir; choose a folder of yours with --dir <folder>"
  dir=$(cd "$dir" && pwd) || die "could not open $dir"
  [ -w "$dir" ] || die "$dir cannot be written; choose a folder of yours with --dir <folder>"
  # A copy next to the target, then a rename: a running plopp is not changed under it.
  new="$dir/.plopp.new.$$"
  if ! cp "$tmp/x/plopp" "$new" || ! mv -f "$new" "$dir/plopp"; then
    rm -f "$new"
    die "could not write $dir/plopp"
  fi
  echo "Installed $installed to $dir/plopp"

  case ":$PATH:" in
    *":$dir:"*)
      found=$(command -v plopp || true)
      if [ -n "$found" ] && [ "$found" != "$dir/plopp" ]; then
        echo "Note: $found comes first on your PATH. Remove it, or put $dir before it."
      fi
      ;;
    *)
      echo
      echo "$dir is not on your PATH. To add it (zsh, the macOS default), run:"
      echo "  echo 'export PATH=\"$dir:\$PATH\"' >> ~/.zprofile"
      echo "Then open a new terminal window, or run plopp as $dir/plopp."
      ;;
  esac
}

main "$@"
