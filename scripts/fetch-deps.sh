#!/usr/bin/env bash
#
# fetch-deps.sh — Download prebuilt libmpv binaries with optional SHA256 verification
#
# Usage:
#   ./scripts/fetch-deps.sh                              # auto-detect host platform
#   ./scripts/fetch-deps.sh android                      # all Android ABIs
#   ./scripts/fetch-deps.sh linux                        # Linux x86_64 + aarch64
#   ./scripts/fetch-deps.sh windows                      # Windows x86_64 + aarch64
#   ./scripts/fetch-deps.sh macos                        # macOS arm64 + x86_64
#   ./scripts/fetch-deps.sh ios                          # iOS arm64 + simulators
#   ./scripts/fetch-deps.sh all                          # everything
#   ./scripts/fetch-deps.sh linux --version v0.1.0 --verify
#
set -euo pipefail

REPO="${LIBMPV_REPO:-HemantKArya/libmpv-bins}"
VERSION="${LIBMPV_VERSION:-latest}"
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
OUT_DIR="${SCRIPT_DIR}/../third_party/mpv"
VERIFY=false
TARGET=""

while [ $# -gt 0 ]; do
  case "$1" in
    --repo)    REPO="$2"; shift 2 ;;
    --version) VERSION="$2"; shift 2 ;;
    --out-dir) OUT_DIR="$2"; shift 2 ;;
    --verify)  VERIFY=true; shift ;;
    -h|--help)
      sed -n '2,14p' "$0" | sed 's/^# \?//'
      exit 0
      ;;
    *)
      TARGET="$1"; shift ;;
  esac
done

if [ "$VERSION" = "latest" ]; then
  BASE_URL="https://github.com/${REPO}/releases/latest/download"
else
  BASE_URL="https://github.com/${REPO}/releases/download/${VERSION}"
fi

info() { echo "[✓] $*"; }
step() { echo "[→] $*"; }
err()  { echo "[✗] $*" >&2; exit 1; }

download() {
  local url="$1" dest="$2"
  if command -v curl >/dev/null 2>&1; then
    curl -fL --progress-bar -o "$dest" "$url"
  elif command -v wget >/dev/null 2>&1; then
    wget -q --show-progress -O "$dest" "$url"
  else
    err "Neither curl nor wget found."
  fi
}

CHECKSUMS_TMP=""
fetch_checksums() {
  CHECKSUMS_TMP="$(mktemp)"
  curl -fsSL "${BASE_URL}/SHA256SUMS.txt" -o "$CHECKSUMS_TMP" 2>/dev/null || rm -f "$CHECKSUMS_TMP"
}

verify_sha256() {
  local file="$1" archive="$2"
  [ -f "${CHECKSUMS_TMP:-}" ] || return 0
  local expected
  expected="$(grep "  ${archive}$" "$CHECKSUMS_TMP" | awk '{print $1}' || true)"
  [ -n "$expected" ] || return 0
  local actual
  if command -v sha256sum >/dev/null 2>&1; then
    actual="$(sha256sum "$file" | awk '{print $1}')"
  elif command -v shasum >/dev/null 2>&1; then
    actual="$(shasum -a 256 "$file" | awk '{print $1}')"
  else
    return 0
  fi
  if [ "$actual" != "$expected" ]; then
    err "SHA256 mismatch for ${archive}: expected ${expected}, got ${actual}"
  fi
  info "SHA256 verified for ${archive}"
}

fetch_archive() {
  local name="$1" dest_dir="$2"
  local archive="${name}.tar.gz"
  local url="${BASE_URL}/${archive}"
  local tmp
  tmp="$(mktemp "/tmp/${archive}.XXXXXX")"

  step "Downloading ${archive}..."
  if ! download "$url" "$tmp"; then
    rm -f "$tmp"
    err "Failed to download ${url}"
  fi
  verify_sha256 "$tmp" "$archive"

  if [ "$VERIFY" = true ] && [ -x "${SCRIPT_DIR}/verify-archive.sh" ]; then
    bash "${SCRIPT_DIR}/verify-archive.sh" "$tmp"
  fi

  step "Extracting to ${dest_dir}..."
  rm -rf "$dest_dir"
  mkdir -p "$dest_dir"
  tar -xzf "$tmp" -C "$dest_dir"
  rm -f "$tmp"
  echo "$VERSION" > "${dest_dir}/.version"
  info "${name} -> ${dest_dir}"
}

detect_platform() {
  case "$(uname -s)" in
    Linux*)               echo "linux" ;;
    Darwin*)              echo "macos" ;;
    MINGW*|MSYS*|CYGWIN*) echo "windows" ;;
    *) err "Unsupported host: $(uname -s)" ;;
  esac
}

[ -z "$TARGET" ] && TARGET="$(detect_platform)"
fetch_checksums
trap 'rm -f "${CHECKSUMS_TMP:-}"' EXIT

case "$TARGET" in
  android)
    for abi in arm64-v8a armeabi-v7a x86_64 x86; do
      fetch_archive "libmpv-android-${abi}" "${OUT_DIR}/android/${abi}"
    done
    ;;
  linux)
    for arch in x86_64 aarch64; do
      fetch_archive "libmpv-linux-${arch}" "${OUT_DIR}/linux/${arch}"
    done
    ;;
  windows)
    for arch in x86_64 aarch64; do
      fetch_archive "libmpv-windows-${arch}" "${OUT_DIR}/windows/${arch}"
    done
    ;;
  macos)
    for arch in arm64 x86_64; do
      fetch_archive "libmpv-macos-${arch}" "${OUT_DIR}/macos/${arch}"
    done
    ;;
  ios)
    fetch_archive "libmpv-ios-arm64" "${OUT_DIR}/ios/arm64"
    fetch_archive "libmpv-iossimulator-arm64" "${OUT_DIR}/iossimulator/arm64"
    fetch_archive "libmpv-iossimulator-x86_64" "${OUT_DIR}/iossimulator/x86_64"
    ;;
  all)
    "$0" android --repo "$REPO" --version "$VERSION" --out-dir "$OUT_DIR" $( [ "$VERIFY" = true ] && echo "--verify" )
    "$0" linux   --repo "$REPO" --version "$VERSION" --out-dir "$OUT_DIR" $( [ "$VERIFY" = true ] && echo "--verify" )
    "$0" windows --repo "$REPO" --version "$VERSION" --out-dir "$OUT_DIR" $( [ "$VERIFY" = true ] && echo "--verify" )
    "$0" macos   --repo "$REPO" --version "$VERSION" --out-dir "$OUT_DIR" $( [ "$VERIFY" = true ] && echo "--verify" )
    "$0" ios     --repo "$REPO" --version "$VERSION" --out-dir "$OUT_DIR" $( [ "$VERIFY" = true ] && echo "--verify" )
    ;;
  *)
    err "Unknown platform target: $TARGET (use android|linux|windows|macos|ios|all)"
    ;;
esac
