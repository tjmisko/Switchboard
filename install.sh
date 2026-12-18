#!/bin/sh
# Download a switchboard release, install it, start the daemon and offer to install hooks.
# Usage: curl -fsSL https://raw.githubusercontent.com/tjmisko/switchboard/main/install.sh | sh
# Flags go after `sh -s --`. --yes installs hooks for every detected harness without asking,
# --no-hooks skips them (SWITCHBOARD_HOOKS=yes|no does the same). Every other flag
# goes to scripts/install, e.g. --prefix DIR or --dry-run.
# --uninstall runs scripts/uninstall instead and passes it --purge, --dry-run and --prefix.
# --update is what `switchboard update` runs: no hooks, and nothing to do when the
# release is the installed one.
# SWITCHBOARD_VERSION picks a release (default latest). SWITCHBOARD_REPO and
# SWITCHBOARD_DOWNLOAD_URL override where it comes from.
set -eu

die() { echo "install.sh: $*" >&2; exit 1; }
note() { echo "install.sh: $*" >&2; }
# Progress lines match `switchboard setup --check`: a 4-column tag, then the text.
ok() { echo "${green}ok  $plain $*"; }
skip() { echo "${dim}skip$plain $*"; }
title() { printf '\n%s\n' "$bold$*$plain"; }
need() { command -v "$1" >/dev/null 2>&1 || die "needs $1"; }

# Color only on a terminal that wants it.
style() {
    bold='' dim='' green='' plain=''
    if [ -t 1 ] && [ -z "${NO_COLOR:-}" ] && [ "${TERM:-dumb}" != dumb ]; then
        bold=$(printf '\033[1m') dim=$(printf '\033[2m') green=$(printf '\033[32m') plain=$(printf '\033[0m')
    fi
}

detect() {
    os=$(uname -s)
    arch=$(uname -m)
    case $os in
    Linux)
        case $arch in
        x86_64 | amd64) target=x86_64-unknown-linux-gnu ;;
        aarch64 | arm64) target=aarch64-unknown-linux-gnu ;;
        *) die "no release for $os $arch; build from source: https://github.com/$repo" ;;
        esac
        ;;
    Darwin)
        # A shell under Rosetta reports x86_64 on Apple Silicon.
        if [ "$arch" = x86_64 ] && [ "$(sysctl -n hw.optional.arm64 2>/dev/null || true)" = 1 ]; then
            arch=arm64
        fi
        case $arch in
        arm64 | aarch64) target=aarch64-apple-darwin ;;
        x86_64) target=x86_64-apple-darwin ;;
        *) die "no release for $os $arch; build from source: https://github.com/$repo" ;;
        esac
        ;;
    *) die "unsupported OS: $os" ;;
    esac
}

download() {
    case $version in
    '') base=https://github.com/$repo/releases/latest/download ;;
    *[!0-9A-Za-z.+-]*) die "bad SWITCHBOARD_VERSION: $version" ;;
    *) base=https://github.com/$repo/releases/download/v$version ;;
    esac
    base=${SWITCHBOARD_DOWNLOAD_URL:-$base}

    need curl
    need tar
    need bash
    if command -v sha256sum >/dev/null 2>&1; then
        sha256() { sha256sum "$1" | cut -d' ' -f1; }
    elif command -v shasum >/dev/null 2>&1; then
        sha256() { shasum -a 256 "$1" | cut -d' ' -f1; }
    else
        die "needs sha256sum or shasum"
    fi

    name=switchboard-$target
    cache=${XDG_CACHE_HOME:-$HOME/.cache}/switchboard
    mkdir -p "$cache"
    tmp=$(mktemp -d "$cache/install.XXXXXX")
    trap 'rm -rf "$tmp"' EXIT
    trap 'exit 1' HUP INT TERM

    echo "${dim}downloading $base/$name.tar.gz$plain"
    curl -fsSL -o "$tmp/$name.tar.gz" "$base/$name.tar.gz" </dev/null || die "download failed: $base/$name.tar.gz"
    curl -fsSL -o "$tmp/SHA256SUMS" "$base/SHA256SUMS" </dev/null || die "download failed: $base/SHA256SUMS"

    want=$(awk -v f="$name.tar.gz" '$2 == f || $2 == "*" f { print $1; exit }' "$tmp/SHA256SUMS")
    [ -n "$want" ] || die "SHA256SUMS has no entry for $name.tar.gz"
    got=$(sha256 "$tmp/$name.tar.gz")
    [ "$got" = "$want" ] || die "checksum mismatch for $name.tar.gz: got $got, want $want"

    tar -xzf "$tmp/$name.tar.gz" -C "$tmp"
    dir=$tmp/$name
    [ -f "$dir/REVISION" ] || die "archive has no REVISION"
    revision=$(cat "$dir/REVISION")
    ok "Downloaded $name, checksum verified"
}

# The revision after the + in the installed `switchboard --version`.
installed_revision() {
    v=$("$prefix/bin/switchboard" --version </dev/null 2>/dev/null) || return 0
    case $v in
    *+*) echo "${v##*+}" ;;
    esac
}

install_release() {
    [ -x "$dir/scripts/install" ] || die "archive has no scripts/install"
    set -- --from "$dir" --revision "$revision" --no-next --restart "$@"
    if [ "$dry" = 1 ]; then
        bash "$dir/scripts/install" "$@" </dev/null
        return
    fi
    # Its step-by-step output matters only when it fails. Warnings go to stderr, which stays.
    if ! bash "$dir/scripts/install" "$@" </dev/null >"$tmp/install.log"; then
        cat "$tmp/install.log" >&2
        die "the install failed; see above"
    fi
    v=$("$prefix/bin/switchboard" --version </dev/null)
    ok "Installed $v in $prefix"
}

# Runs the installed copy of scripts/uninstall, else the one in the release archive.
# The flags it takes are --dry-run, --purge and --prefix.
uninstall_release() {
    installed=$prefix/share/switchboard/current/scripts/uninstall
    if [ -f "$installed" ]; then
        bash "$installed" "$@" </dev/null
        return
    fi
    note "no installed uninstaller at $installed; using the release's"
    detect
    download
    [ -f "$dir/scripts/uninstall" ] || die "the release has no scripts/uninstall"
    bash "$dir/scripts/uninstall" "$@" </dev/null
}

ask() {
    case $hooks in
    yes) return 0 ;;
    no) return 1 ;;
    esac
    [ "$tty" = 1 ] || return 1
    printf '%s [y/N] ' "$1" >/dev/tty
    answer=
    read -r answer </dev/tty || return 1
    case $answer in
    y | Y | yes | Yes | YES) return 0 ;;
    esac
    return 1
}

hook() {
    case $1 in
    claude | codex)
        command -v jq >/dev/null 2>&1 || { note "installing $1 hooks needs jq"; return 1; }
        [ -f "$2" ] || printf '{}\n' >"$2"
        ;;
    pi) mkdir -p "$2" ;;
    esac
    SWITCHBOARD_PREFIX=$prefix bash "$script" "$1" "$2" </dev/null
}

hooked() {
    case $1 in
    pi) [ -e "$2/switchboard.ts" ] ;;
    *) [ -f "$2" ] && grep -q switchboard-hook "$2" ;;
    esac
}

gui_login() { launchctl print "gui/$(id -u)" >/dev/null 2>&1; }

# macOS raises the exact terminal window only with the Accessibility grant, which only the
# user can give. The daemon asked for it when it started, which put Switchboard in the
# list, so this opens the list and waits for the switch. Switchboard works without it.
accessibility() {
    if ! gui_login; then
        skip "Accessibility: no desktop login; grant it from the desktop later, then run: $bin setup --check"
        return 0
    fi
    if "$bin" setup --wait-accessibility 5 >/dev/null 2>&1; then
        ok "Accessibility: already granted"
        return 0
    fi
    # macOS 27 renamed the pane.
    pane=Accessibility
    major=$(sw_vers -productVersion 2>/dev/null | cut -d. -f1)
    case $major in
    '' | *[!0-9]*) ;;
    *) [ "$major" -lt 27 ] || pane="Device Control and Data Access" ;;
    esac
    support="$HOME/Library/Application Support/switchboard"

    title "One switch to turn on"
    echo "Switchboard needs it to bring the right terminal window to the front."
    echo
    if [ -d "$support/Switchboard.app" ]; then
        echo "  Turn on ${bold}Switchboard$plain in the window that opens."
    else
        # Releases up to 0.2.1 have a bare launcher, whose old grant macOS cannot reset.
        echo "  Turn on ${bold}switchboard-launch$plain in the window that opens."
        echo "  If it is already on, select it and press -. If it is not listed, press +,"
        echo "  then Cmd+Shift+G, and paste: $support/switchboard-launch"
    fi
    echo
    echo "${dim}It is System Settings > Privacy & Security > $pane."
    echo "Waiting 2 minutes. You can also turn it on later.$plain"
    open "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility" </dev/null || true
    if "$bin" setup --wait-accessibility 120 >/dev/null 2>&1 </dev/null; then
        ok "Accessibility: granted"
        return 0
    fi
    skip "Accessibility: not granted yet; until it is, Switchboard raises the whole app, not the window"
}

finish() {
    bin=$prefix/bin/switchboard
    if [ "$(uname -s)" = Darwin ]; then
        accessibility
    fi
    title "Health check"
    "$bin" setup --check </dev/null || die "setup is not complete; fix the FAIL lines above, then run: $bin setup --check"
    url=$("$bin" setup --dashboard-url </dev/null || true)
    title "Switchboard is ready"
    if [ -n "$url" ]; then
        echo "Dashboard: $url"
        if [ "$update" = 0 ] && [ "$(uname -s)" = Darwin ] && gui_login; then
            open "$url" </dev/null || true
        fi
    fi
    if [ "$fresh_hooks" = 1 ]; then
        echo "Restart open agent sessions so they load the new hooks."
    fi
}

offer_hooks() {
    script=$prefix/share/switchboard/current/scripts/install-hooks.sh
    run=$script
    if [ "$prefix" != "$HOME/.local" ]; then
        run="SWITCHBOARD_PREFIX=$prefix $script"
    fi
    tty=0
    if [ "$hooks" = ask ] && (exec 3<>/dev/tty) 2>/dev/null; then
        tty=1
    fi
    later=
    found=0
    for harness in claude codex pi; do
        case $harness in
        claude) label="Claude Code" config=$HOME/.claude path=$HOME/.claude/settings.json ;;
        codex) label=Codex config=$HOME/.codex path=$HOME/.codex/hooks.json ;;
        pi) label=Pi config=$HOME/.pi path=$HOME/.pi/agent/extensions ;;
        esac
        [ -d "$config" ] || continue
        found=1
        if hooked "$harness" "$path"; then
            ok "$label hooks: already installed"
            continue
        fi
        if ask "Install Switchboard hooks for $label? This edits $path."; then
            if hook "$harness" "$path"; then
                fresh_hooks=1
                ok "$label hooks: installed"
                continue
            fi
            note "hooks for $label failed"
        fi
        later="$later
  $run $harness"
    done
    if [ "$found" = 0 ]; then
        later="
  $run claude
  $run codex
  $run pi"
    fi
    if [ -n "$later" ]; then
        case $hooks:$tty in
        no:*) skip "Skipped hooks; nothing in your configs was changed." ;;
        ask:0) skip "No terminal to ask on; nothing in your configs was changed." ;;
        esac
        if [ "$found" = 0 ]; then
            echo "No Claude Code, Codex or Pi config found."
        fi
        echo "To install hooks later, run:$later"
    fi
    if [ -d "${XDG_CONFIG_HOME:-$HOME/.config}/wezterm" ] || [ -f "$HOME/.wezterm.lua" ]; then
        echo "WezTerm (prints the Lua to add; edits nothing): $run wezterm"
    fi
}

main() {
    style
    repo=${SWITCHBOARD_REPO:-tjmisko/switchboard}
    version=${SWITCHBOARD_VERSION:-}
    version=${version#v}
    hooks=${SWITCHBOARD_HOOKS:-ask}
    case $hooks in
    ask | yes | no) ;;
    *) die "bad SWITCHBOARD_HOOKS: $hooks (ask, yes or no)" ;;
    esac

    uninstall=0
    update=0
    for arg do
        shift
        case $arg in
        --yes) hooks=yes; continue ;;
        --no-hooks) hooks=no; continue ;;
        --uninstall) uninstall=1; continue ;;
        --update) update=1; hooks=no; continue ;;
        esac
        set -- "$@" "$arg"
    done
    prefix=$HOME/.local
    dry=0
    prev=
    for arg do
        if [ "$prev" = --prefix ]; then
            prefix=$arg
        fi
        if [ "$arg" = --dry-run ]; then
            dry=1
        fi
        prev=$arg
    done
    case $prefix in
    /*) ;;
    *) prefix=$PWD/$prefix ;;
    esac

    if [ "$uninstall" = 1 ]; then
        uninstall_release "$@"
        return 0
    fi
    detect
    download
    if [ "$update" = 1 ] && [ "$(installed_revision)" = "$revision" ]; then
        ok "Switchboard is already up to date ($revision)"
        return 0
    fi
    install_release "$@"
    if [ "$dry" = 1 ]; then
        return 0
    fi
    fresh_hooks=0
    if [ "$update" = 0 ]; then
        offer_hooks
    fi
    finish
}

# Everything runs from main so `curl | sh` has read the whole script before it starts.
main "$@"
