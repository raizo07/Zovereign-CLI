#!/bin/sh
# Install the zovereign CLI from a signed GitHub release.
#
#   curl -fsSL https://raw.githubusercontent.com/raizo07/Zovereign-CLI/main/scripts/install-cli.sh | sh
#
# The release assets are authenticated with Sigstore: cosign verifies that the
# checksum manifest was produced by this repository's release workflow, and the
# binary is then checked against that manifest. Nothing is installed when either
# check fails.

set -eu

REPO_OWNER="raizo07"
REPO_NAME="Zovereign-CLI"
REPO="https://github.com/${REPO_OWNER}/${REPO_NAME}"
DEFAULT_DIR="${HOME}/.local/bin"

version=""
dest=""
base=""
verify=1
dry_run=0

usage() {
    cat <<EOF
Install the zovereign CLI from a signed release.

Usage: install-cli.sh [options]

  --version <tag>   Install a specific release (default: the latest release)
  --dir <path>      Install into this directory (default: ~/.local/bin)
  --base <url>      Fetch assets from this URL instead of the GitHub release
  --no-verify       Skip Sigstore verification (unsafe; testing and air-gaps only)
  --dry-run         Report what would happen without installing
  -h, --help        Show this message

Environment:
  ZOVEREIGN_RELEASE_BASE   Same as --base
EOF
}

die() {
    printf 'error: %s\n' "$1" >&2
    exit 1
}

note() {
    printf '%s\n' "$1"
}

while [ $# -gt 0 ]; do
    case "$1" in
        --version)
            [ $# -ge 2 ] || die "--version needs a value"
            version="$2"
            shift 2
            ;;
        --dir)
            [ $# -ge 2 ] || die "--dir needs a value"
            dest="$2"
            shift 2
            ;;
        --base)
            [ $# -ge 2 ] || die "--base needs a value"
            base="$2"
            shift 2
            ;;
        --no-verify)
            verify=0
            shift
            ;;
        --dry-run)
            dry_run=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            printf 'unknown option: %s\n\n' "$1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

if [ -z "$base" ] && [ -n "${ZOVEREIGN_RELEASE_BASE:-}" ]; then
    base="$ZOVEREIGN_RELEASE_BASE"
fi

command -v curl >/dev/null 2>&1 || die "curl is required"

# Allow plain HTTP only when a base URL was supplied, which is an explicit
# opt-in to a mirror (or a local fixture during tests).
proto="=https,file"
if [ -n "$base" ]; then
    proto="=https,file,http"
fi

case "$(uname -s)" in
    Darwin) os=darwin ;;
    Linux) os=linux ;;
    *) die "unsupported operating system: $(uname -s). Build from source instead." ;;
esac

case "$(uname -m)" in
    x86_64|amd64) arch=amd64 ;;
    arm64|aarch64) arch=arm64 ;;
    *) die "unsupported architecture: $(uname -m). Build from source instead." ;;
esac

asset="zovereign-${os}-${arch}"

if [ -z "$version" ]; then
    effective="$(curl -fsSL -o /dev/null -w '%{url_effective}' "${REPO}/releases/latest" || true)"
    version="${effective##*/}"
    case "$version" in
        v[0-9]*) ;;
        *) die "no published release found. Pass --version, or build from source." ;;
    esac
fi

if [ -z "$base" ]; then
    base="${REPO}/releases/download/${version}"
fi

note "Installing zovereign ${version} (${os}/${arch})"

workdir="$(mktemp -d)"
cleanup() { rm -rf "$workdir"; }
trap cleanup EXIT INT TERM

fetch() {
    curl -fsSL --proto "$proto" --proto-redir "$proto" --connect-timeout 20 --retry 3 \
        -o "$2" "$1" || die "download failed: $1"
}

note "Downloading ${asset}"
fetch "${base}/${asset}" "${workdir}/${asset}"
fetch "${base}/checksums.txt" "${workdir}/checksums.txt"

if [ "$verify" -eq 1 ]; then
    # Check the verifier first: a missing cosign must not be reported as a
    # download failure.
    command -v cosign >/dev/null 2>&1 || die \
        "cosign is required to verify the release. Install it (https://docs.sigstore.dev/cosign/installation/), or pass --no-verify if you obtained the checksum separately."
    fetch "${base}/checksums.txt.sigstore.json" "${workdir}/checksums.txt.sigstore.json"
    cosign verify-blob \
        --bundle "${workdir}/checksums.txt.sigstore.json" \
        --certificate-identity-regexp "^https://github\.com/${REPO_OWNER}/${REPO_NAME}/" \
        --certificate-oidc-issuer "https://token.actions.githubusercontent.com" \
        "${workdir}/checksums.txt" >/dev/null 2>&1 \
        || die "signature verification failed for ${version}; nothing was installed"
    note "Signature verified"
else
    note "WARNING: signature verification skipped (--no-verify)"
fi

expected="$(awk -v want="$asset" '$2 == want { print $1 }' "${workdir}/checksums.txt")"
[ -n "$expected" ] || die "checksums.txt has no entry for ${asset}"

if command -v sha256sum >/dev/null 2>&1; then
    actual="$(sha256sum "${workdir}/${asset}" | awk '{ print $1 }')"
elif command -v shasum >/dev/null 2>&1; then
    actual="$(shasum -a 256 "${workdir}/${asset}" | awk '{ print $1 }')"
else
    die "sha256sum or shasum is required"
fi

[ "$expected" = "$actual" ] || die "checksum mismatch for ${asset}; nothing was installed"
note "Checksum verified"

if [ -z "$dest" ]; then
    dest="$DEFAULT_DIR"
fi

if [ "$dry_run" -eq 1 ]; then
    note "Dry run: would install to ${dest}/zovereign"
    exit 0
fi

mkdir -p "$dest"
if command -v install >/dev/null 2>&1; then
    install -m 0755 "${workdir}/${asset}" "${dest}/zovereign"
else
    cp "${workdir}/${asset}" "${dest}/zovereign"
    chmod 0755 "${dest}/zovereign"
fi

note "Installed ${dest}/zovereign"
case ":${PATH}:" in
    *":${dest}:"*) ;;
    *) note "Add it to PATH: export PATH=\"${dest}:\$PATH\"" ;;
esac
"${dest}/zovereign" --version || die "the installed binary did not run"
