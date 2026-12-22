#!/bin/sh
# Install SpaceTerm Core on x86_64 Linux.
# Download install.sh from the desired tagged release, then run it with sh.
# Each published installer pins that release; --version selects another explicit version.
# Core lives in ~/.local/share/spaceterm/core and its launcher in ~/.local/bin.
# --uninstall retains user data. --no-modify-path leaves shell profiles unchanged.
# --linger enables systemd linger without prompting. Downloads must pass both their
# SHA-256 checksum and an Ed25519 signature before extraction or execution.

set -eu

# release:assemble fills these values for this release, including dry runs.
readonly RELEASE_KIND='@RELEASE_KIND@'
readonly DEFAULT_VERSION='@DEFAULT_VERSION@'
# packaging/update-trust.json owns these keys; assembly checks them before publishing.
readonly UPDATE_KEY_CURRENT='Q+8QfZljC7smEFokME81uRyVkpmPv/7VVWwtqkCcTdU='
readonly UPDATE_KEY_BACKUP='EprlnUGQNGvhtuT8fhIGmVMJpAm1rjGfgkmts2Beesk='

readonly RELEASES="https://github.com/sadiksaifi/SpaceTerm/releases"
readonly MINIMUM_GLIBC_MAJOR=2
readonly MINIMUM_GLIBC_MINOR=35
readonly PLATFORM=linux-x86_64
readonly CORE_EXECUTABLE=bin/spaceterm
readonly PROFILE_COMMENT="# Added by the SpaceTerm installer"

work=""

step() {
    printf '==> %s\n' "$1"
}

say() {
    printf '%s\n' "$1"
}

warn() {
    printf 'warning: %s\n' "$1" >&2
}

die() {
    printf 'error: %s\n' "$1" >&2
    exit 1
}

cleanup() {
    if [ -n "$work" ]; then
        rm -rf "$work"
    fi
}

usage_error() {
    die "$1. Options: --version VERSION, --uninstall, --no-modify-path, --linger"
}

download() {
    curl --fail --location --proto '=https' --tlsv1.2 "$@"
}

require_commands() {
    for command in "$@"; do
        command -v "$command" >/dev/null 2>&1 || die "required command not found: $command"
    done
}

# Prompts read /dev/tty, because `curl ... | sh` gives the script itself as standard input.
has_tty() {
    (: </dev/tty) 2>/dev/null
}

ask() {
    printf '%s [y/N] ' "$1" >/dev/tty
    answer=""
    IFS= read -r answer </dev/tty || true
    case "$answer" in
        y | Y | yes | Yes | YES) return 0 ;;
        *) return 1 ;;
    esac
}

# MAJOR.MINOR.PATCH with no leading zeros. Nine digits per part keep shell arithmetic exact.
valid_version() {
    printf '%s\n' "$1" | grep -Eq '^(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})$'
}

# Prints older, same or newer: how version $1 compares with version $2.
compare_versions() {
    saved_ifs="$IFS"
    IFS=.
    # shellcheck disable=SC2086 # Splitting on dots is the point.
    set -- $1 $2
    IFS="$saved_ifs"
    for _ in 1 2 3; do
        if [ "$1" -lt "$4" ]; then
            say older
            return
        elif [ "$1" -gt "$4" ]; then
            say newer
            return
        fi
        shift
    done
    say same
}

# Standard base64 of a raw 32-byte Ed25519 public key. Anything else is a placeholder.
valid_key() {
    printf '%s\n' "$1" | grep -Eq '^[A-Za-z0-9+/]{42}[AEIMQUYcgkosw048]=$'
}

require_prepared() {
    case "$RELEASE_KIND" in
        release) ;;
        dry-run) warn "this installer comes from a dry run and trusts only its test signing key" ;;
        *) die "this installer was not prepared by a release; download install.sh from $RELEASES" ;;
    esac
    valid_version "$DEFAULT_VERSION" || die "this installer has no pinned release version"
    if ! valid_key "$UPDATE_KEY_CURRENT" || ! valid_key "$UPDATE_KEY_BACKUP"; then
        die "this installer has placeholder update keys; download install.sh from $RELEASES"
    fi
}

require_linux() {
    [ "$(uname -s)" = Linux ] || die "this installer requires Linux; on macOS use the notarized DMG or Homebrew cask"
}

require_supported_host() {
    [ "$(uname -m)" = x86_64 ] || die "SpaceTerm Core requires an x86_64 computer"
    # musl and other C libraries do not answer, so they are refused with old glibc releases.
    glibc="$(getconf GNU_LIBC_VERSION 2>/dev/null || true)"
    case "$glibc" in
        "glibc "[0-9]*.[0-9]*) glibc="${glibc#glibc }" ;;
        *) die "SpaceTerm Core requires glibc $MINIMUM_GLIBC_MAJOR.$MINIMUM_GLIBC_MINOR or newer" ;;
    esac
    major="${glibc%%.*}"
    minor="${glibc#*.}"
    minor="${minor%%.*}"
    if [ "$major" -lt "$MINIMUM_GLIBC_MAJOR" ] \
        || { [ "$major" -eq "$MINIMUM_GLIBC_MAJOR" ] && [ "$minor" -lt "$MINIMUM_GLIBC_MINOR" ]; }; then
        die "SpaceTerm Core requires glibc $MINIMUM_GLIBC_MAJOR.$MINIMUM_GLIBC_MINOR or newer"
    fi
}

require_home() {
    case "${HOME:-}" in
        /*) ;;
        *) die "an absolute HOME is required" ;;
    esac
    core_data="$HOME/.local/share/spaceterm/core"
    bin_dir="$HOME/.local/bin"
}

file_sha256() {
    sha256sum "$1" | cut -d ' ' -f 1
}

# Prints the first value of a string field in a JSON document, such as build.json.
json_field() {
    sed -n "s/.*\"$1\"[[:space:]]*:[[:space:]]*\"\([^\"]*\)\".*/\1/p" | head -n 1
}

# Downloads the checksums from the tagged release of the requested or pinned version.
find_release() {
    work="$(mktemp -d "${TMPDIR:-/tmp}/spaceterm-install.XXXXXX")"
    version="${requested_version:-$DEFAULT_VERSION}"
    step "Finding SpaceTerm Core $version"
    download --silent --show-error "$RELEASES/download/v$version/SHA256SUMS" --output "$work/SHA256SUMS" \
        || die "could not download the release checksums"
}

# Downloads release asset $1 into the work directory and checks it against SHA256SUMS.
fetch() {
    pattern="$(printf '%s' "$1" | sed 's/\./\\./g')"
    entry="$(grep -E "^[0-9a-f]{64}  $pattern\$" "$work/SHA256SUMS")" \
        || die "the release checksums do not list $1"
    if [ "${2:-}" = quiet ]; then
        download --silent --show-error "$RELEASES/download/v$version/$1" --output "$work/$1" \
            || die "could not download $1"
    else
        download --progress-bar "$RELEASES/download/v$version/$1" --output "$work/$1" \
            || die "could not download $1"
    fi
    [ "$(file_sha256 "$work/$1")" = "${entry%%  *}" ] || die "$1 does not match its published checksum"
}

# Verifies file $1 against its raw 64-byte Ed25519 signature $2 under the current or the backup
# key. openssl reads the key as DER: the fixed Ed25519 SubjectPublicKeyInfo prefix, then the key.
verify_signature() {
    [ "$(wc -c <"$2" | tr -d ' ')" = 64 ] || die "$(basename "$1") has a malformed signature"
    for key in "$UPDATE_KEY_CURRENT" "$UPDATE_KEY_BACKUP"; do
        valid_key "$key" || continue
        {
            printf '\060\052\060\005\006\003\053\145\160\003\041\000'
            printf '%s\n' "$key" | openssl base64 -d -A
        } >"$work/key.der"
        if openssl pkeyutl -verify -pubin -keyform DER -inkey "$work/key.der" -rawin \
            -in "$1" -sigfile "$2" >/dev/null 2>&1; then
            return
        fi
    done
    die "$(basename "$1") does not carry a valid SpaceTerm signature"
}

# Prints the newest installed SpaceTerm Core version, or nothing. Each version lives in its own
# installations/<sha256> directory beside the others.
installed_core_version() {
    newest=""
    for build in "$core_data"/installations/*/build.json; do
        [ -f "$build" ] || continue
        digest="$(basename "$(dirname "$build")")"
        [ "${#digest}" -eq 64 ] || continue
        case "$digest" in *[!0-9a-f]*) continue ;; esac
        found="$(json_field version <"$build")"
        valid_version "$found" || die "the installed SpaceTerm Core version could not be read"
        if [ -z "$newest" ] || [ "$(compare_versions "$found" "$newest")" = newer ]; then
            newest="$found"
        fi
    done
    printf '%s' "$newest"
}

# Refuses a downgrade from installed version $1 to version $2. Prints install or skip.
plan_core() {
    if [ -z "$1" ]; then
        say install
        return
    fi
    case "$(compare_versions "$2" "$1")" in
        newer) say install ;;
        same) say skip ;;
        older) die "SpaceTerm Core $1 is installed, which is newer than $2; the installer never downgrades" ;;
    esac
}

install_core() {
    archive="spaceterm-core-$version-$PLATFORM.tar.gz"
    step "Downloading SpaceTerm Core $version"
    fetch "$archive"
    fetch "$archive.sig" quiet
    verify_signature "$work/$archive" "$work/$archive.sig"
    # Refuse links and parent paths before extraction. SpaceTerm Core verifies the complete
    # signed layout again before it retains the installation.
    tar -tzf "$work/$archive" >"$work/members" 2>/dev/null || die "could not read $archive"
    if grep -Ev '^core(/|$)' "$work/members" >/dev/null \
        || grep -E '(^|/)\.\.?(/|$)' "$work/members" >/dev/null; then
        die "$archive has an invalid layout"
    fi
    tar -tvzf "$work/$archive" >"$work/kinds" 2>/dev/null || die "could not read $archive"
    if cut -c 1 "$work/kinds" | grep -Ev '^[-d]$' >/dev/null; then
        die "$archive must contain only files and directories"
    fi
    mkdir "$work/runtime"
    tar -xzf "$work/$archive" -C "$work/runtime" 2>/dev/null || die "could not unpack $archive"
    runtime="$work/runtime/core"
    [ -f "$runtime/build.json" ] || die "$archive has no build document"
    [ "$(json_field identity <"$runtime/build.json")" = spaceterm ] \
        && [ "$(json_field version <"$runtime/build.json")" = "$version" ] \
        || die "$archive does not hold the SpaceTerm Core $version release"
    # The Update Floor: the oldest version that updates directly to this release.
    floor="$(json_field floor <"$runtime/build.json")"
    valid_version "$floor" || die "$archive names no valid Update Floor"
    if [ -n "$core_running" ] && [ "$(compare_versions "$core_running" "$floor")" = older ]; then
        die "SpaceTerm Core $core_running is older than $floor, the oldest version that updates directly to SpaceTerm Core $version; install SpaceTerm Core $floor first with --version $floor"
    fi
    executable="$runtime/$CORE_EXECUTABLE"
    [ -f "$executable" ] && [ -x "$executable" ] || die "$archive has no SpaceTerm Core executable"
    cp "$work/$archive" "$runtime/artifact.tar.gz"
    cp "$work/$archive.sig" "$runtime/artifact.sig"
    step "Installing SpaceTerm Core $version"
    # Every Core command takes --machine local regardless of SPACETERM_MACHINE.
    "$executable" --machine local internal retain "$runtime" || die "SpaceTerm Core $version could not be installed"
}

# Resolves the installed SpaceTerm Core executable through its launcher, or through the service
# record when another tool owns the launcher path. Sets core_installed to the executable or "".
locate_installed_core() {
    core_installed=""
    root="$core_data"
    launcher="$bin_dir/spaceterm"
    runtime=""
    if [ -L "$launcher" ]; then
        linked="$(readlink "$launcher")"
        case "$linked" in
            "$root/installations/"*/"$CORE_EXECUTABLE") runtime="${linked%/"$CORE_EXECUTABLE"}" ;;
        esac
    fi
    if [ -z "$runtime" ] && [ -f "$root/service.json" ] && [ ! -L "$root/service.json" ]; then
        digest="$(json_field installation <"$root/service.json")"
        [ "${#digest}" -eq 64 ] || die "the SpaceTerm Core service record could not be read"
        runtime="$root/installations/$digest"
    fi
    [ -n "$runtime" ] || return 0
    digest="$(basename "$runtime")"
    [ "${#digest}" -eq 64 ] || die "the spaceterm launcher is unmanaged"
    case "$digest" in *[!0-9a-f]*) die "the spaceterm launcher is unmanaged" ;; esac
    for directory in "$HOME/.local" "$HOME/.local/share" "${root%/core}" "$root" "$root/installations" "$runtime"; do
        [ ! -L "$directory" ] || die "the SpaceTerm Core installation has unsafe links"
    done
    executable="$runtime"
    rest="$CORE_EXECUTABLE"
    while [ -n "$rest" ]; do
        executable="$executable/${rest%%/*}"
        [ ! -L "$executable" ] || die "the SpaceTerm Core installation has unsafe links"
        case "$rest" in */*) rest="${rest#*/}" ;; *) rest="" ;; esac
    done
    [ -f "$executable" ] && [ -x "$executable" ] || die "the installed SpaceTerm Core executable is missing"
    core_installed="$executable"
}

# Sets core_running to the version of the installation the SpaceTerm Core service record approves,
# the one that runs or starts next, or to "" when no SpaceTerm Core is registered. The launcher
# is not consulted: an activation that could not replace it leaves it naming another
# installation, possibly a pruned one. A Pending Version beside the approved one has not run, so
# it never meets an Update Floor.
running_core_version() {
    core_running=""
    record="$core_data/service.json"
    [ -e "$record" ] || [ -L "$record" ] || return 0
    unreadable="the SpaceTerm Core service record could not be read"
    [ -f "$record" ] && [ ! -L "$record" ] || die "$unreadable"
    digest="$(json_field installation <"$record")"
    [ "${#digest}" -eq 64 ] || die "$unreadable"
    case "$digest" in *[!0-9a-f]*) die "$unreadable" ;; esac
    approved="$core_data/installations/$digest"
    [ -f "$approved/build.json" ] || die "the SpaceTerm Core installation the service record approves is missing"
    core_running="$(json_field version <"$approved/build.json")"
    valid_version "$core_running" || die "the running SpaceTerm Core version could not be read"
}

uninstall_core() {
    locate_installed_core
    if [ -z "$core_installed" ]; then
        step "SpaceTerm Core is already uninstalled"
        return
    fi
    status=0
    preview="$("$core_installed" --machine local uninstall)" || status=$?
    case "$status" in
        0)
            say "$preview"
            return
            ;;
        3) ;;
        *)
            say "$preview"
            die "SpaceTerm Core could not be uninstalled"
            ;;
    esac
    token="$(printf '%s\n' "$preview" | sed -n 's/.*--confirm \(c1-[0-9a-f]\{1,\}\).*/\1/p' | head -n 1)"
    [ -n "$token" ] || die "the uninstall preview has no confirmation token"
    if ! has_tty; then
        say "$preview"
        die "no terminal is attached to confirm; review the preview, then run: spaceterm uninstall --confirm $token"
    fi
    printf '%s\n' "$preview" | sed -n '1p' >/dev/tty
    ask "Uninstall SpaceTerm Core?" || die "uninstall cancelled"
    "$core_installed" --machine local uninstall --confirm "$token" || die "SpaceTerm Core could not be uninstalled"
}

# Without linger, systemd stops the account's SpaceTerm Core at logout.
offer_linger() {
    command -v loginctl >/dev/null 2>&1 || {
        say "This computer has no systemd login manager, so SpaceTerm Core stops when you log out."
        return
    }
    uid="$(id -u)"
    [ "$(loginctl show-user "$uid" --property=Linger --value 2>/dev/null || true)" != yes ] || return 0
    if [ "$linger" = false ]; then
        if ! has_tty; then
            say "No terminal is attached, so the installer did not ask to keep SpaceTerm Core running after you log out. Run the installer again with --linger to keep it running."
            return
        fi
        if ! ask "Keep SpaceTerm Core running after you log out? This runs sudo loginctl enable-linger."; then
            say "SpaceTerm Core stops when you log out. Run the installer again with --linger to keep it running."
            return
        fi
    fi
    step "Keeping SpaceTerm Core running after you log out"
    if has_tty; then
        # sudo asks for the password on the terminal itself.
        sudo loginctl enable-linger "$uid" || die "could not keep SpaceTerm Core running after you log out"
    else
        sudo -n loginctl enable-linger "$uid" </dev/null \
            || die "could not keep SpaceTerm Core running after you log out: sudo needs a terminal to ask for your password"
    fi
}

# Adds ~/.local/bin to the profile of the login shell, once.
modify_path() {
    case ":${PATH:-}:" in
        *":$bin_dir:"*) return ;;
    esac
    advice="Add $bin_dir to PATH to run spaceterm from a terminal."
    if [ "$modify_path" = false ]; then
        say "$advice"
        return
    fi
    # shellcheck disable=SC2016 # The profile expands $HOME and $PATH when the shell starts.
    line='export PATH="$HOME/.local/bin:$PATH"'
    case "$(basename "${SHELL:-}")" in
        zsh) profile="${ZDOTDIR:-$HOME}/.zshrc" ;;
        bash) profile="$HOME/.bashrc" ;;
        fish)
            profile="${XDG_CONFIG_HOME:-$HOME/.config}/fish/conf.d/spaceterm.fish"
            # shellcheck disable=SC2016 # fish expands $HOME when it starts.
            line='fish_add_path --path $HOME/.local/bin'
            ;;
        *)
            say "$advice"
            return
            ;;
    esac
    if [ -f "$profile" ] && grep -qxF "$line" "$profile"; then
        return
    fi
    mkdir -p "$(dirname "$profile")" || die "could not create the directory of $profile"
    if [ -s "$profile" ]; then
        printf '\n' >>"$profile" || die "could not write $profile"
    fi
    printf '%s\n%s\n' "$PROFILE_COMMENT" "$line" >>"$profile" || die "could not write $profile"
    say "Added $bin_dir to PATH in $profile. Open a new terminal to run spaceterm."
}

uninstall() {
    require_linux
    require_home
    uninstall_core
}

install() {
    require_linux
    require_prepared
    require_supported_host
    require_home
    require_commands curl tar gzip sed grep mktemp sha256sum openssl readlink

    core_before="$(installed_core_version)"
    running_core_version
    find_release
    core_plan="$(plan_core "$core_before" "$version")"
    if [ "$core_plan" = install ]; then
        install_core
    else
        step "SpaceTerm Core $version is already installed"
    fi
    offer_linger
    modify_path

    if [ -z "$core_before" ]; then
        say "Run spaceterm setup to start SpaceTerm Core."
    elif [ "$core_plan" = install ]; then
        say "SpaceTerm Core $version is installed beside SpaceTerm Core $core_before. A running SpaceTerm Core keeps its version until it restarts."
    fi
}

trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

requested_version=""
remove=false
modify_path=true
linger=false
while [ "$#" -gt 0 ]; do
    case "$1" in
        --version)
            [ "$#" -ge 2 ] || usage_error "--version takes a version, such as 1.4.0"
            valid_version "$2" || usage_error "--version takes a version, such as 1.4.0"
            requested_version="$2"
            shift
            ;;
        --uninstall) remove=true ;;
        --no-modify-path) modify_path=false ;;
        --linger) linger=true ;;
        *) usage_error "unknown option: $1" ;;
    esac
    shift
done

if [ "$remove" = true ]; then
    [ -z "$requested_version" ] && [ "$modify_path" = true ] && [ "$linger" = false ] \
        || usage_error "--uninstall takes no other options"
    uninstall
else
    install
fi
