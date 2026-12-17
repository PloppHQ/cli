# Homebrew tap for Plopp

```sh
brew install plopphq/tap/plopp
```

Installs the `plopp` command line tool (a prebuilt universal binary). The Plopp app updates itself; it has no cask.

For each release, `scripts/release.sh` in [PloppHQ/cli](https://github.com/PloppHQ/cli) writes `plopp.rb` with the new `url` and `sha256`; it is copied to `Formula/plopp.rb` here ([Homebrew taps](https://docs.brew.sh/How-to-Create-and-Maintain-a-Tap)).
