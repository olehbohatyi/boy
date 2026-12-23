# boy

A small personal package manager for macOS (for now), written in Rust. It installs
prebuilt programs, command line tools and desktop apps alike, straight from where
their authors publish them.

I make it for myself. Where it goes from here, we'll see.

## The idea

A program is a short TOML file, not a script. The file says where the version comes
from, where the download is and what is inside; boy does the rest:

```toml
[main]
name = "claude"
info = "Claude Code, an agentic coding tool"
bins = ["claude"]
site = "https://downloads.claude.ai/claude-code-releases/{version}/{part}/claude"
sums = { site = "https://downloads.claude.ai/claude-code-releases/{version}/manifest.json", pick = '.platforms[$part].checksum' }

[vers]
site = "https://downloads.claude.ai/claude-code-releases/stable"

[plat]
macos-amd64 = { part = "darwin-x64", file = "claude", path = "claude" }
```

(Shortened; the whole file is [defs/claude.toml](defs/claude.toml).)

boy does not care where a program lives. The parts fit together like building blocks:

- **Version:** a GitHub release, or any page, with a `jq` query to pick the version out.
- **Download:** a GitHub release, or any link built from the version.
- **Format:** `.tar.gz`, `.tar.xz`, `.zip`, `.dmg` or a bare binary.
- **Check:** a checksum when there is one, the developer's signature for apps.

There is no code for any particular program: Claude Code, the JDK, Python and VS Code
all go through the same installer. The definitions are in [defs/](defs).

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
