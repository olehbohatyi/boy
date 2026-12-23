# boy

A small personal package manager for macOS, written in Rust. It installs prebuilt
programs, command line tools and desktop apps alike, straight from where their
authors publish them.

I make it for myself. Where it goes from here, we'll see.

## The idea

A program is a short TOML file, not a script. The file says where the version comes
from, where the download is and what is inside; boy does the rest:

```toml
[main]
name = "ripgrep"
info = "Fast recursive text search (rg)"
repo = "BurntSushi/ripgrep"
tags = "{version}"
bins = ["rg"]
sums = "{file}.sha256"

[plat]
macos-amd64 = { file = "ripgrep-{version}-x86_64-apple-darwin.tar.gz", path = "ripgrep-{version}-x86_64-apple-darwin/rg" }
```

boy does not care where a program lives. The parts fit together like building blocks:

- **Version:** a GitHub release, or any page, with a `jq` query to pick the version out.
- **Download:** a GitHub release, or any link built from the version.
- **Format:** `.tar.gz`, `.tar.xz`, `.zip`, `.dmg` or a bare binary.
- **Check:** a checksum when there is one, the developer's signature for apps.

There is no code for any particular program: ripgrep, the JDK, Python and VS Code all
go through the same installer. The definitions are in [defs/](defs).

## Install

```sh
curl -fsSL https://github.com/olehbohatyi/boy/raw/main/install.sh | sh
```

Everything lives in one folder, `~/.boy`; only desktop apps go to `/Applications`.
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
