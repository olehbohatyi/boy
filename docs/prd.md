# boy: Product Requirements Document

Working name until now: gpm. New name: boy (the initials of the author's full name).

## 1. Problem

Installing command-line programs often turns into a fight with dependencies, compilation and documentation. I need a tool that simply installs prebuilt binaries.

## 2. Goal

Build a personal package manager, boy, that is convenient for me and works on everything I own. This is infrastructure built for myself: if a decision is convenient for me, it is the right decision. The project is open source, but the primary user is me.

The user types `boy i jq` and never needs to know where the program comes from or how it is packaged. That knowledge lives in boy's own curated registry.

## 3. Principles

- KISS: simple enough that I never need to open the documentation. Running `boy` with no arguments prints its version, its folder and the five commands.
- boy answers for the whole program: it puts the program on the machine and, when asked, takes it off again, with everything the program wrote on its own (settings, caches, logs). It is not the program's fault that it keeps files elsewhere, and not the user's job to hunt for them: the definition lists them (section 6.6), and boy asks before it removes them.
- Prebuilt binaries only: no compilation on the user's machine, no Xcode, no Command Line Tools.
- Curated, not guessed: every supported program has a hand-written definition that has been tested. No heuristics for picking files.
- One installer, no code per program: a definition says where to download from, which file format it is, how to unpack it, what to run or place, what to link and where it goes. Adding a program is writing a definition, never writing code. Where the version comes from is part of the definition too: a GitHub tag, or a link and a jq query (section 6.2, Version from a site).
- Short commands: a single letter, no dashes and no flags wherever possible.
- Four-letter names: folders, files and definition keys use four-letter names (`bins`, `pkgs`, `defs`, `repo`, `tags`...), so everything looks the same.
- Portable: the whole boy folder can be moved and keeps working.
- One self-contained binary with no runtime and no dependencies beyond the OS itself.
- No accounts, no tokens, no API keys.

## 4. Platforms

| Version | OS | Targets | Testing |
|---|---|---|---|
| v1 | macOS 13+ Intel | `x86_64-apple-darwin` | By hand on my Mac (macOS 13.7, Intel) |
| paused | macOS 13+ Apple Silicon | `aarch64-apple-darwin` | Not built or released for now |
| v1.1 | Linux | `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl` | Docker containers |
| later | Windows | `x86_64-pc-windows-msvc` | To be decided |

boy itself is built with a low `MACOSX_DEPLOYMENT_TARGET` (10.12 for Intel; 11.0 for Apple Silicon when it is built again). Binaries are built in CI and published in GitHub Releases.

## 5. Folder Layout

```
~/.boy/
  bins/       relative symlinks to executables; the only folder added to PATH
  pkgs/       full extracted releases: pkgs/<name>/<version>/; of an app, its release file
  defs/       local cache of the registry: defs/<name>.toml
  temp/       work in progress: downloads, unpacked files, mounted images
  conf.toml   boy settings
  lock.toml   installed packages
  init.sh     shell setup of the installed programs (section 6.4)
```

- Every release is kept whole in `pkgs/<name>/<version>/`, so tools that need files next to the binary (for example a `runtime/` folder) work.
- A command in `bins/` that is not the program's own link is never overwritten: boy warns, leaves it, and does not provide that command.
- `bins/` holds **relative** symlinks, for example `bins/jq -> ../pkgs/jq/1.8.2/jq`. Together with the next rule, this makes the whole folder portable. The one exception is a command inside an app (section 6.5), which is absolute because the app is in `/Applications`.
- Next to the version folders, `pkgs/<name>/home` is a relative symlink into the installed one (section 6.4). `home` is therefore not accepted as a version.
- boy finds its home from the location of its own binary (`<home>/bins/boy`), not from a hard-coded path. `BOY_HOME` can override this.
- The default location on first install is `~/.boy`.
- **One boy at a time:** a command that changes the home (`i`, `r`, `u`, and the first `s`, which fetches the registry) locks the home folder until it ends. Another one prints `another boy is busy` and waits. The system lets go of the lock however boy ends. `boy l` and `boy s` only read and do not wait.
- Under the lock nobody else uses `temp/`, so boy first deletes what a killed boy left there, and unmounts an image it left mounted. A program that was set aside there stays: it may be the only copy.
- `lock.toml` records each package in a table of its own name: `vers`, the version, `keep = true` when boy keeps this version (section 8; without it boy updates the program), `tell = true` when `boy u` tells about newer versions of a kept program, `said`, the last version it told about, the release file it came from, and the symlinks it created. For an app (section 6.5) it also records `kind = "app"` and the full path of the `.app` it copied or took over:

  ```toml
  [jq]
  vers = "1.7.1"
  keep = true
  tell = true
  said = "1.8.2"
  file = "jq-macos-amd64"
  bins = ["jq"]

  [zed]
  vers = "1.33.0"
  file = "Zed-x86_64.dmg"
  bins = ["zed"]
  kind = "app"
  path = "/Applications/Zed.app"
  ```

  boy 0.8.6 and older wrote `[pkgs.<name>]` tables and `pinned` instead of `keep`. boy still reads that form, and the next insert, update or remove writes the file in the form above. A boy older than 0.8.7 does not read the new form: it sees nothing installed. boy 0.8.7 to 0.8.12 wrote `version` instead of `vers`, and `keep = false` too; boy still reads that, but those versions cannot read `vers`. `tell` and `said` are written only when they are there: a program kept by an older boy is quiet.
- The one place outside the boy folder boy ever writes is `/Applications`, and only for `kind = "app"`. Besides that app, boy removes only the traces a definition lists in `[data]` (section 6.6), only when the user says yes, and moves them to `~/.Trash`, which is the other place outside the boy folder it writes to.

## 6. Registry

### 6.1 Where it lives

- The registry is the `defs/` folder in the boy repository, one TOML file per program, named after the program: `defs/jq.toml`.
- boy keeps a local copy in `<home>/defs/`. It refreshes the copy during `boy u`, and during `boy i` when the requested program is not in the local copy.
- Adding a program to the registry is one commit. It does not need a new boy release.
- boy downloads the registry only when it changed. With the archive GitHub gives its `ETag`, a mark of what is in it. boy keeps it in `defs/mark` and sends it the next time; when nothing in the repository changed since, the answer is 304 without a file. `defs/mark` also holds a hash of the definitions, so when one was changed or deleted by hand, the archive comes down again and puts it right.
- Every program in the registry is tested before it is added. That review also guarantees that no two programs provide the same command.
- Once a day CI (`links.yml`) checks that the latest release of every program still has the file and the checksum its definition names, on each platform. It downloads no program and changes nothing: a red run lists what to fix in `defs/`.

### 6.2 Definition format

A definition is a set of tables, and boy reads the whole file into one object of the same shape:

| Table | Required | Meaning |
|---|---|---|
| `[main]` | yes | What the program is and where it comes from. |
| `[init]` | no | What the program needs from the shell; `cli` only (section 6.4). |
| `[data]` | no | Folders and files the program leaves under the user's home (settings, caches, logs); `boy r` can remove them too (section 6.6). |
| `[vers]` | no | Where the version comes from when it is not a GitHub tag: a link and a jq query (see Version from a site below). |
| `[plat]` | yes | The files, one entry per supported platform, at least one. |

[example.toml](example.toml) shows every key on a made-up program; a test reads it.

There are no keys outside a table. All tables and keys have four letters; only the platform names in `[plat]` are longer.

**Unknown keys:** a key boy does not know, a table or a key inside one, is left out with a warning that names the file and the key: `defs/jq.toml: unknown key `main.sum`, ignored (check the spelling, or update boy with `boy u boy`)`. So a boy older than the registry still installs a program whose definition has a newer key, and a typo is still seen. In the registry itself an unknown key is an error: a test reads every file in `defs/` and fails on any, so a typo never reaches the registry. boy 0.8.7 and older reject unknown keys with `bad definition`.

Keys of `[main]`:

| Key | Required | Meaning |
|---|---|---|
| `name` | yes | Program name, used in `boy i <name>`. Matches the file name. |
| `info` | yes | One-line description of up to 50 characters, shown and searched by `boy s`. |
| `kind` | no | What the program is: `cli` (default), a command-line program linked in `bins/`, or `app`, a macOS desktop app copied to `/Applications` (section 6.5). |
| `repo` | yes, unless `[vers]` | The GitHub repository the version comes from, for example `jqlang/jq`. With `[vers]` it is not used. |
| `tags` | no | Release tag pattern. Default `v{version}`. Only for a version from GitHub. |
| `bins` | yes for `cli`, optional for `app` | Commands the program provides. Each gets a symlink in `bins/`. An entry is either a name or a pair, and both can be mixed (see below). |
| `sums` | no | Name of the checksum file, for example `SHA256SUMS`. May contain `{version}` and `{file}`, the release file name of the current platform. Or a table `{ json, pick }` or `{ text, pick }` for a checksum read out of a page (see Checksums below). Without it boy takes the SHA-256 that GitHub shows for the file, if the file comes from there. |
| `site` | no | The full download link as a template, for a program whose files are not in its GitHub release (see Links below). Required with `[vers]`. |
| `plst` | no | For `app`: the `Info.plist` field that holds the version in the same form as boy's (section 6.5). Default `CFBundleShortVersionString`. |

Keys of an entry in `[plat]`:

| Key | Required | Meaning |
|---|---|---|
| `file` | yes | The real name of the release file. Its ending says how to unpack it, and `sums` is searched for it. May contain `{version}`. |
| `path` | yes | The executable inside the archive (or the name to save a bare binary as); for `app` the name of the `.app` inside the file. A name in `bins` is found next to it; the pairs of an app are inside it. May contain `{version}`. |
| `part` | no | The piece of the link that names the platform, for a `site` with `{part}`. Plain text. |

`{version}` is the version without the tag's prefix, or the version that `[vers]` gives. The platforms in v1 are `macos-amd64` (Intel) and `macos-arm64` (Apple Silicon). If the current platform has no entry, boy says the program is not for this Mac and stops.

Example: a bare binary with a tag prefix and a checksum file.

```toml
[main]
name = "jq"
info = "Command-line JSON processor"
repo = "jqlang/jq"
tags = "jq-{version}"
bins = ["jq"]
sums = "sha256sum.txt"

[plat]
macos-amd64 = { file = "jq-macos-amd64", path = "jq" }
macos-arm64 = { file = "jq-macos-arm64", path = "jq" }
```

Example: an archive with the binary in a subfolder and no checksum file.

```toml
[main]
name = "hyperfine"
info = "Command-line benchmarking tool"
repo = "sharkdp/hyperfine"
bins = ["hyperfine"]

[plat]
macos-amd64 = { file = "hyperfine-v{version}-x86_64-apple-darwin.tar.gz", path = "hyperfine-v{version}-x86_64-apple-darwin/hyperfine" }
macos-arm64 = { file = "hyperfine-v{version}-aarch64-apple-darwin.tar.gz", path = "hyperfine-v{version}-aarch64-apple-darwin/hyperfine" }
```

**Commands.** `bins` is the one place a definition names commands, for a command-line program and an app alike. An entry is one of two forms:

- **A name**, `"jq"`: the file has the command's name and is found in the same folder as `path`. This is the usual case, and it is `cli` only, since an app has no such folder.
- **A pair**, `{ name = "file" }`: the command `name` points to `file`, a path inside the package, for a file whose name or folder differs from the command. For a `cli` program the path is inside the version folder, as `path` is; for an app it is inside the `.app`. It may contain `{version}`, as `path` may.

```toml
bins = ["rg"]                                  # a name
bins = ["tool", { tool-x = "libexec/x" }]      # a name and a pair, mixed
bins = [{ zed = "Contents/MacOS/cli" }]        # an app: pairs only
```

A command name is plain (letters, digits, `-`, `_`, `.`) and appears once. A path in a pair stays inside the package: no `/` at the start, no `..`, and a link in it may not lead out. An app may have no commands at all.

boy 0.8.4 and older know only names in `bins`, and `link` instead of pairs for an app: they report `bad definition` for a definition with a pair until `boy u boy` has run.

**Links.** Without `[vers]` the version comes from the GitHub tags of `repo` (section 7). Where the file comes from depends on `site`:

- **Without `site`**, from the GitHub release: `https://github.com/<repo>/releases/download/<tag>/<file>`. This is the usual case.
- **With `site`**, from that link. `site` is always the whole link; boy fills in the placeholders and adds nothing.

A placeholder has the name of what it stands for:

| Placeholder | Filled with |
|---|---|
| `{version}` | the version, from GitHub or from `[vers]` |
| `{part}` | `part` of the current platform |
| `{file}` | `file` of the current platform, with its `{version}` filled in |
| a part of `form` | that part of the version (see Version from a site below), such as `{build}` |

```toml
site = "https://get.helm.sh/{file}"                                               # helm
site = "https://repo1.maven.org/maven2/com/lihaoyi/mill-dist/{version}/{file}"    # mill
site = "https://update.code.visualstudio.com/{version}/{part}/stable"             # VS Code
```

Example: an app whose link does not have the file name in it.

```toml
[main]
name = "vscode"
info = "Code editor"
repo = "microsoft/vscode"
tags = "{version}"
kind = "app"
bins = [{ code = "Contents/Resources/app/bin/code" }]
site = "https://update.code.visualstudio.com/{version}/{part}/stable"

[plat]
macos-amd64 = { part = "darwin-x64-dmg", file = "VSCode-darwin-x64.dmg", path = "Visual Studio Code.app" }
macos-arm64 = { part = "darwin-arm64-dmg", file = "VSCode-darwin-arm64.dmg", path = "Visual Studio Code.app" }
```

A `site` that breaks one of these rules makes the definition bad:

- It starts with `https://` and has no other placeholders.
- The version is in the link, in one of three ways, any one is enough: `{version}` in `site`; every part of `form` in `site`; or `{file}` in `site` with `{version}` in every `file`. With the third, `site` may use some parts of `form` and leave others out, as Python's has `{build}` but not `{python}`. A link to "the latest file" could give another version than the one boy records.
- `{part}` in `site` and `part` in the platforms go together: every platform has it, or none.
- With `sums`, `site` contains `{file}`: the checksum file has the same link, with its own name in place of `{file}`.

A program fits only if its version source is up to date and gives the version used in the link: its GitHub tags, or the page that `[vers]` reads. Both are checked in review. Warp's releases on GitHub, for one, are months behind its site, so Warp takes its version from its site with `[vers]`.

**Version from a site.** A program whose version is not a GitHub tag says where it is in `[vers]`. boy reads a page and runs a jq query on it; no source has code for one program.

| Key of `[vers]` | Required | Meaning |
|---|---|---|
| `json` or `text` | yes, one of them | The link to read, `https://` only, without placeholders. The key says what the page is: JSON or plain text. |
| `pick` | yes with `json` | A jq query that gives the version. A `text` page without it is the version as a whole. |
| `form` | no | The parts of the version, with names, for a link that needs a part and not the whole version, for example `{python}+{build}`. |

- **The page:** with `json` the query gets the page as JSON, and a page that is not JSON is an error. With `text` it gets the page as one string, as `jq -Rs` does, whatever is in it. A query can be tried in a terminal before it goes into a definition: `curl -sL <link> | jq '<pick>'`, with `-Rs` for a text page.
- **The query** is jq, run by boy itself with jaq (a jq in Rust); the few differences from jq do not matter for picking a version. It must give exactly one value, a string or a number; a number is taken as written (Sublime Text's `4215`). No value, more than one, or another type is an error: `` no version of `sublime` (check `[vers]`): reading https://www.sublimetext.com/updates/4/stable_update_check: `.latest_version` gave no value ``. Spaces and line ends around the value are dropped, and the result must be a valid version, since it becomes part of a link and a folder name.
- **The version** is what the query gives, and nothing else turns it around: there is no `tags` with `[vers]`. A query that has to change the site's form into the version does it with jq (`ltrimstr`, `split`, `capture`...).
- **Parts:** `form` cuts the version into named parts, and each part can be used in `site`, `file`, `path` and `sums` as a placeholder. The text between parts must be in the version; an earlier part takes as much as it can, as `.*` in a regular expression (`{base}.{n}` on `0.2026.12.16.08.18.00` gives `base` = `0.2026.12.16.08.18` and `n` = `00`). A version that does not fit `form` is an error. The parts come from the version alone, so a version asked for by name gets its link without reading the page.
- **A version asked for by name** (`boy i <name>@<version>`) exists if its file does: boy asks for the download link and needs an answer other than 404.
- `[vers]` needs `site` in `[main]`: the files are wherever the link says. `repo` and `tags` are not used.

Inside a jq query, the values boy knows are jq variables, not placeholders, since jq uses `{` and `}` for its own objects:

| Variable | Value |
|---|---|
| `$version` | the version (only in a checksum query, see Checksums below) |
| `$part` | `part` of the current platform, or `""` |
| `$file` | `file` of the current platform; in `[vers]` with `{version}` still in it |

Example: Oracle JDK. The list holds every major version, so the query picks the one in the link.

```toml
[main]
name = "jdk"
info = "Oracle Java Development Kit"
bins = ["java", "javac", "jar"]
site = "https://download.oracle.com/java/27/archive/{file}"
sums = "{file}.sha256"

[vers]
json = "https://java.oraclecloud.com/javaVersions"
pick = '.items[] | select(.jdkVersion == "27") | .latestReleaseVersion'

[plat]
macos-amd64 = { file = "jdk-{version}_macos-x64_bin.tar.gz", path = "jdk-{version}.jdk/Contents/Home/bin/java" }
```

A new major version is a change to the definition: the number is in the link and in the query.

Example: Python from python-build-standalone. Its releases are tagged by date and hold every Python series; the Python version is only in the file names. The query reads the release's `SHA256SUMS` as text and takes the highest 3.15 for this platform, whose file name is in `$file`, without pre-releases; the version is `<python>+<date>`, and the date, the release tag, is a part of it.

```toml
[main]
name = "python"
info = "Python interpreter and pip (python-build-standalone)"
bins = ["python3", "python", "pip3", "pip"]
site = "https://github.com/astral-sh/python-build-standalone/releases/download/{build}/{file}"
sums = "SHA256SUMS"

[vers]
text = "https://github.com/astral-sh/python-build-standalone/releases/latest/download/SHA256SUMS"
pick = '''
($file | split("{version}")) as [$before, $after]
| [split("\n")[] | split(" ") | last | select(. != null)
   | select(startswith($before) and endswith($after))
   | ltrimstr($before) | rtrimstr($after)
   | select(test("^3[.]15[.][0-9]+[+]"))]
| max_by(split("+")[0] | split(".")[2] | tonumber)
'''
form = "{python}+{build}"

[plat]
macos-amd64 = { file = "cpython-{version}-x86_64-apple-darwin-install_only.tar.gz", path = "python/bin/python3" }
```

Each new date is a new version, even when the Python patch is the same. A virtual environment keeps the path of the interpreter it was made with, so it breaks when `boy u` removes that version; use `python3 -m venv` again, or a tool that manages its own interpreters. A new series (`3.16`) is a change to the query.

**TODO: move to the python.org builds.** Take the macOS package (`https://www.python.org/ftp/python/<version>/python-<version>-macos11.pkg`) instead of python-build-standalone. Not built yet. It has absolute paths into `/Library/Frameworks`, so boy would have to unpack it with `pkgutil --expand-full`, rewrite those paths to relative ones without `install_name_tool` (boy needs no Command Line Tools), re-sign the changed files, point Python at the system certificates and fix the `pip` scripts. A trial on a copy of an installed 3.14 ran after the paths were rewritten; the 3.15 package itself has not been tried.

Example: a command whose version is a plain text page, with its checksum in a JSON file.

```toml
[main]
name = "claude"
info = "Claude Code, an agentic coding tool"
bins = ["claude"]
site = "https://downloads.claude.ai/claude-code-releases/{version}/{part}/claude"
sums = { json = "https://downloads.claude.ai/claude-code-releases/{version}/manifest.json", pick = '.platforms[$part].checksum' }

[vers]
text = "https://downloads.claude.ai/claude-code-releases/stable"

[plat]
macos-amd64 = { part = "darwin-x64", file = "claude", path = "claude" }
```

Example: an app whose site writes the version in another form than the app does. The site says `v0.2026.12.16.08.18.stable_00`, the app `0.2026.12.16.08.18.00`; the query turns the one into the other, and `form` gives back the pieces for the link.

```toml
[main]
name = "warp"
info = "Terminal"
kind = "app"
site = "https://releases.warp.dev/stable/v{base}.stable_{n}/Warp.dmg"

[vers]
json = "https://releases.warp.dev/channel_versions.json"
pick = '.stable.version | capture("^v(?<a>.*)\\.stable_(?<b>.*)$") | "\(.a).\(.b)"'
form = "{base}.{n}"

[plat]
macos-amd64 = { file = "Warp.dmg", path = "Warp.app" }
```

**Checksums.** `sums` is a file name, as in the examples above, or a table for a hash that sits inside a page. Its keys are those of `[vers]`:

| Key | Meaning |
|---|---|
| `json` or `text` | The whole link of the page, with the placeholders of `site` in `[main]`. One of them, as in `[vers]`. |
| `pick` | Required with `json`. A jq query that gives the SHA-256 of the current platform's file, as 64 hex digits. `$version`, `$part` and `$file` are set. |

The page must give exactly one hash; anything else stops the install as a mismatch would.

Until boy 0.8.11 the link was called `site` in both tables, and boy found out by itself whether the page was JSON. boy 0.8.11 and older cannot read a definition with `json` or `text`: they report `bad definition` for that one program until `boy u boy` has run.

**The old form.** Until boy 0.8.8 the keys of `[main]` were at the top of the file without a table, a `from` key named the source, and the platforms had other names. boy 0.8.9 read both forms, and the registry moved to this one on 2026-12-23. Every later boy reads only this form. boy 0.8.8 and older cannot read the registry any more, not even to update themselves: such a boy is replaced by hand with the latest release.

Supported file formats: `.tar.gz`, `.tgz`, `.tar.xz`, `.zip` (for `kind = "app"` too), `.dmg` (only for `kind = "app"`), and bare binaries.

A symbolic link inside a `.zip` is unpacked as a link, as in a `.tar`; a link whose target leaves the package folder is refused. A macOS app in a `.zip` needs its links to keep its signature valid.

**Without `sums`.** GitHub counts the SHA-256 of every release file when it is uploaded and shows it on the release page. For a program without `sums` whose files are on GitHub (no `site`), boy reads it from the public list of files, `https://github.com/<repo>/releases/expanded_assets/<tag>`: no API, no token. It shows that the file is the one that was uploaded, not that its author made it, so a definition names the author's own checksum file when there is one. Releases from before the middle of 2025 have no such hash. The same if GitHub changes the page: a network test tells.

**When there is no checksum.** boy looks where `sums` says, and then, for files in a GitHub release, at the hash GitHub shows. A checksum is missing when the file or the page is not there (404), when the list for the whole release does not name the file, or when the query finds nothing. This is the same for a new version and an old one: boy installs and says so below the result, for an app that its signature is checked instead. One that is there and does not fit, or cannot be read, stops the install, and so does a host that does not answer.

```
$ boy i just@1.0.0
insert just 1.0.0 (keep)
checksum is missing
inserted unverified
```

Checksums are SHA-256 (for the one exception see below). The `sums` file may use either line style, and lines for other files or other algorithms are ignored:

- `<hash>  <file>`, as written by `sha256sum`;
- `SHA256 (<file>) = <hash>`, the BSD style.

The file is UTF-8, or UTF-16 with a byte order mark at the start, as PowerShell on Windows writes it.

A release with one checksum file per download names it with `{file}`, for example `sums = "{file}.sha256"`. Only such a file may also hold the bare hash and nothing else.

The exception: when `sums` contains `{file}` and ends in `.sha1`, the file holds the bare SHA-1 hash. Maven Central publishes no stronger one.

boy 0.3.0 and older understand neither `{file}`, BSD lines nor a bare hash, and fail to install a program whose definition needs one of them.

### 6.3 Sources

A version comes from one of two places, and both are general:

- **GitHub** (section 7), the default: the `releases/latest` redirect of `repo` and the `tags` pattern.
- **A site**, with `[vers]` (section 6.2, Version from a site): a page and a jq query.

Neither has code for one program. A program whose version neither gives is not added until one does. A boy without `[vers]` warns that the table is unknown and fails to install the program, since its definition then has no `repo`.

### 6.4 Per-program setup

Some programs need more than a command in `bins/`: a variable (`JAVA_HOME` for `jdk`), a folder in `PATH` (programs that install commands themselves, such as `coursier`), or a line the shell runs at startup (`starship`, `zoxide`, `fzf`).

A definition declares this in an optional `[init]` table, for `cli` programs only. It describes; there are no install scripts.

| Key | Meaning |
|---|---|
| `home` | The program's home folder inside the package, the one variables like `JAVA_HOME` point to, for example `jdk-{version}.jdk/Contents/Home`. Default: the version folder itself. |
| `envs` | Environment variables to set. A value is plain text and may use `{home}`. |
| `path` | Folders for the end of `PATH`, each starting with `~/`: where the program puts the commands it installs itself. |
| `eval` | One command of the program itself whose output the shell runs at startup. It may use `{shell}` (`zsh` or `bash`). |
| `note` | Message printed after insert. |

```toml
# jdk
[init]
home = "jdk-{version}.jdk/Contents/Home"
envs = { JAVA_HOME = "{home}" }

# coursier
[init]
path = ["~/Library/Application Support/Coursier/bin"]

# zoxide
[init]
eval = "zoxide init {shell}"
```

**Stable link.** `pkgs/<name>/home` is a relative symlink to the `home` folder of the installed version; boy moves it on every insert and update, and `{home}` is its path. So a variable stays right in a terminal that was open during `boy u`.

**One file.** boy collects `[init]` from every installed program into one file, `<home>/init.sh`, read by both zsh and bash:

```sh
# written by boy: changes here are lost
if [ -n "${ZSH_VERSION-}" ]; then
  boy_shell=zsh
  eval 'boy_home=${${(%):-%x}:A:h}'
else
  boy_shell=bash
  boy_home=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
fi

case ":$PATH:" in
  *":$boy_home/bins:"*) ;;
  *) export PATH="$boy_home/bins:$PATH" ;;
esac
case ":$PATH:" in
  *":$HOME/Library/Application Support/Coursier/bin:"*) ;;
  *) export PATH="$PATH:$HOME/Library/Application Support/Coursier/bin" ;;
esac

export JAVA_HOME="$boy_home/pkgs/jdk/home"
eval "$("$boy_home/bins/starship" init "$boy_shell")"
eval "$("$boy_home/bins/zoxide" init "$boy_shell")"

unset boy_shell boy_home
```

- The file finds the boy folder from its own location, so it holds no absolute path and stays right when the folder is moved (section 3).
- `PATH` comes first (added once, however often the file is read), then the variables, then the `eval` lines, each in the order of program names.
- boy rewrites it on insert, update and remove, from `lock.toml` and the local definitions. It is written in `temp/` and moved onto `init.sh` in one rename. Removing a program therefore removes its setup. The file is never deleted, so the line that reads it never fails.
- **All or nothing:** the `home` link and `init.sh` change in the same step as the links in `bins/` and `lock.toml`. If any of them cannot be written, all are left as they were and the insert, update or remove fails.
- `boy u` also rewrites it at the end, whatever it updated, so it exists after an update by a boy that did not write it yet. A program whose definition got `[init]` after it was inserted has no `home` link: `boy u` makes it for the installed version, and warns if that version has no such folder (then the program is inserted again). Its variables are left out until the link exists. An `eval` line and a `path` folder need no link.
- **It works at once:** there is no question per program. Inserting `starship` changes the prompt in the next terminal.

**The one line in the shell startup file** is `source "$HOME/.boy/init.sh"` (or the path of the boy home). `install.sh` adds it instead of the `PATH` line, after asking, to `~/.zshrc` for zsh or `~/.bash_profile` for bash. Other shells are not supported: the `PATH` line is printed for them. boy itself never edits shell startup files: when it creates `init.sh` for the first time, for example after updating from an older boy, it prints the line for the user to add in place of the old `PATH`, `JAVA_HOME`, `starship init` and `zoxide init` lines.

**Limits, so that a definition stays a description:**

- `eval` starts with one of the program's own `bins`, which boy runs by its path in `bins/`. Its arguments are plain words; `{shell}` is the only placeholder, and shell syntax (quotes, `$`, `;`, `|`, `&`, redirects, new lines) is refused.
- A variable name is letters, digits and `_`, and is not `PATH`. Two registry definitions may not set the same variable.
- `eval` is only for a program that works inside the shell itself (a prompt, keys, `cd`). A program that installs others gets `path` and no `eval`: nothing of it runs when a terminal opens.
- A `path` folder is plain names below `~/`, at least two, as in `[data]` (section 6.6), and has no `"` or `:`. It goes to the end of `PATH`, so a command in it never hides one of boy or of the system. Programs may share a folder; it is added once.
- No aliases: they are the user's own.
- One version of a program at a time, so there is nothing to choose between two JDKs yet.

**Older boy:** boy 0.8.0 and older reject unknown keys, so they cannot read a definition with `[init]` (`jdk`, `starship`, `zoxide`, `fzf`): they report `bad definition` until `boy u boy` has run.

### 6.5 Applications

`kind = "app"` is for a desktop program that ships as a macOS app, usually a `.dmg` on a GitHub release, or a `.zip` with the app in it. The definition names the file as `file` and the app inside it as `path`:

```toml
[main]
name = "zed"
info = "High-performance code editor"
repo = "zed-industries/zed"
kind = "app"
bins = [{ zed = "Contents/MacOS/cli" }]

[plat]
macos-amd64 = { file = "Zed-x86_64.dmg", path = "Zed.app" }
macos-arm64 = { file = "Zed-aarch64.dmg", path = "Zed.app" }
```

- **Insert:** boy downloads the `.dmg` into `temp/` and checks it as for any program. It mounts the image once, read-only and hidden, on a folder inside `temp/`. While it is mounted, boy checks the app in it (the files of its commands, the signature, and the developer when it replaces an app) and only then copies the `.app` to `/Applications` with `ditto`, which keeps the signature, links and attributes. So a refused app is never copied. At the end the image is unmounted, on every path, also after an error. The copy first gets a hidden temporary name in `/Applications` and is renamed in one step, so `/Applications` never holds a half copy. Before the rename boy checks the signature of the copy too: a copy that broke on the way, for example on a full disk, is deleted and the old app stays.
- **The file stays:** after the app is in place, its `.dmg` or `.zip` moves from `temp/` to `pkgs/<name>/<version>/`, packed as it came, since it takes about a third of the app. So a version can come back without a download, also when it is no longer on the site: `boy i <name>@<version>`, `boy u` and the repair of a deleted app look there first. The app in it is checked as after a download; a file that cannot be opened or fails the check is downloaded again. The file of the installed version stays too, or there would be nothing to go back to after an update. A version that is no longer installed is an old version like any other (section 8), and `boy r` deletes the files of all versions. There is no file for an app that was put there by boy 0.9.3 or older, or that updated itself, or was taken over in a version newer than the release.
- **From a `.zip`:** boy unpacks the archive into `temp/` with `ditto -x -k`, which keeps the signature, links and attributes (unpacking it any other way may break the signature, as with Sublime Text's), and then goes on as for a `.dmg`: it copies the `.app` to `/Applications` with `ditto`. The app must be at `path` inside the archive.
- **Mount tool:** macOS 27 deprecates `hdiutil` in favour of `diskutil image`. boy mounts with `diskutil image attach -readOnly -nobrowse -mountPoint` and ejects the whole image with `diskutil eject` (if that fails, `diskutil unmountDisk force`, then `eject`). A macOS that does not know `diskutil image` (boy's Intel build runs from 10.12) gets the old way: `hdiutil attach -nobrowse -readonly -noautoopen -mountpoint`, `hdiutil detach` (then `-force`). boy asks `diskutil image attach -help` once to choose. `diskutil image` reads paths as URLs: on macOS 13 a space, `%`, `#`, `?`, `[` or a non-ASCII letter in the path of the image or the mount folder makes it fail or open another path, so for such a boy home boy mounts with `hdiutil` too. An image with a license agreement (`hdiutil imageinfo` tells; Zed has one) is mounted with `hdiutil` too: `diskutil image` refuses it on macOS 13, and on macOS 15 opens a window with the license and waits for a click, without end when no one is there. Neither tool may wait for an answer: `hdiutil` opens an image whose license is in RTF only, as Zed's, without asking, and asks to accept one in plain text; boy gives no answer, so such an image fails, it does not hang (seen on macOS 13.7.8 and 15.8.3). `diskutil image attach` can also hang for no reason of the image: seen on macOS 13.7.8, for hours, while `hdiutil` opened the same image in seconds. So boy stops `diskutil` after 1 minute, detaches the image if it was left attached, and mounts it, and any other in the same run, with `hdiutil`. `hdiutil` gets 3 minutes to open an image and any other step 1 minute; if `hdiutil` cannot open it in time either, boy says to restart the Mac. boy does not show the license. Tried on macOS 13.7.8 with four more official images, none with a license agreement: Signal, VS Code (UDBZ), Warp (APFS, which adds a second disk) and WhatsApp. Both tools mount each one and leave nothing attached, except that `hdiutil` asks whether to open WhatsApp while the file has the quarantine flag and, with no terminal, cancels at once; without the flag, as boy downloads, it opens. `diskutil image` does not ask.
- **Signature:** most apps come without a checksum file, so boy checks the signature of every app, on insert and on update, before anything in `/Applications` changes. The signature must be valid (`codesign --verify --strict`) and made with a certificate Apple gave to the Team ID in it; an app without one is refused. When boy replaces an app, the new one must have the same bundle identifier and Team ID as the old one. If not, boy says `signatures mismatch` (or names the two bundle identifiers) and the old app stays; when a change of developer is expected, `boy r <name>` and `boy i <name>` do it on purpose. This does not check that Apple notarized the app.
- **Installed version:** an app may update itself, so `lock.toml` is not the last word on its version. boy reads the version of the installed app from its `Contents/Info.plist` (`CFBundleShortVersionString`, or the field `plst` names) and compares it with the release versions it takes from the tags or from `[vers]` (for example Zed `1.33.0` and tag `v1.33.0`). An app whose short version is not in boy's form names another field: Sublime Text says `Build 4215` there and `4215` in `CFBundleVersion`, so its definition has `plst = "CFBundleVersion"`. Whether the two have the same form is checked in review, like the rest of the definition. If the installed version cannot be read or compared, boy says so and changes nothing; it does not guess.
- **Taking over:** if `/Applications/<App>.app` already exists and `lock.toml` has no record of it, `boy i <name>` may take it over instead of stopping:
  - boy refuses an app another manager owns: one from the App Store (`Contents/_MASReceipt`) or from Homebrew (a `Caskroom/<name>` folder under the Homebrew prefix, `/usr/local` or `/opt/homebrew`). It says which manager owns it and how to move to boy (`brew uninstall --cask <cask>`, then `boy i <name>`), and changes nothing.
  - boy downloads the latest release and checks it as on insert, then compares the installed app with the one in the release: the same bundle identifier (`CFBundleIdentifier`), a valid signature and the same Team ID in it (see Signature above; an icon the user gave the installed app in Finder is fine). If any of these differ, boy stops, says which of them, and changes nothing.
  - boy shows the path and the version and asks `take over this app? [y/N]`, or `take over, replace? [y/N]` when the release replaces it. The default is no; without a terminal boy does not ask and stops as before.
  - With yes: if the installed version is older than the release, boy replaces the app as on update (it asks to quit the app first). If it is the same or newer, boy leaves the app as it is, even while it runs, and records the installed version. With a version asked for by name, `boy i <name>@<version>`, boy replaces any other version, a newer one too, since that version was asked for; the line above the question shows both versions. Either way the app's own data under the home is not touched.
  - Only a real app folder is taken over: a link in `/Applications`, such as one into a Homebrew Caskroom, is refused like an app of another manager.
  - If the replace fails after the yes (download, check, copy or quit), the old app stays at its path untouched and `lock.toml` is left as it was, with no record of the app: taking over is recorded only when it is done. The next `boy i <name>` starts again from the question.
  - After a no boy says `it is left in place`: that is the user's choice, not an error. When the app cannot be taken over, or there is nobody to ask, boy stops and says to move the app. boy never replaces an app it neither put there nor took over.
- **Found by macOS:** because the app is in `/Applications`, Spotlight and Launchpad find it. boy downloads without the quarantine flag, so macOS does not ask to confirm the first start.
- **Record:** `lock.toml` gets the version, the release file, `kind = "app"` and the full path of the `.app`.
- **Remove:** `boy r <name>` deletes the `.app` at the recorded path and the record, and removes the links. It does not delete an app that is running: it asks to quit it first. It deletes the release files in `pkgs/<name>/`, and nothing else: the path must be directly inside `/Applications` and end in `.app`, or boy refuses.
- **Commands:** each pair in `bins` maps a command name to a file inside the app (section 6.2). boy makes `bins/<name>` a symlink to `/Applications/<App>.app/<file>`. This is the one **absolute** symlink boy makes, because the app is outside the boy folder. It does not break when the boy folder moves.
- **Updates:** boy and the app's own updater may both update an app; boy reads the installed version first and acts on it:
  - **The app updated itself** (installed newer than `lock.toml`): boy only corrects the record and says so, `update zed 1.30.0 -> 1.33.0 (by itself)`. Nothing is downloaded.
  - **A newer release** (newer than the installed version, for example after the app was not opened for a while): boy replaces the app in the same way as on insert, but not while it is running. Then it downloads nothing and says which version waits, `paused zed 1.30.0 -> 1.33.0` and `quit it, then retry`. That is not a failure: `boy u` does not end with `some updates failed`. An app without a newer release may run, boy does not look.
  - **The same version:** nothing to do.
  - **The app is gone** from its recorded path, or a link to it: boy repairs it like any program (section 8, A program that lost its files). To be rid of an app, use `boy r`. When only a link is gone, it is made again for the version of the app that is there.
  - A kept app (`boy i <name>@<version>`, `keep = true`) is not updated by `boy u`, as any kept program (section 8, A kept program); that is how to keep boy from updating an app. Without `tell` boy does not look at it at all. With `tell`, or in `boy u <name>`, boy goes by the installed version here too: when the app updated itself, boy corrects the record, says so, and the app stays kept, now in that version; a release is told about or offered only when it is newer than the installed version. `boy i <name>@<version>` works as for any program.
- **Not in v1:** `.tar.gz` and other archives for an app, `.pkg` installers, the App Store, and apps outside `/Applications`.

### 6.6 Traces of a program

boy is the package manager, so it answers for everything that belongs to a program it installed, wherever the program puts it. A program writes to the user's home on its own: Zed keeps settings in `~/.config/zed`, extensions and databases in `~/Library/Application Support/Zed`, plus caches, logs, a preferences file and saved window state. Without help, `boy r` would remove the program and leave these behind, and the next install would not start from a blank page. The `[data]` table is where the definition says what the program leaves, so that boy can remove it completely, as it installed it completely:

```toml
[data]
dirs = [
  "~/.config/zed",
  "~/Library/Application Support/Zed",
  "~/Library/Caches/Zed",
  "~/Library/Logs/Zed",
  "~/Library/Preferences/dev.zed.Zed.plist",
  "~/Library/Saved Application State/dev.zed.Zed.savedState",
]
```

`dirs` is a list of folders or single files. `[data]` is allowed for `cli` and `app` programs alike (`[init]` is not for apps).

- **Ask, never assume:** the traces are the user's settings, so boy does not delete them silently. After `boy r <name>` has removed the program as usual, boy lists the traces that exist, with their sizes, and asks `move them to Trash? [y/N]` (the default is no, as a wrong yes cannot be undone by boy). A trace that does not exist is not listed; if none exist, boy does not ask. After a no, boy prints `clear them yourself`: the paths are still on the screen. With no terminal to answer on (a script), boy removes nothing and prints `nobody to ask, kept` and the same phrase. There is no flag for it in v1.
- **Trash first:** with yes, boy moves each trace to the Trash (`~/.Trash`) and does not delete it for good, so a mistake can be undone. Emptying the Trash is up to the user. A name already in the Trash gets a number added.
- **Limits, so that a definition cannot reach anything else:**
  - every path starts with `~/` and stays inside the user's home: no `..`, no `.`, no variables, no `*`;
  - a path is listed once and none lies inside another listed path;
  - it has at least two components below the home (`~/Library/Caches/Zed` is fine, `~/Library`, `~/.config` and `~/` are refused);
  - a path that is a symlink is moved as a link and never followed, and a path whose parent folder is a link that leaves the home is refused;
  - only the listed paths are touched, and boy never looks for more.
- **Program first:** the program is already removed when the question comes. If a trace cannot be moved, boy says which one and exits with an error, but the program stays removed. Nothing in `bins/`, `pkgs/`, `init.sh` or `lock.toml` depends on a trace.
- **Registry rule:** paths are written by hand and checked in review, like the rest of the registry. A program whose traces are not known has no `[data]`.
- **Older boy:** boy 0.8.3 and older reject unknown keys, so they report `bad definition` for a program with `[data]` until `boy u boy` has run. Code and release first, definitions after.
- **Where:** traces in the user's home, which is where programs write without special rights. A trace in the system (`/Library`, launch agents, keychain items) needs root, which boy never asks for, so it cannot be listed.
- **Not in v1:** removing traces without removing the program, listing them, and a flag to skip the question.

## 7. Network: the github Source

boy uses no GitHub API and no tokens. It only follows public links.

- **Latest version:** request `https://github.com/<repo>/releases/latest`. GitHub answers with a redirect to `/releases/tag/<tag>`. boy reads the tag from the redirect and extracts `{version}` using the `tags` pattern.
- **Download:** `https://github.com/<repo>/releases/download/<tag>/<file>`, or the link from `site` (section 6.2). A site may get a new version later than GitHub: until then the link answers 404, boy says so and changes nothing.
- **Checksum:** if `sums` is set, boy downloads that file from the same place (section 6.2) and checks the SHA-256 of the downloaded file against it. On a mismatch boy refuses to install. If `sums` is not set, it takes the hash GitHub shows for the file. The same when `sums` leads to nothing. If there is none either, boy installs and prints a warning; for an app it says that it checks the signature instead (section 6.5).

All requests, redirects included, must be `https`.

**When the network fails:** a failure that may pass (no connection, a timeout, a busy server answering 5xx or 429) is tried again four times, after 1, 2, 4 and 8 seconds. Meanwhile one line on the terminal says so, `cannot reach github.com  again in 4 s (3 of 4)`; it is drawn over itself and gone when the wait ends, like the progress of a download (section 8). A server that goes silent for 30 seconds in the middle of an answer counts as a timeout; a slow download that still moves has no limit. A missing file (404) or a refusal is not tried again. If the host still does not answer, boy stops with one line that names it and says to check the internet connection, and does not ask that host again in the same run. Nothing is changed on a failed request.

**Ctrl+C:** boy ends the step it is in, takes back what is not finished, as after an error, prints `stopped by the user` and exits with 130. What `boy i` and `boy u` finished before stays. At a question it means no. A second Ctrl+C ends boy at once; the next command that changes the home cleans up `temp/`.

All requests of a run share their connections, so `boy u` does not open a new one for each program.

Because none of this goes through the API, there is no rate limit to worry about, however many packages are installed.

## 8. Version 1 Commands

The help and the README name each command with a six-letter word, on purpose: `i` insert, `r` remove, `l` listed, `s` search, `u` update. A result starts with a six-letter word too (see Wording); the text below still says install and list where it describes what happens.

`boy` alone prints the help. Every line has 19 characters when the version has five:

```
stable: boy @ 0.9.3

boy i [name] insert
boy r [name] remove
boy l        listed
boy s [name] search
boy u [name] update

boy i [name]@[vers]
```

An unknown command points to it and exits with 2. There is no `--help` and no `--version`.

**Output:** paths in the user's home start with `~`, in error messages too. On a terminal the installed version in `boy s` is green, `keep` (with `tell`) and the first line of a warning are yellow, and `miss` and the first line of an error are red, also of a `failed <name>` between others. In a file or a pipe, or with `NO_COLOR` set, there is no colour.

**Wording:** all output is in small letters, except names.

- A result is a six-letter word and what it is about: `insert`, `remove`, `update`, `repair` (its files were gone, the version is the same), `switch` (to another version), `accept` (an app taken over), `retain` (now kept, or kept while a newer version is out), `create` (`init.sh`), `failed` (not updated, something is wrong), `paused` (not updated now, because the app is running) and `missed` (not checked, no network).
- A phrase that is always the same has 19 characters, like a line of the help. The phrases are together in `src/text.rs`, and a test counts them.
- What has a name, a version or a path in it is a short line of its own above the phrase. An error or a warning starts with what went wrong, with no `error:` or `boy:` before it; what to do comes last:

```
$ boy r abc
abc is not inserted
boy l to see others

$ boy u zed
looking for updates
failed zed 1.30.0
signatures mismatch
the old app is kept
check who signed it
some updates failed
```

- A version that was not released is said with the last one that was. The phrases are the same for every program, and what differs stands to the right of them, so among several programs there is no `failed <name>` above:

```
$ boy i git@2.98.0 jq@9.9.9 fd
release isn't found  git@2.98.0
the last release is  2.98.0-1
release isn't found  jq@9.9.9
the last release is  1.8.2
insert fd 10.5.2
some inserts failed
```

**Questions:** each is `[y/N]`, in `install.sh` too. Only a yes changes anything: Enter pressed by accident, any other answer and no answer at all (closed input, for example in a script) leave everything as it is.

Errors about a definition name the key to check and may be longer: they are for whoever writes it.

**Progress:** while a release file comes down, one line on the terminal shows how far it is. After it a word names each slow step: `checking`, `unpacking`, `copying`. The line is drawn over itself and gone when the step ends, so only the results stay. A download without a known size shows only what has come and the speed. Without a terminal nothing of this is printed.

```
zed 1.33.0  ━━━━━━━━━━━━────────   62%   74 / 119 MB  8.2 MB/s
```

Several programs have a line each, in columns, below the results:

```
insert jq 1.8.2
bun 1.5.0   ━━━━━━━━━━━━────────   60%   15 / 25 MB  3.1 MB/s
uv 0.14.0   ━━━━━━──────────────   30%  6.0 / 20 MB  2.4 MB/s
gh 2.108.0  unpacking
```

| Command | Behavior |
|---|---|
| `boy i <name>` | Install the latest version and record it in `lock.toml`. If it is installed, look whether its files are there and repair it when not. |
| `boy i <name>@<version>` | Install that exact version and keep it (`keep = true`). If another version is installed, switch to this one (this is the rollback). The old one stays in `pkgs/` until the user clears it with `boy u`, and a version that is there with all its commands comes back without the network. Then ask whether to tell about updates. |
| `boy r <name>` | Remove the package folder and its symlinks, and drop it from `lock.toml`. For an app, also delete its `.app` from `/Applications`. If the definition has `[data]`, then ask whether to move its traces to the Trash too (section 6.6). |
| `boy l` | List installed packages with their versions, marking kept ones and those that lost their files. |
| `boy s [query]` | Search the local registry copy by name, description and commands, ignoring case; without a query, list every program. No network, except that the very first search fetches the registry. |
| `boy u` | Refresh the registry, update every package that is not kept, repair those that lost their files, tell about newer versions of the kept ones that have `tell`, then clean up. For an app this also corrects the record when the app updated itself (section 6.5). |
| `boy u <name>` | Update one package. For a kept one, ask first; with yes it is no longer kept. |

**Several names:** `boy i`, `boy r` and `boy u` take any number of names, `boy i jq bat@0.25.0`, and the same word given twice counts once. Names are in small letters, and boy reads them so: `boy i JQ` is `boy i jq`. One that fails is said, `failed <name>` and why, and the others go on. The command then ends with an error, `some inserts failed`, `some removes failed` or `some updates failed`. The registry is asked for at most once, also when that fails. `boy r` asks one question about the traces of all the removed programs, at the end. With a single name its error is the error of the command.

```
$ boy i jq bat abc
looking for updates
failed abc
abc is not in the registry
boy s to see others
insert jq 1.8.2
insert bat 0.25.0
some inserts failed
```

**Removing boy:** `boy r boy` asks first, and without a terminal does nothing. With yes only boy goes: the other programs, their records and `init.sh` stay, so they go on working. The install script puts boy back into the same home (section 9).

```
$ boy r boy
remove boy, really? [y/N] y
remove boy 0.9.2
to get it back, run
curl -fsSL https://github.com/olehbohatyi/boy/raw/main/install.sh | sh
```

**Several at once:** `boy i` and `boy u` look for up to 8 releases at once and download up to 4 files at once, checksums included. Everything else (questions, unpacking, links, `lock.toml`) is done for one program at a time, as soon as its file is here, so the results come in the order of the downloads. Two versions of one program, `boy i jq jq@1.7.1`, are done in turn. While a question is open no bar is drawn and other messages wait. A host that makes boy wait has one line, not one for each program. After Ctrl+C boy waits at most a second for the downloads to end.

**A program that lost its files:** `lock.toml` says what should be there, but files can be deleted by hand, and on a new Mac with a copied `lock.toml` there are none yet. boy looks (`scan`) whether the folder in `pkgs/`, or the app, is there, and in `bins/` a link to a file in it for each command. It does not look into the files. `boy l` and `boy u` do this for every program, `boy i <name>` and `boy u <name>` only for those named; `boy r` and `boy s` do not.

- **`boy l`** changes nothing: it marks the program `miss` and says `boy u to repair all`.
- **`boy u`** updates the program when a newer version is out; that brings everything. Otherwise it repairs it.
- **`boy i <name>`** repairs it, also when a newer version is out. When all is there, it says `every file in place`.
- **A repair never changes the version.** It downloads the recorded version again, or only makes the links again when the files are there. A kept program is not updated but is repaired, and stays kept.
- **When that version cannot be had any more**, the repair fails like any insert, the others go on, and the record stays. boy never drops a record on its own; `boy r` does.

```
$ boy u
looking for updates
repair jq 1.8.2
repair ripgrep 14.1.0 (keep)
update uv 0.14.0 -> 0.15.0
```

**A taken command:** two programs cannot have the same command in `bins/`. A test keeps the commands in the registry unique, so this comes only from a definition written by hand, or from a command that moved from one program to another. boy checks it before the download, and once more before the change, on insert, update and taking over an app, and refuses: a program without one of its commands would be there only by half.

```
$ boy i conda
conda has a command python3
it is taken by python
check bins in conda.toml
nothing has changed
```

When no program of boy has it, a file somebody put into `bins/` is in the way, and the definition is right:

```
$ boy i fzf
fzf has a command fzf
it is taken by ~/.boy/bins/fzf
move it, then retry
nothing has changed
```

**The same command in another folder:** macOS or another package manager may have a command of the same name, and a shell remembers where it found a command it ran before. So after an insert, or taking over an app, boy looks through `PATH` and names the first other folder that has it. It changes nothing there. Each folder is one line with the first command found there; `(+11)` is how many more commands of the program it has. When the command has another name than the program, a line says whose it is: `runs as`, or `also has` for an app and for a program that has a command of its own name too.

```
$ boy i git
insert git 2.98.0-1
another git is in /usr/bin
open a new terminal

$ boy i ripgrep
insert ripgrep 16.0.0
ripgrep runs as rg
another rg is in /opt/local/bin
open a new terminal

$ boy i jdk
insert jdk 27.0.1
jdk runs as java
another java is in /usr/bin (+11)
open a new terminal

$ boy i vscode
insert vscode 1.141.2
vscode also has code
another code is in /usr/local/bin
open a new terminal
```

When that folder comes before `bins/`, its command is the one that runs, and boy warns:

```
another git is in /opt/local/bin
PATH has that first
check order in PATH
```

Nothing is said when `bins/` is not on `PATH` yet, or when the other file is a link to the one boy runs.

`boy l` prints one line per package, sorted by name, in aligned columns; kept packages are marked `keep`, or `keep, tell` when `boy u` tells about newer versions, and those that lost their files `miss`. With nothing installed it prints `nothing is inserted`.

```
bat        0.25.0  keep
hyperfine  2.0.0
jq         1.7.1   keep, tell
just       1.59.0  miss

boy u to repair all
```

`boy s` prints one line per program, sorted by name, with its description; installed programs have their version after the name, cut to 12 characters (`boy l` shows all of it). When none of the programs found is installed, there is no column for it. In the registry a name has at most 12 characters and `info` at most 50, so a line fits into 80. With no match it prints `no program is found`.

```
hyperfine         Command-line benchmarking tool
jq         1.8.2  Command-line JSON processor
just              Command runner for project tasks
```

`boy u` does three steps: refresh the registry, upgrade the packages, clear old versions. Upgrading extracts the new version next to the old one and switches the symlinks. At the end boy names each old version that is still there, with the installed one beside it, and asks one question for all of them:

```
looking for updates
update jq 1.7.1 -> 1.8.2
update just 1.58.0 -> 1.59.0

old versions remain
jq   1.7.1   now 1.8.2
just 1.58.0  now 1.59.0
clear old versions? [y/N] y
remove jq 1.7.1
remove just 1.58.0
```

A switch to another version leaves the old one too, so it is in this list, also when it is the newer one. Without a yes the old versions stay, and the next `boy u` asks again. `boy i jq@1.7.1` takes such a version from the disk, and so does `boy u` when the latest release is there: it asks the site only for the number of the latest version, and downloads the file only when it is not on the disk. With nothing newer, boy prints `everything is fresh`. If the registry cannot be fetched, boy warns and checks versions against its local copy. A package that fails to update is reported, the others still update, and `boy u` exits with an error. When the network does not answer, each program that could not be checked is a line, `missed jq 1.8.2`, `boy u` does not say that everything is fresh, and it ends with an error that names the site, unless it was named above:

```
$ boy u
looking for updates
cannot reach github.com
using the last copy
missed jq 1.8.2
check your internet
```

**A kept program:** some programs are kept for good, because newer versions do not work well here, and some only until a bug is fixed. So for each one the user chooses whether to hear about newer versions. After `boy i <name>@<version>` inserted a version, switched to it, took over an app or kept what was there, boy asks; the default is no. The same command for a version that is kept already asks again, which is how to change the answer: when boy tells already, the question is the opposite one, `mute update notice?`, so that Enter leaves everything as it was. A switch to another version keeps the choice too. `boy i <name>` does not ask.

```
$ boy i jq@1.7.1
switch jq 1.8.2 -> 1.7.1 (keep)
tell about updates? [y/N] y

$ boy i bat@0.25.0
bat 0.25.0
it is kept as it is
tell about updates? [y/N] n

$ boy i jq@1.7.1
jq 1.7.1
it is kept as it is
mute update notice? [y/N] n
```

- **No:** `boy u` does not mention the program and does not ask the network about it.
- **Yes:** `boy u` looks for the latest version, updates nothing, and tells about each newer version once. It remembers the last one it told about (`said`), so the next run is silent until another one is out.

```
$ boy u
looking for updates
retain jq 1.7.1 (1.8.2 is out)

$ boy u
looking for updates
everything is fresh
```

`boy u <name>` shows both versions of a kept program and asks; the default is no, and then nothing changes. With yes boy updates it, and it is no longer kept. When nothing is newer, it stays kept.

```
$ boy u bat
looking for updates
bat 0.25.0 -> 0.26.1
it is kept, update? [y/N] y
update bat 0.25.0 -> 0.26.1
it updates as usual

old versions remain
bat 0.25.0  now 0.26.1
clear old versions? [y/N] y
remove bat 0.25.0

$ boy u just
looking for updates
just 1.59.0
it is kept as it is
```

Without a terminal boy asks neither question: a program that is kept from now on is quiet, one that was kept already stays as it was, and `boy u <name>` prints both versions and `nobody to ask, kept`.

A latest release that is older than the kept version is not told about or offered. When the two cannot be compared (`2.98.0-1`), boy does not say which one is newer, only that the other one is out, once; for an app it says that it cannot compare them, as for any app (section 6.5). When the network does not answer, the program is `missed` like any other, and nothing counts as told.

## 9. Install and Self-Update

- **First install:** `curl -fsSL https://github.com/olehbohatyi/boy/raw/main/install.sh | sh`. The script is served as a raw file from `main` of the boy repository, so it always matches the latest code. It downloads the latest release for the Mac's architecture by direct link, checks it against `SHA256SUMS`, and runs `boy i boy` so boy creates its home and records itself in `lock.toml`. The home is `$BOY_HOME`, else the one on `PATH`, else `~/.boy`: a folder `bins` on `PATH` with an `init.sh` next to it that boy wrote is a boy home, so after `boy r boy` boy comes back to the programs it left, wherever they are. A home found on `PATH` that is not `~/.boy` is said, `boy lives elsewhere  ~/tools`. When its `bins/` is on `PATH`, the shell is set up and the script says nothing about it. When it is not, but a line of the startup file names this `init.sh`, in whatever way it is written, the script says `it is already there` and `open a new terminal`. Otherwise it offers to add one line to the shell's startup file: `source "$HOME/.boy/init.sh"` (section 6.4), which also puts `bins/` on PATH. On yes it appends the line, under a `# boy` comment, to `~/.zshrc` (zsh) or `~/.bash_profile` (bash); otherwise, for another shell, or without a terminal, it prints the line. If the release it installed does not write `init.sh` yet, it offers the `export PATH=...` line instead, so a startup file never points at a file that is not there. If boy is already installed, it stops and points to `boy u boy`. A manual download from the releases page works too.
- **Traces:** boy moves a path from `[data]` to the Trash only after the user says yes at the question of `boy r`, and only inside the user's home (section 6.6).
- **Shell startup files:** boy itself never edits them. Only `install.sh` does, after the user says yes. When boy writes `init.sh` for the first time, it prints the `source` line to add.
- **Self-update:** boy is in its own registry (`defs/boy.toml`). Releases come from `.github/workflows/release.yml`: pushing a tag `v<version>` that matches `Cargo.toml` builds the macOS target (Intel only for now) and publishes `boy-<version>-<target>.tar.gz` (binary at the archive root) and `SHA256SUMS`. Every utility in the family copies this workflow. `boy u` updates it like any other package: the new version is extracted into `pkgs/boy/<version>/` and the `bins/boy` symlink is switched. This is safe on macOS even while boy is running.

## 10. Language and Stack

Rust, written from scratch. gpm contributes lessons only (configurable install location, binary-only scope), no code.

- HTTP: a blocking client with `rustls` and bundled root certificates (`webpki-roots`). No OpenSSL, no dependency on the system root certificates. Redirects must be readable, not only followed.
- Archives: `flate2` + `tar`, `lzma-rs` (pure Rust, for `.tar.xz`), `zip`.
- Definitions and state: `serde` + `toml`.
- Queries in `[vers]` and `sums`: jaq (`jaq-core`, `jaq-std`, `jaq-json`), a jq in pure Rust. It adds about 1.9 MB to the release binary (3.12 MB to 4.98 MB, measured on 2026-12-22); a smaller build of it is not possible, since its standard library needs all its parts.
- Checksums: `sha2`, `sha1`.

## 11. Utility Family

On top of boy I will build my own console utilities: my own cd, my own grep, and others. Rules for every utility:

- Lives in its own repository.
- Publishes releases with prebuilt binaries for all supported platforms, built by the same CI workflow as boy.
- Gets a definition in the registry and installs through boy like any other package.

The utilities themselves are not part of boy version 1.

## 12. Out of Scope for Version 1

- Linux (v1.1) and Windows (later).
- Building packages from source.
- Dependency management between packages.
- Version sources other than GitHub tags and `[vers]`.
- GitHub API access and tokens.
- Guessing release files without a definition.
- Checking whether a downloaded binary supports the running macOS version. Testing each program before adding it to the registry covers this for now.
- Rollback as a separate command (`boy i <name>@<version>` covers it).
- The utility family (cd, grep and so on).

## 13. Test Programs

None of these are installed on my Mac, and each one tests a different case.

| Program | Tag | macOS file (Intel) | Tests |
|---|---|---|---|
| jq | `jq-1.8.2` | `jq-macos-amd64` | Bare binary, tag prefix, no version in the file name, `sha256sum.txt` |
| just | `1.59.0` | `just-1.59.0-x86_64-apple-darwin.tar.gz` | Plain `tar.gz`, tag without `v`, `SHA256SUMS` |
| hyperfine | `v2.0.0` | `hyperfine-v2.0.0-x86_64-apple-darwin.tar.gz` | `v` in the tag and the file name, binary in a subfolder, no checksum file |
| fzf | `v0.75.0` | `fzf-0.75.0-darwin_amd64.tar.gz` | `v` in the tag only, different platform naming, `{version}` in the checksum file name |
| helix | `25.07.1` | `helix-25.07.1-x86_64-macos.tar.xz` | `tar.xz`, needs `runtime/` next to the binary (whole-release storage plus symlink) |
| ripgrep-all | `v0.10.10` | `ripgrep_all-v0.10.10-x86_64-apple-darwin.tar.gz` | Several commands in one package |
| delta | `0.22.0` | none (Apple Silicon only) | `delta is not for this Mac` |

The archive layouts are confirmed when each definition is written.

## 14. Definition of Done for Version 1

- `boy i`, `boy u` and `boy r` work on macOS 13 Intel for jq, then just, then hyperfine, in that order.
- `boy l` and `boy s` work against those three.
- `boy u` updates boy itself.
- `install.sh` installs boy from a release on a clean macOS 13.
- CI builds and publishes boy's release binary for `x86_64-apple-darwin` (`aarch64-apple-darwin` is paused).

After v1, fzf, helix, ripgrep-all and delta are added to the registry one at a time. Each breaks one assumption of the first three.

## 15. Open Questions

None.

## 16. Workflow

This file (`docs/prd.md`) is the master copy of the PRD. A Linear project holds the PRD, and tasks are sliced inside that project by Claude Code through the Linear MCP connection.
