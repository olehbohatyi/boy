# boy

A personal package manager for prebuilt binaries. The product spec is [docs/prd.md](docs/prd.md); read it before changing behaviour.

## Build and check

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo test -- --ignored   # tests that hit the network
```

- Rust is pinned to 1.101.0 in `rust-toolchain.toml` (CI uses the same version), edition 2024.
- CI builds `x86_64-apple-darwin` with `MACOSX_DEPLOYMENT_TARGET=10.12` and checks the minimum macOS recorded in the binary. Apple Silicon (`aarch64-apple-darwin`, `11.0`) is paused for now: not built, not released. v1 is macOS only.
- `links.yml` checks every day, and on a pull request that touches `defs/`, that the latest release of each program has its file and checksum (the ignored test `every_link_of_the_registry_is_alive` in `src/rels.rs`).

## Layout

- `src/main.rs`: command dispatch (`i`, `r`, `l`, `s`, `u`).
- `src/home.rs`: the boy home (`BOY_HOME`, else found from the boy binary, else `~/.boy`) and its folders `bins/`, `pkgs/`, `defs/`, `temp/`, `lock.toml`; `hold` locks it for one boy at a time.
- `src/defs.rs`: program definitions (`defs/<name>.toml`): the tables and reading them.
  - `src/defs/rule.rs`: what a definition must obey, checked when it is read.
  - `src/defs/name.rs`: names, versions, platform keys and tag patterns.
- `src/rels.rs`: `Release`, a definition with its version filled in: link, file, paths, commands, checksum. The only place that fills placeholders for an install; the code after it sees no templates.
- `src/lock.rs`: `lock.toml`; `Keep` is whether a program is kept and whether `boy u` tells about newer versions (PRD §8, A kept program).
- `src/scan.rs`: `scan`, whether a program of `lock.toml` still has its files and links; `l` and `u` ask it for every program, `i` and `u <name>` only for the named ones.
- `src/talk.rs`: talking to the user: questions, colours, paths with `~` (`show`), and the macros `warn!` for every warning, `fail!` for a program that failed while the others go on, `note!` for any other message and `done!` for a result, all of them also while bars are drawn.
- `src/text.rs`: the phrases that are always the same, each of 19 characters (a test counts them). A message is a short line with the names in it, then its phrases, each on a line of its own (PRD §8, Wording); `talk::told` prints an error that way.
- `src/path.rs`: the same command in another folder of `PATH`, said after an insert.
- `src/crew.rs`: several programs at once: threads look for releases (8) and download (4), the main thread gets their news and does all else, one program at a time. `insert` and `update` both work this way.
- `src/line.rs`: the lines that say what boy is doing: a bar for each download and the word for a slow step. Everything printed meanwhile goes through it.
- `src/stop.rs`: Ctrl+C: noted, then checked between steps and while reading or downloading, so the undo guard takes everything back.
- `src/apps.rs`: putting a desktop app into `/Applications` (PRD §6.5).
- `src/init.rs`: writing `<home>/init.sh` from the `[init]` tables of the installed programs (PRD §6.4).
- `src/from.rs`: where the version comes from: a GitHub tag or `[vers]`.
  - `src/from/github.rs`: public release links only, and the SHA-256 the release page shows, for a file without a checksum of the author.
- `src/page.rs`: a page and a jq query for one value in it (`json` or `text`, and `pick`), used by `[vers]` and `sums`.
- `src/vers.rs`: the `[vers]` table (PRD §6.2, Version from a site): a page and `form`, the named parts of a version for the links.
- `src/pick.rs`: jq queries, run by jaq (`jaq-core`, `jaq-std`, `jaq-json`).
- `src/http.rs`: shared HTTP.
  - `src/http/fake.rs`: a fake web for tests (compiled only into them): prepared answers, so whole commands run without the network.
- `src/sums.rs`: checks against a release's checksum file (SHA-256; SHA-1 for per-file `.sha1`), or a SHA-256 that a jq query reads out of a page (`sums = { json, pick }`).
- `src/pack.rs`: unpacking `.tar.gz`, `.tar.xz` and `.zip`, and copying an app out of a `.dmg` or a `.zip` (unpacked with `ditto -x -k`, which keeps the signature).
  - `src/pack/image.rs`: mounting a `.dmg` with `diskutil` or `hdiutil`, their time limits, and closing it again.
- `src/sync.rs`: the local registry copy, refreshed from this repository's archive by direct link, only when it changed (`defs/mark` holds its `ETag`).
- `src/undo.rs`: the undo guard: each step records how to take it back, and an early return takes them all back.
- `src/cmds.rs`, `src/cmds/`: the commands `insert`, `listed`, `remove`, `search`, `update`; `for_each` in `cmds.rs` does several names of one command.
  - `src/cmds/insert/bundle.rs`: the app side of `insert`: placing, recording and taking over an app, and keeping its release file in `pkgs/`.
- `defs/`: the registry, one TOML file per program.
- `docs/example.toml`: every key of a definition on a made-up program; a test reads it, so a new key goes there too.
- `install.sh`: the first install (POSIX sh), served raw from `main`; it is the only place that may touch a shell startup file, and only after the user says yes.

## Rules

- **No GitHub API and no tokens.** Versions come from the `releases/latest` redirect, files from `releases/download/<tag>/<file>`.
- **Nothing outside the boy home.** Archive entries, `path` values and symlinked commands must stay inside the package folder; boy never edits shell files or anything else on the system. The one exception is `kind = "app"`: the `.app` goes to `/Applications`, boy deletes only an app it recorded in `lock.toml`, and never replaces one it neither put there nor took over (a hand-installed app, same bundle id and Team ID as the release, after the user says yes; never one from Homebrew or the App Store).
- **boy answers for the whole program, traces included.** A program writes settings, caches and logs of its own under the user's home. The definition lists them in `[data]` (PRD §6.6) and `boy r` asks `move them to Trash? [y/N]` (default no, never without a terminal); with yes they go to `~/.Trash`, not deleted for good. That is the second exception to the rule above: only listed paths, only `~/...` with at least two components, no `..`, variables or `*`, symlinks never followed, and never without that yes.
- **Never leave half state.** Download into `temp/`, stage the release there, then move it into `pkgs/` in one rename; on any error `temp/`, `pkgs/`, `bins/` and `lock.toml` are left as they were.
- **One installer, no code per program:** a definition (tables `[main]`, `[init]`, `[data]`, `[vers]`, `[plat]`, read into one `Def` of the same shape) says everything about a program. `bins` lists the commands: a name (found next to `path`) or a pair `{ name = "path inside the package" }`. A version that is not a GitHub tag comes from `[vers]` (`json` or `text`, `pick` in jq, `form`), never from code for one program.
- **Symlinks in `bins/` are relative** (`../pkgs/<name>/<version>/...`), so the whole home folder can be moved (only a command inside an app is absolute).
- **Four-letter names** for folders and definition keys (`bins`, `pkgs`, `defs`, `temp`, `main`, `name`, `info`, `repo`, `tags`, `sums`, `site`, `vers`, `json`, `text`, `pick`, `form`, `plat`, `file`, `path`, `part`). Unknown keys in a definition: boy warns and leaves them out; a registry test fails on any, so `defs/` has none.
- **Curated registry:** every definition names its release files explicitly with `{version}` templates; no guessing. Without `[vers]` the version is a GitHub tag; `site` is the whole download link (`{version}`, `{part}`, `{file}`, the parts of `form`) when the files are not in the GitHub release, and required with `[vers]`.
- **Same length in one folder:** inside `src/`, all names in a folder (without `.rs`) have the same length: four letters in `src/`, `src/http/` and `src/defs/`, five in `src/pack/`, six in `src/from/`, `src/cmds/` and `src/cmds/insert/`.
- Unit tests live next to the code (`#[cfg(test)]`); tests that need the network are `#[ignore]`. A bug fix comes with a test.
- Error messages are lowercase, start with what went wrong, without `error:` or `boy:` (the first line is red, of a warning yellow), and say what to check. A result starts with a six-letter word (`insert`, `remove`, `update`, `repair`, `switch`, `accept`, `retain`, `create`, `failed`, `missed`).

## Workflow

- One Linear issue (OLE-*) per change, its own branch named after the issue, a pull request into `main`. Nothing is pushed to `main` directly.
- Commit messages and PR titles follow Conventional Commits (`feat:`, `fix:`, `chore:`...).
