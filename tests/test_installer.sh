#!/bin/sh
# Exercise scripts/install-cli.sh against a local fixture release.
#
# No network and no cosign are needed: the fixture is served over file://, and
# signature verification is skipped explicitly. A separate case asserts that the
# installer refuses to install when verification is required but cosign is absent.

set -eu

root="$(mktemp -d)"
trap 'rm -rf "$root"' EXIT INT TERM

installer="$(cd "$(dirname "$0")/.." && pwd)/scripts/install-cli.sh"
[ -f "$installer" ] || { echo "installer not found: $installer" >&2; exit 1; }

case "$(uname -s)" in
    Darwin) os=darwin ;;
    *) os=linux ;;
esac
case "$(uname -m)" in
    x86_64|amd64) arch=amd64 ;;
    *) arch=arm64 ;;
esac
asset="zovereign-${os}-${arch}"

failures=0
check() {
    if [ "$1" = "0" ]; then
        printf 'ok   %s\n' "$2"
    else
        printf 'FAIL %s\n' "$2" >&2
        failures=$((failures + 1))
    fi
}

fresh_release() {
    rm -rf "$root/release" "$root/bin"
    mkdir -p "$root/release" "$root/bin"
    printf '#!/bin/sh\necho "zovereign fixture 9.9.9"\n' > "$root/release/$asset"
    chmod 0755 "$root/release/$asset"
    ( cd "$root/release" && { sha256sum "$asset" 2>/dev/null || shasum -a 256 "$asset"; } > checksums.txt )
}

base="file://$root/release"

# 1. A verified fixture installs and runs.
fresh_release
if ZOVEREIGN_RELEASE_BASE="$base" sh "$installer" --version v9.9.9 --dir "$root/bin" --no-verify >"$root/log" 2>&1; then
    check 0 "installer succeeds for a matching checksum"
else
    check 1 "installer succeeds for a matching checksum"
    cat "$root/log" >&2
fi
[ -x "$root/bin/zovereign" ] && check 0 "binary is installed and executable" || check 1 "binary is installed and executable"
"$root/bin/zovereign" 2>/dev/null | grep -q "fixture" && check 0 "installed binary runs" || check 1 "installed binary runs"

# 2. A checksum mismatch installs nothing.
fresh_release
printf '0000000000000000000000000000000000000000000000000000000000000000  %s\n' "$asset" > "$root/release/checksums.txt"
printf '#!/bin/sh\necho tampered\n' > "$root/release/$asset"
if ZOVEREIGN_RELEASE_BASE="$base" sh "$installer" --version v9.9.9 --dir "$root/bin" --no-verify >"$root/log" 2>&1; then
    check 1 "checksum mismatch is rejected"
else
    check 0 "checksum mismatch is rejected"
fi
grep -q "checksum mismatch" "$root/log" && check 0 "mismatch is reported clearly" || check 1 "mismatch is reported clearly"
[ ! -e "$root/bin/zovereign" ] && check 0 "nothing was installed after a mismatch" || check 1 "nothing was installed after a mismatch"

# 3. --dry-run installs nothing.
fresh_release
if ZOVEREIGN_RELEASE_BASE="$base" sh "$installer" --version v9.9.9 --dir "$root/bin" --no-verify --dry-run >"$root/log" 2>&1; then
    check 0 "dry run succeeds"
else
    check 1 "dry run succeeds"
fi
[ ! -e "$root/bin/zovereign" ] && check 0 "dry run installs nothing" || check 1 "dry run installs nothing"

# 4. Verification cannot be silently skipped: without cosign it must refuse.
fresh_release
if command -v cosign >/dev/null 2>&1; then
    check 0 "verification required (cosign is present, refusing-not applicable)"
else
    if ZOVEREIGN_RELEASE_BASE="$base" sh "$installer" --version v9.9.9 --dir "$root/bin" >"$root/log" 2>&1; then
        check 1 "install without cosign is refused"
    else
        check 0 "install without cosign is refused"
    fi
    grep -q "cosign is required" "$root/log" && check 0 "the refusal explains the cosign requirement" || check 1 "the refusal explains the cosign requirement"
    [ ! -e "$root/bin/zovereign" ] && check 0 "nothing was installed without verification" || check 1 "nothing was installed without verification"
fi

# 5. An unsupported option is rejected.
if sh "$installer" --nonsense >"$root/log" 2>&1; then
    check 1 "unknown options are rejected"
else
    check 0 "unknown options are rejected"
fi

if [ "$failures" -ne 0 ]; then
    printf '%d installer check(s) failed\n' "$failures" >&2
    exit 1
fi
printf 'all installer checks passed\n'
