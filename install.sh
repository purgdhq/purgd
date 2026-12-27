#!/bin/sh
# Installs purgd for the current user, without sudo.
#   curl -fsSL https://raw.githubusercontent.com/purgdhq/purgd/main/install.sh | sh
# PURGD_VERSION picks a release (for example v0.1.0), PURGD_INSTALL_DIR the folder.
set -eu

repo="https://github.com/purgdhq/purgd"
dir="${PURGD_INSTALL_DIR:-$HOME/.local/bin}"
version="${PURGD_VERSION:-latest}"
shown_dir=$(printf '%s' "$dir" | sed "s|^$HOME|~|")

# The same look as purgd: colour and moving signs only in a terminal.
if [ -t 1 ] && [ -z "${NO_COLOR:-}" ]; then
    green='\033[32m' amber='\033[33m' red='\033[31m' dim='\033[2m' bold='\033[1m' off='\033[0m'
    fancy=1
else
    green='' amber='' red='' dim='' bold='' off=''
    fancy=0
fi

done_step() { printf "${green}✓${off}  %-22s ${dim}%s${off}\n" "$1" "$2"; }

hint() { # colour, label, command, sentence
    if [ "$fancy" = 1 ]; then
        printf "\n$1┃ ${bold}%s${off}\n$1┃${off} ${bold}%s${off}   ${dim}%s${off}\n" "$2" "$3" "$4"
    else
        printf "\n%s\n%s   %s\n" "$2" "$3" "$4"
    fi
}

fail() { # what went wrong, what to do
    printf "${red}✕${off}  %s\n" "$1"
    hint "$red" "Nothing was installed." "$2" "$3"
    exit 1
}

# Runs a command while a spinner turns next to the step.
during() { # label, command...
    label=$1
    shift
    if [ "$fancy" = 0 ]; then
        "$@"
        return
    fi
    printf '\033[?25l'
    "$@" &
    pid=$!
    while kill -0 "$pid" 2>/dev/null; do
        for frame in ⠋ ⠙ ⠹ ⠸ ⠼ ⠴ ⠦ ⠧ ⠇ ⠏; do
            kill -0 "$pid" 2>/dev/null || break
            printf "\r${green}%s${off}  %s" "$frame" "$label"
            sleep 0.08
        done
    done
    printf '\r\033[K\033[?25h'
    wait "$pid"
}

echo
[ "$(uname -s)" = Linux ] || fail "purgd runs on Linux only." "$repo" "See what's planned."
case "$(uname -m)" in
    x86_64 | amd64) arch=x86_64 ;;
    aarch64 | arm64) arch=aarch64 ;;
    *) fail "There is no build for $(uname -m) yet." "$repo#install" "You can build it from source." ;;
esac
command -v curl >/dev/null || fail "curl is needed to download purgd." "curl" "Install it, then run this again."
command -v sha256sum >/dev/null || fail "sha256sum is needed to check the download." "sha256sum" "Install coreutils, then run this again."
done_step "Found your system" "Linux, $arch"

if [ "$version" = latest ]; then
    base="${PURGD_BASE_URL:-$repo/releases/latest/download}"
else
    base="${PURGD_BASE_URL:-$repo/releases/download/$version}"
fi
file="purgd-$arch-linux.tar.gz"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
trap 'printf "\033[?25h"; exit 130' INT TERM

get() { curl -fsSL "$base/$file" -o "$tmp/$file" && curl -fsSL "$base/SHA256SUMS" -o "$tmp/SHA256SUMS"; }
during "Downloading purgd" get || fail "The download failed." "$repo/releases" "Check your connection, or download it there."
size=$(du -k "$tmp/$file" | cut -f1)
done_step "Downloaded purgd" "$((size / 1024)).$((size % 1024 * 10 / 1024)) MB"

# Only the line for this file, so a missing entry fails instead of passing.
(cd "$tmp" && grep " $file\$" SHA256SUMS | sha256sum -c --status) ||
    fail "The download doesn't match its checksum." "$repo/releases" "Try again later, or tell us in an issue."
done_step "Checked the download" "it matches its checksum"

tar -xzf "$tmp/$file" -C "$tmp" purgd
mkdir -p "$dir"
install -m 755 "$tmp/purgd" "$dir/purgd"
done_step "Installed" "$shown_dir/purgd"

printf "\n   ${dim}To uninstall, delete %s/purgd${off}\n" "$shown_dir"
case ":$PATH:" in
    *":$dir:"*) hint "$green" "Ready to look?" "purgd scan" "It only looks. Nothing changes until you say so." ;;
    *) hint "$amber" "$shown_dir isn't on your PATH yet." "$shown_dir/purgd scan" "Run it from there, or add the folder to your PATH." ;;
esac
echo
