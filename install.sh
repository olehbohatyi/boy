#!/bin/sh
# Install boy: curl -fsSL https://github.com/olehbohatyi/boy/raw/main/install.sh | sh
#
# Downloads the latest boy release by direct link (no GitHub API), checks it against
# SHA256SUMS, and lets that boy install itself into the boy home with `boy i boy`.
# The boy home is $BOY_HOME, else the one whose bins folder is on PATH, else ~/.boy: boy
# comes back to the programs it left there. When its bins are not on PATH yet, it offers to
# add one line to your shell startup file (`source` of <home>/init.sh, which sets PATH);
# the file is changed only when you answer yes.

set -eu

repo="olehbohatyi/boy"

# The boy home on PATH: a folder with an init.sh that boy wrote, next to its bins.
home_on_path() {
    (
        IFS=:
        set -f
        for dir in $PATH; do
            root=${dir%/bins}
            [ "$root" != "$dir" ] && [ -f "$root/init.sh" ] || continue
            case "$(head -n 1 "$root/init.sh")" in
                "# written by boy"*)
                    printf '%s' "$root"
                    break
                    ;;
            esac
        done
    )
}

home="${BOY_HOME:-$(home_on_path)}"
home="${home:-$HOME/.boy}"

# Each argument is a line. Like boy itself: names on a line of their own, and below it
# phrases of 19 characters.
say() { printf '%s\n' "$@" >&2; }
# An error: its first line is red on a terminal.
fail() {
    if [ -t 2 ] && [ -z "${NO_COLOR:-}" ]; then
        printf '\033[31m%s\033[0m\n' "$1" >&2
    else
        say "$1"
    fi
    shift
    [ $# -eq 0 ] || say "$@"
    exit 1
}

need() {
    command -v "$1" >/dev/null 2>&1 || fail "$1 is missing" "it is needed to run"
}

# A path with ~ for the user's home.
show() {
    case "$1" in
        "$HOME"/*) printf '%s/%s' '~' "${1#"$HOME"/}" ;;
        *) printf '%s' "$1" ;;
    esac
}

target() {
    [ "$(uname -s)" = Darwin ] || fail "this is $(uname -s)" "macOS only, for now"
    arch=$(uname -m)
    # A shell running under Rosetta reports x86_64 on Apple Silicon.
    if [ "$arch" = x86_64 ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || echo 0)" = 1 ]; then
        arch=arm64
    fi
    case "$arch" in
        x86_64) echo x86_64-apple-darwin ;;
        arm64 | aarch64) fail "this is Apple Silicon" "Intel only, for now" ;;
        *) fail "this is $arch" "Intel only, for now" ;;
    esac
}

# The latest tag, from the redirect of releases/latest.
latest_tag() {
    url=$(curl -fsS -o /dev/null -w '%{redirect_url}' "https://github.com/$repo/releases/latest") ||
        fail "no answer from github.com" "check your internet"
    tag=${url##*/tag/}
    [ -n "$url" ] && [ "$tag" != "$url" ] || fail "github.com/$repo" "there is no release" "please try it later"
    echo "$tag"
}

# Offer to add one line to the shell's startup file: the `source` line for init.sh, which
# also puts the bins folder on PATH. A release that does not write init.sh yet gets the
# PATH line instead, so the startup file never points at a file that is not there.
offer_startup() {
    # The shell knows it already.
    case ":$PATH:" in
        *":$home/bins:"*) return ;;
    esac
    case "$home" in
        "$HOME"/*) where="\$HOME/${home#"$HOME"/}" ;;
        *) where="$home" ;;
    esac
    if [ -f "$home/init.sh" ]; then
        line="source \"$where/init.sh\""
    else
        line="export PATH=\"$where/bins:\$PATH\""
    fi
    case "${SHELL:-}" in
        */zsh) rc="$HOME/.zshrc" ;;
        */bash) rc="$HOME/.bash_profile" ;;
        *) rc="" ;;
    esac

    # The line may be written in another way, such as `[ -f ... ] && . ...`: what counts is
    # that a line, not a comment, names the init.sh of this home. A terminal opened before
    # the line was added does not have it on PATH.
    named="${home#"$HOME"}/init.sh"
    if [ -n "$rc" ] && [ -f "$rc" ] &&
        grep -v '^[[:space:]]*#' "$rc" | grep -qF -e "$line" -e "$named"; then
        say "it is already there  $(show "$rc")" "open a new terminal"
        return
    fi

    answer=n
    # The script itself is usually on stdin (curl | sh), so ask on the terminal.
    # Both checks run in subshells: a failed redirect on a builtin would end this shell.
    if [ -n "$rc" ] && (: </dev/tty) 2>/dev/null; then
        printf '%s\nadd it to %s? [y/N] ' "$line" "$(show "$rc")" >&2
        answer=$( (read -r reply </dev/tty && printf '%s' "$reply") 2>/dev/null) || answer=n
    fi
    # Only a yes changes anything, as in boy itself.
    case "$answer" in
        y | Y | yes | YES | Yes)
            printf '\n# boy\n%s\n' "$line" >>"$rc"
            say "update $(show "$rc")" "open a new terminal"
            ;;
        *)
            say "your shell needs it" "$line"
            ;;
    esac
}

main() {
    need curl
    need tar
    need shasum
    need uname

    if [ -e "$home/bins/boy" ]; then
        say "$(show "$home/bins/boy")" "it is already there" "boy u boy to update"
        exit 0
    fi

    target=$(target)
    tag=$(latest_tag)
    version=${tag#v}
    file="boy-$version-$target.tar.gz"
    base="https://github.com/$repo/releases/download/$tag"

    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    trap 'exit 130' INT TERM # stop here; the EXIT trap still cleans up

    say "downloading boy $version"
    [ -n "${BOY_HOME:-}" ] || [ "$home" = "$HOME/.boy" ] || say "boy lives elsewhere  $(show "$home")"
    curl -fsSL -o "$tmp/$file" "$base/$file" || fail "cannot download $file" "check your internet"
    curl -fsSL -o "$tmp/SHA256SUMS" "$base/SHA256SUMS" || fail "cannot download SHA256SUMS" "check your internet"
    (cd "$tmp" && awk -v f="$file" '$2 == f || $2 == "*" f' SHA256SUMS | grep . | shasum -a 256 -c -s) ||
        fail "$file" "a checksum mismatch" "please try it later"
    tar -xzf "$tmp/$file" -C "$tmp" boy || fail "cannot unpack $file" "the file is damaged"

    # boy installs itself, so it is recorded in lock.toml like any other package.
    # Its own hint about the startup file is for an older install; this script asks below.
    BOY_HOME="$home" "$tmp/boy" i boy >/dev/null || fail "cannot insert boy" "see the lines above"
    "$home/bins/boy" >/dev/null || fail "$(show "$home/bins/boy")" "it refuses to start"
    say "insert boy $version"

    offer_startup
}

main "$@"
