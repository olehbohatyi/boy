# boy

[![ci](https://github.com/olehbohatyi/boy/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/olehbohatyi/boy/actions/workflows/ci.yml)
[![release](https://img.shields.io/github/v/release/olehbohatyi/boy)](https://github.com/olehbohatyi/boy/releases/latest)
[![rust](https://img.shields.io/badge/rust-1.101.0-orange?logo=rust)](rust-toolchain.toml)
[![platform](https://img.shields.io/badge/platform-macOS%20Intel-lightgrey?logo=apple)](#install)
[![license](https://img.shields.io/badge/license-MIT-blue)](LICENSE)

A small package manager for macOS. Every program is a short TOML file, `boy` does the rest.

```
$ boy i ripgrep just jq@1.7.1
insert ripgrep 16.0.0
insert just 1.60.0
insert jq 1.7.1 (keep)
tell about updates? [y/N] y

$ boy l
jq       1.7.1   keep, tell
just     1.60.0
ripgrep  16.0.0

$ boy u jq
looking for updates
jq 1.7.1 -> 1.8.2
it is kept, update? [y/N] y
update jq 1.7.1 -> 1.8.2
it updates as usual

old versions remain
jq 1.7.1  now 1.8.2
clear old versions? [y/N]
```

The capital letter is what Enter means, and in `boy` that is always no: nothing changes until you type `y`.

It installs prebuilt programs, command line tools and desktop apps alike, straight from where their authors publish them. Nothing is compiled, and it needs no `sudo`, no account and no token.

I made it for myself and use it on a Mac with an Intel processor, so that is the only ready binary for now. More is planned, see [Under development](#under-development).

## Install

```sh
curl -fsSL https://github.com/olehbohatyi/boy/raw/main/install.sh | sh
```

The [script](install.sh) downloads the latest release, checks its SHA-256 and puts everything into `~/.boy`. Then it asks to add one line to your `~/.zshrc` or `~/.bash_profile`:

```sh
source "$HOME/.boy/init.sh"
```

Open a new terminal, and `boy` is there.

For now `boy` installs for one user, into your home folder. An install for the whole system is planned.

## Commands

```
$ boy
stable: boy @ 0.9.3

boy i [name] insert
boy r [name] remove
boy l        listed
boy s [name] search
boy u [name] update

boy i [name]@[vers]
```

| Command | Does |
|---|---|
| `boy i jq` | install the latest version |
| `boy i jq just fd` | install several programs |
| `boy i jq@1.7.1` | install this version, or switch to it, and keep it; an old one that is still there needs no download |
| `boy r jq just` | remove programs, then ask once about their settings and caches |
| `boy l` | show what is installed, and what has lost its files |
| `boy s` | show every program there is |
| `boy s json` | search names, descriptions and commands |
| `boy u` | update everything that is not kept, repair what has lost its files, then offer to remove old versions |
| `boy u jq just` | update only these; for a kept one it asks first, and with yes no longer keeps it |

A kept version stays until you name it and say yes. So `boy i jq@1.7.1` is also the way back when a new version is bad. It asks `tell about updates?`: with yes, `boy u` tells once about each newer version, `retain jq 1.7.1 (1.8.2 is out)`; with no, it stays silent. To change the answer, run the same command again: when it tells already, it asks `mute update notice?`.

### When files are gone

`lock.toml` lists what you installed. If files of a program were deleted, `boy l` marks it `miss`, and `boy u` brings it back:

```
$ boy l
bat      0.27.0  miss
jq       1.8.2
ripgrep  14.1.0  keep, miss

boy u to repair all

$ boy u
looking for updates
repair bat 0.27.0
repair ripgrep 14.1.0 (keep)
```

`boy i bat` repairs only that one. To move to a new Mac, install `boy` there, copy your `lock.toml` into `~/.boy` and run `boy u`. To get rid of a program use `boy r`: an app that you only drag to the Trash comes back with the next `boy u`.

### Several programs at once

`boy i`, `boy r` and `boy u` take as many names as you like, with or without a version. One that fails does not stop the others:

```
$ boy r just nope ripgrep
remove just 1.60.0
failed nope
nope is not inserted
boy l to see others
remove ripgrep 16.0.0
some removes failed
```

## Programs

```
$ boy s json
jq  1.8.2  Command-line JSON processor
yq         Command-line YAML, JSON and XML processor
```

`boy s` alone shows the whole list, and each program is a file in [defs/](defs). Some of them, all open source and downloaded from GitHub:

| For | Programs |
|---|---|
| Terminal | `ripgrep` `fd` `bat` `fzf` `zoxide` `jq` `yq` `just` `hyperfine` `atuin` `yazi` |
| Shell | `nushell` `powershell` `starship` |
| Editors | `neovim` `helix` and `zed`, a desktop app |
| Git | [`git`](https://github.com/olehbohatyi/git-macos) (my own build) `gh` `lazygit` `worktrunk` |
| Python | `python` `uv` `ruff` `ty` |
| Scala | `scala` `scala-cli` `sbt` `scalafmt` `coursier` |
| Coding agents | `codex` `opencode` |
| Video | `yt-dlp` |
| Dotfiles | [`moy`](https://github.com/olehbohatyi/moy), my other tool |

## One file per program

The file says where the version comes from, where the download is and what is inside. This is all of `ripgrep` for an Intel Mac:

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

There is no code for any particular program, and `boy` guesses nothing. The parts fit together like building blocks:

| Part | Can be |
|---|---|
| Version | a GitHub release, or any page with a `jq` query that picks the version out |
| Download | a GitHub release, or any link built from the version |
| Format | `.tar.gz`, `.tar.xz`, `.zip`, `.dmg` or a bare binary |
| Check | a SHA-256 or SHA-1 checksum from the author, else the SHA-256 GitHub shows, and for apps the developer's signature |
| Shell | variables and a startup command, see [Shell setup](#shell-setup) |
| Traces | the settings, caches and logs the program leaves, see [Removing](#removing) |

`boy` is one of these files too, so it updates itself like any other program.

To add a program, put its file into `defs/` in this repository. It needs no new release: the next `boy u` brings it to everyone. To try a file first, copy it to `~/.boy/defs/` and run `boy i`. The next `boy u` replaces that folder. All keys are described in [docs/prd.md](docs/prd.md#62-definition-format).

## The folder

```
~/.boy/
  bins/       the commands, as links
  pkgs/       the programs: pkgs/<name>/<version>/
  defs/       a copy of the registry
  temp/       downloads in progress
  init.sh     setup for your shell
  lock.toml   what is installed
```

Every release is kept whole, so a program finds the files that come with it. The links are relative:

```
~/.boy/bins/rg -> ../pkgs/ripgrep/16.0.0/ripgrep-16.0.0-x86_64-apple-darwin/rg
```

So you can move the whole folder, and it keeps working. Only the `source` line in your shell startup file needs the new path.

To start with another folder, set `BOY_HOME` for the install script:

```sh
curl -fsSL https://github.com/olehbohatyi/boy/raw/main/install.sh | BOY_HOME=~/tools sh
```

## Shell setup

Some programs need more than a command: `starship`, `zoxide` and `fzf` want a line in your `.zshrc`, others want a variable. `boy` writes all of it into one file, `~/.boy/init.sh`:

```sh
eval "$("$boy_home/bins/starship" init "$boy_shell")"
eval "$("$boy_home/bins/zoxide" init "$boy_shell")"
```

Install `starship`, and the next terminal has the new prompt. Remove it, and its line is gone too. It works in zsh and bash, and your own startup file stays as it is.

## Apps

Desktop apps work the same way: `boy i zed` puts `Zed.app` into `/Applications`, and the `zed` command into your terminal.

- **Signature.** `boy` checks the developer's signature of every app before it changes anything. An update must come from the same developer as the app you have.
- **Already installed by hand?** `boy` offers to take the app over, and your settings stay:

  ```
  /Applications/Zed.app 1.33.0
  take over this app? [y/N]
  ```

  An app from Homebrew or the App Store is left alone, and `boy` tells you who owns it.
- **Updated itself?** Fine. `boy u` sees the new version and only corrects its record.
- **Going back.** `boy` keeps the `.dmg` or `.zip` of each version, so `boy i zed@1.32.0` needs no download when you had that version. After an update `boy u` offers to clear the old ones; it asks each time until you say `y`.
- **Running?** Before an update or a removal `boy` asks you to quit the app, and changes nothing until then.
- **Deleted by hand?** `boy i zed` puts it back.

## Removing

A program leaves things in your home: settings, caches, logs. `boy` knows where, for the programs that list it, and asks:

```
$ boy r zed
remove zed 1.33.0

these are left over
~/.config/zed (12 KB)
~/Library/Application Support/Zed (310 MB)
~/Library/Caches/Zed (4 MB)
move them to Trash? [y/N]
```

With `y` they go to the Trash, so a mistake can be undone.

`boy r boy` asks, and then removes only `boy`: your programs stay and work. The install script brings it back into the same folder.

To remove everything, first remove your apps with `boy r`, since they are in `/Applications`. Then delete `~/.boy` and the `source` line.

## When something goes wrong

A program is downloaded, checked and unpacked in `temp/`, and only then put in place. If any step fails, everything is as it was: the old version, its commands and the list of what is installed.

| Problem | What `boy` does |
|---|---|
| wrong checksum or signature | refuses, and the old version stays |
| no connection, or a busy server | tries 4 more times, then names the site |
| one of several programs fails | says which one and why, and goes on with the others |
| another program has that command already | does not install, and says which one |
| macOS has that command too, such as `git` | installs, names the other folder and says to open a new terminal |
| you press Ctrl+C | stops, and takes back what is not finished |
| another `boy` is running | waits until it is done |

## Good to know

- `boy` writes only to `~/.boy`. The exceptions are apps, which go to `/Applications`, and the Trash, after your yes.
- Many authors publish no checksums. Then `boy` takes the one GitHub shows for each file. Old releases, from before the middle of 2025, have none there: `boy` installs and says `checksum is missing`, `inserted unverified`.
- Up to four files come down at once, each with its own bar. A program is inserted as soon as its file is here, so the order may differ from yours. In a script there is no bar and no colour.
- `boy` does not install what a program needs. `sbt` needs Java, and its description says so.
- There is one installed version of a program at a time.
- `boy s` works offline after the first time. It shows the registry as of the last `boy u`.
- With no one to answer, for example in a script, `boy` takes the safe answer: it takes over nothing, and settings and old versions stay.
- It uses no GitHub API, only public links. So there is no rate limit to run into.
- Exit codes: `0` fine, `1` error, `2` unknown command, `130` stopped with Ctrl+C.

## Build

You need [Rust](https://rustup.rs), nothing else. The right version comes by itself, from [rust-toolchain.toml](rust-toolchain.toml).

```sh
cargo build --release
```

The program is `target/release/boy`. To try it without touching your `~/.boy`, give it another folder:

```sh
BOY_HOME=/tmp/boy target/release/boy i jq
```

On Apple Silicon you can build it the same way, but I do not test it there.

## Under development

`boy` is young, and things still change. Planned:

- an install for the whole system, next to the one for a single user
- ready binaries for Linux and for Macs with Apple Silicon
- your own set of programs in one file, installed with one command
- more programs in the registry

And small improvements all the time. How it works in detail, and why, is in [docs/prd.md](docs/prd.md).

## License

[MIT](LICENSE)
