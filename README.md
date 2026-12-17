# plopp (CLI)

The `plopp` command line tool: new, validate, dev, add, ls, open, hosts. Talks to the running app over its control socket.

Part of [Plopp](https://plopp.app), the free Mac app for the HTML apps your AI agent builds. Plopp is free. This repo has the source of its tools, so that you can read and check it:

- **`plopp`** (`src/`): the command line tool.
- **`plopp-kit`** (`kit/`): the Rust library that the app and the tool share: the bundle and its manifest, the import rules, `plopp.files`, the storage, the server of one app, and the SDK that Plopp puts into each page (`kit/js/`).
- **The manifest schema** (`schema/manifest.v1.json`, also at `https://plopp.app/schema/manifest.v1.json`).

Docs: [plopp.app/docs](https://plopp.app/docs/). The agent skill: [PloppHQ/skills](https://github.com/PloppHQ/skills). Downloads of the app, bugs and ideas: [PloppHQ/plopp](https://github.com/PloppHQ/plopp).

## Install

On a Mac (Apple silicon or Intel), one of:

```sh
curl -fsSL https://plopp.app/install | sh      # to ~/.local/bin; no administrator password
brew install plopphq/tap/plopp
```

The Plopp app also has it inside: `/Applications/Plopp.app/Contents/MacOS/plopp`.

`install.sh` (served at `plopp.app/install`) checks the SHA-256 of the download. Options: `sh -s -- --dir <folder>` or `PLOPP_INSTALL_DIR=<folder>` for another folder, `PLOPP_VERSION=<x.y.z>` for a given version. When the folder is not on `PATH`, it prints the line to add. Check: `plopp --version`.

## Commands

| Command | What it does |
| --- | --- |
| `plopp new <name> [--template todo\|notes\|blank]` | Makes `<name>.plppx` in the current folder. The default template is `blank`. |
| `plopp validate <bundle>` | Checks structure, `plopp.json`, size, links and SDK use. Exit 1 when the bundle is not valid. |
| `plopp dev <bundle>` | Serves the bundle with a working SDK for tests in a browser. Storage is in a temp folder, removed at the end. Stop it with Ctrl-C. |
| `plopp add <bundle\|zip\|html\|folder> [--replace\|--keep-both]` | Adds an app to Plopp. When Plopp has the app, `--replace` replaces it, also in the same version (its data is kept). When Plopp has the app in another version, `--keep-both` adds the new copy under a new id. Without a flag, and with `--keep-both`, the same version gives `unchanged`: nothing is copied. |
| `plopp ls` | Lists the apps in Plopp on this Mac (not the apps of other hosts). |
| `plopp open <app>` | Opens an app in Plopp, by id or by name. |
| `plopp hosts` | Lists This Mac and the other hosts Plopp knows: name, address, status. This Mac's status is its sharing state, and its address is the one other Macs use while sharing is on. Another host's status is `connected`, `checking` or `not connected: <reason>`. Exit 0 also when a host is not connected. |

`new`, `validate` and `dev` do not need Plopp.

`add`, `ls`, `open` and `hosts` talk to Plopp. When Plopp does not run, the CLI starts it and waits up to 10 s for its control socket. Then it runs the command.

## The agent loop

1. `plopp new <name>`
2. Build the app in the new bundle.
3. `plopp validate <bundle>`
4. `plopp dev <bundle>` and test the page in a browser.
5. `plopp add <bundle>`

## `--json`

Add `--json` to any command. The CLI then prints one JSON line on stdout (snake_case keys). Without it, the CLI prints text. Usage errors (exit 2) are printed by the argument parser as text on stderr, also with `--json`.

Success:

| Command | JSON |
| --- | --- |
| `ls` | `{"apps":[…],"problems":[…]}` |
| `add` | `{"status","id"}` |
| `open` | `{"id","name"}` |
| `hosts` | `{"hosts":[…]}`: This Mac first, `{"name","this_mac":true,"connected":true,"sharing":{"state","address"?,"message"?}}`; then each other host, `{"id","name","this_mac":false,"address","connected","connection":{"state","reason"?}}` |
| `new` | `{"path","id","name"}` |
| `dev` | `{"url","id","name","data_folder"}`, one line, when the server is ready |
| `validate` | `{"ok","app":{"id","name","version"}\|null,"errors":[{"code","file","message"}],"warnings":[…]}` |

`ls`, `add`, `open` and `hosts` print the `result` of the control socket unchanged.

`add` returns one of these `status` values: `added`, `unchanged`, `replaced`, `kept_both`, `in_library`.

`hosts`: `sharing.state` is `off`, `on` (with `address`), `no_address` (sharing is on for Tailscale, but this Mac has no Tailscale address now) or `failed` (with `message`). `connection.state` is `checking` (not asked yet since Plopp started), `connected` or `not_connected` with `reason`: `not_reachable`, `wrong_token`, `not_plopp`, `other_version`. Plopp asks each host every 30 s. The access tokens are never in the output.

Failure, on stdout, with the exit code:

```json
{"error":{"code":"…","message":"…","details":{}}}
```

`details` is not always there. Without `--json`, the CLI writes `plopp: <message>` to stderr.

Codes the CLI sets itself: `not_running`, `no_answer`, `bad_answer`, `bad_path`, `io`, `exists` (`new`), `bad_bundle` (`dev`). Other codes come from Plopp.

`validate` with `ok` set to `false` exits with 1. It prints its report, not an `error` object.

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | Success. This includes the `add` statuses `unchanged` and `in_library`. |
| 1 | The command failed. |
| 2 | Wrong usage. |
| 3 | Plopp is not running and could not be started, or did not answer within 10 s. |

## Environment

- `PLOPP_SUPPORT`: Plopp's support folder, as the app reads it. The CLI looks for `control.sock` in it. Default: `~/Library/Application Support/app.plopp.Plopp`.
- `PLOPP_LIBRARY`: the library folder, as the app reads it. The CLI does not use it. It passes it on to a Plopp that it starts.
- `PLOPP_START`: how the CLI starts Plopp.
  - Not set: `open -g -b app.plopp.Plopp`. Plopp stays in the background. The CLI passes `PLOPP_SUPPORT` and `PLOPP_LIBRARY` on, when they are set and not empty.
  - Set and empty: the CLI does not start Plopp. It exits with 3 at once.
  - Set and not empty: the value is a shell command, run with `/bin/sh -c`. It does not have to return: a program that keeps running is fine, and the CLI leaves it running. Its output goes to null. The CLI waits up to 10 s for the socket; a starter that exits with a status other than 0 is a failure.

## Build from source

You need macOS 14 or later, Xcode's command line tools and Rust (`rust-toolchain.toml` names the version). Node.js only for the tests of the SDK.

```sh
cargo build --release --locked      # target/release/plopp
```

The checks:

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
node --test kit/js/shim.test.mjs
```

The tests do not need Plopp: `tests/stand_in/` answers in its place on the control socket. The Plopp app has tests that run this tool against the real app.

See [CONTRIBUTING.md](CONTRIBUTING.md): this repo takes issues, not code changes.

## Releasing (maintainers)

The app and this repo have one version: the app is built with `plopp-kit` at the tag `v<version>`, and has this tool inside (`Plopp.app/Contents/MacOS/plopp`). So the tag here comes first, then the app's release. A release of the tool is built on the maintainer's Mac, not in CI (the Developer ID key stays there).

1. Set `version` in `Cargo.toml` (`[workspace.package]`), run `cargo check` (updates `Cargo.lock`) and the checks, commit, and tag locally: `git tag v<version>`.
2. `scripts/release.sh --notary plopp-notary` → `tmp/release/<version>/`: `plopp-<version>-macos-universal.tar.gz` (`plopp`, `LICENSE`), `SHA256SUMS`, `plopp.rb`. The script refuses a working tree with changes, and with `--notary` a `HEAD` without the tag `v<version>`. It builds both architectures with the folders of the Mac replaced in the paths of the source files (`--remap-path-prefix`; panic messages hold these paths), joins them with `lipo`, stops if the binary still holds a path of the builder, signs with the Developer ID, hardened runtime and a secure timestamp (identifier `app.plopp.cli`), checks the signature, the architectures and `plopp --version`, and sends a zip to Apple's notary service. A bare binary cannot be stapled: Gatekeeper gets the ticket online. When the wait of `notarytool` loses the network after the upload, the script asks `notarytool info <id>` until the status is final (at most 30 minutes). Without `--notary` nothing leaves the Mac (a test build).
3. Publish: first the tag `v<version>` must be on GitHub, on a commit of the public `main` with the same files. Do not push the local tag: it can name a commit of another history, and a push publishes all of it. Then run the commands that the script prints (they stop when the tag is not on GitHub). The release must be "latest": `install.sh` reads `releases/latest/download/SHA256SUMS`. Then `plopp.rb` goes to `Formula/plopp.rb` in [PloppHQ/homebrew-tap](https://github.com/PloppHQ/homebrew-tap).

Tests (local, no Apple):

```sh
scripts/release-test.sh --keep tmp/rel   # dirty tree refused; no path of the builder; universal, signed, hardened runtime, checksum, formula
scripts/install-test.sh tmp/rel          # install.sh with /bin/sh and /bin/dash against a local server
scripts/formula-test.sh tmp/rel          # brew style, brew audit --strict, brew install, brew test (local tap, removed after)
```

`--identity -` signs ad hoc (no Developer ID needed). `dist/homebrew-tap/Formula/plopp.rb` is the template of the formula.

## License

The Plopp licence ([LICENSE](LICENSE)), the same as the app's: free to use for private and commercial work, and to give unchanged copies to others free of charge. You may not change it or sell it.
