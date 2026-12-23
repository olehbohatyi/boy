# boy

[![ci](https://github.com/olehbohatyi/boy/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/olehbohatyi/boy/actions/workflows/ci.yml)
[![release](https://img.shields.io/github/v/release/olehbohatyi/boy)](https://github.com/olehbohatyi/boy/releases/latest)
[![rust](https://img.shields.io/badge/rust-1.100.0-orange?logo=rust)](rust-toolchain.toml)
[![platform](https://img.shields.io/badge/platform-macOS%20Intel-lightgrey?logo=apple)](#install)
[![license](https://img.shields.io/badge/license-MIT-blue)](LICENSE)

A small personal package manager for macOS (for now), written in Rust. It installs
prebuilt programs, command line tools and desktop apps alike, straight from where
their authors publish them.

I make it for myself. Where it goes from here, we'll see.

## The idea

A program is a short TOML file, not a script. The file says where the version comes
from, where the download is and what is inside; boy does the rest:

```toml
[main]
name = "boy"
info = "Package manager for prebuilt binaries"
repo = "olehbohatyi/boy"
bins = ["boy"]
sums = "SHA256SUMS"

[plat]
macos-amd64 = { file = "boy-{version}-x86_64-apple-darwin.tar.gz", path = "boy" }
```

This one is boy itself: it installs and updates itself from its own definition, like any
other program (`boy u boy`).

boy does not care where a program lives. The parts fit together like building blocks:

- **Version:** a GitHub release, or any page, with a `jq` query to pick the version out.
- **Download:** a GitHub release, or any link built from the version.
- **Format:** `.tar.gz`, `.tar.xz`, `.zip`, `.dmg` or a bare binary.
- **Check:** a checksum when there is one, the developer's signature for apps.

There is no code for any particular program: ripgrep, neovim, zed, zoxide or
starship, they all go through the same installer. The definitions are in [defs/](defs).

## Install

```sh
curl -fsSL https://github.com/olehbohatyi/boy/raw/main/install.sh | sh
```

For now boy is built for Intel Macs only.

## Use

```
boy i <name>[@version]  insert
boy r <name>            remove
boy l                   listed
boy s [query]           search
boy u [name]            update
```

## Status

Early development. The details are in [docs/prd.md](docs/prd.md).

## License

[MIT](LICENSE)
