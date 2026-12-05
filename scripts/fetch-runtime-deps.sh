#!/usr/bin/env bash
set -euo pipefail

# Fetches prebuilt transcribe.cpp v0.5.2 libraries (macOS arm64 Metal / x86_64 CPU)
# into vendor/transcribe/lib/ and optionally fetches llama-server into vendor/llama/.

TRANSCRIBE_VERSION="0.5.2"
EXPECTED_HEADER_HASH="d550d6960224e260"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
TRANSCRIBE_DIR="${REPO_ROOT}/vendor/transcribe/lib"
LLAMA_DIR="${REPO_ROOT}/vendor/llama"
FETCH_LLAMA=0

usage() {
  cat <<'EOF'
Usage: scripts/fetch-runtime-deps.sh [options]

Options:
  --transcribe-dir <dir>   Target directory for transcribe.cpp dylibs (default: vendor/transcribe/lib)
  --llama-dir <dir>        Target directory for llama-server binary (default: vendor/llama)
  --with-llama             Also download the latest macOS llama-server binary from ggml-org/llama.cpp
  -h, --help               Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --transcribe-dir)
      TRANSCRIBE_DIR="$2"
      shift 2
      ;;
    --llama-dir)
      LLAMA_DIR="$2"
      shift 2
      ;;
    --with-llama)
      FETCH_LLAMA=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "[fetch-runtime-deps] Unknown option: $1" >&2
      usage >&2
      exit 1
      ;;
  esac
done

ARCH="$(uname -m)"
if [[ "${ARCH}" == "arm64" ]]; then
  TRANSCRIBE_SLUG="macos-arm64-metal"
  REQUIRED_DYLIBS=(
    "libtranscribe.dylib"
    "libggml.dylib"
    "libggml-base.dylib"
    "libggml-cpu.dylib"
    "libggml-metal.dylib"
  )
else
  TRANSCRIBE_SLUG="macos-x86_64-cpu"
  REQUIRED_DYLIBS=(
    "libtranscribe.dylib"
    "libggml.dylib"
    "libggml-base.dylib"
    "libggml-cpu.dylib"
  )
fi

TRANSCRIBE_URL="https://github.com/handy-computer/transcribe.cpp/releases/download/v${TRANSCRIBE_VERSION}/transcribe-native-${TRANSCRIBE_VERSION}-${TRANSCRIBE_SLUG}.tar.gz"

has_valid_transcribe() {
  local dir="$1"
  [[ -f "${dir}/contract.json" ]] || return 1
  grep -q "\"version\": \"${TRANSCRIBE_VERSION}\"" "${dir}/contract.json" || return 1
  grep -q "\"header_hash\": \"${EXPECTED_HEADER_HASH}\"" "${dir}/contract.json" || return 1
  for lib in "${REQUIRED_DYLIBS[@]}"; do
    [[ -f "${dir}/${lib}" ]] || return 1
  done
  return 0
}

verify_transcribe() {
  local dir="$1"
  for lib in "${REQUIRED_DYLIBS[@]}"; do
    local p="${dir}/${lib}"
    if [[ ! -f "${p}" ]]; then
      echo "[fetch-runtime-deps] ERROR: missing ${p}" >&2
      exit 1
    fi
    if ! file "${p}" | grep -q "${ARCH}"; then
      echo "[fetch-runtime-deps] ERROR: ${p} does not match architecture ${ARCH}" >&2
      exit 1
    fi
  done

  # Ensure relocatable @loader_path linkage (no machine-local paths)
  local otool_out
  otool_out="$(otool -L "${dir}/libtranscribe.dylib" | tail -n +2)"
  if ! echo "${otool_out}" | grep -q "@loader_path/libggml.dylib"; then
    echo "[fetch-runtime-deps] ERROR: libtranscribe.dylib missing @loader_path/libggml.dylib" >&2
    exit 1
  fi
  if echo "${otool_out}" | grep -qE "/Users/|/opt/homebrew/|/usr/local/"; then
    echo "[fetch-runtime-deps] ERROR: non-relocatable linkage detected in libtranscribe.dylib:" >&2
    echo "${otool_out}" >&2
    exit 1
  fi

  # Offline audit: libtranscribe.dylib must contain zero network symbols
  local net_syms
  net_syms="$(nm -u "${dir}/libtranscribe.dylib" | grep -iE "(^|[^a-z])(socket|connect|curl|http|nsurl|cfnetwork)" || true)"
  if [[ -n "${net_syms}" ]]; then
    echo "[fetch-runtime-deps] ERROR: unexpected network symbols in libtranscribe.dylib:" >&2
    echo "${net_syms}" >&2
    exit 1
  fi
}

fetch_transcribe() {
  mkdir -p "${TRANSCRIBE_DIR}"
  TRANSCRIBE_DIR="$(cd "${TRANSCRIBE_DIR}" && pwd)"

  if has_valid_transcribe "${TRANSCRIBE_DIR}"; then
    echo "[fetch-runtime-deps] transcribe.cpp v${TRANSCRIBE_VERSION} already verified at ${TRANSCRIBE_DIR}"
  else
    local tmp_dir
    tmp_dir="$(mktemp -d "${TMPDIR:-/tmp}/wrenkey-transcribe.XXXXXX")"
    trap 'rm -rf "${tmp_dir}"' RETURN
    local archive="${tmp_dir}/transcribe.tar.gz"

    echo "[fetch-runtime-deps] Downloading transcribe.cpp v${TRANSCRIBE_VERSION} (${TRANSCRIBE_SLUG})..."
    curl -fsSL "${TRANSCRIBE_URL}" -o "${archive}"
    tar -xzf "${archive}" -C "${tmp_dir}"

    local extracted="${tmp_dir}/transcribe-native-${TRANSCRIBE_SLUG}"
    if ! has_valid_transcribe "${extracted}"; then
      echo "[fetch-runtime-deps] ERROR: extracted archive failed contract validation" >&2
      exit 1
    fi

    cp -f "${extracted}"/*.dylib "${TRANSCRIBE_DIR}/"
    cp -f "${extracted}/contract.json" "${TRANSCRIBE_DIR}/"
    if [[ -d "${extracted}/licenses" ]]; then
      rm -rf "${TRANSCRIBE_DIR}/licenses"
      cp -R "${extracted}/licenses" "${TRANSCRIBE_DIR}/licenses"
    fi
    echo "[fetch-runtime-deps] Installed transcribe.cpp v${TRANSCRIBE_VERSION} into ${TRANSCRIBE_DIR}"
  fi

  verify_transcribe "${TRANSCRIBE_DIR}"
  echo "[fetch-runtime-deps] Verified ${ARCH} dylibs, @loader_path rpaths, and 0 network symbols."
}

fetch_llama() {
  mkdir -p "${LLAMA_DIR}"
  LLAMA_DIR="$(cd "${LLAMA_DIR}" && pwd)"

  if [[ -x "${LLAMA_DIR}/llama-server" ]]; then
    echo "[fetch-runtime-deps] llama-server already present at ${LLAMA_DIR}/llama-server"
    return 0
  fi

  local llama_arch="macos-arm64"
  if [[ "${ARCH}" != "arm64" ]]; then
    llama_arch="macos-x64"
  fi

  local auth_args=()
  if [[ -n "${GITHUB_TOKEN:-}" ]]; then
    auth_args=(-H "Authorization: Bearer ${GITHUB_TOKEN}")
  fi

  echo "[fetch-runtime-deps] Resolving latest ggml-org/llama.cpp release (${llama_arch})..."
  local asset_url
  asset_url="$(
    curl -fsSL "${auth_args[@]}" "https://api.github.com/repos/ggml-org/llama.cpp/releases?per_page=10" \
      | python3 -c "import json,sys
releases=json.load(sys.stdin)
suffix='bin-${llama_arch}'
url=''
for rel in releases if isinstance(releases, list) else []:
    for a in rel.get('assets', []):
        name=a.get('name', '')
        if suffix in name and (name.endswith('.tar.gz') or name.endswith('.zip')):
            url=a.get('browser_download_url', '')
            break
    if url:
        break
print(url)"
  )"

  if [[ -z "${asset_url}" ]]; then
    echo "[fetch-runtime-deps] ERROR: could not find llama.cpp asset for ${llama_arch}" >&2
    exit 1
  fi

  local tmp_dir
  tmp_dir="$(mktemp -d "${TMPDIR:-/tmp}/wrenkey-llama.XXXXXX")"
  trap 'rm -rf "${tmp_dir}"' RETURN
  local pkg="${tmp_dir}/llama-bin"

  echo "[fetch-runtime-deps] Downloading ${asset_url}..."
  curl -fsSL "${asset_url}" -o "${pkg}"
  if [[ "${asset_url}" == *.zip ]]; then
    unzip -qo "${pkg}" -d "${tmp_dir}/out"
  else
    mkdir -p "${tmp_dir}/out"
    tar -xzf "${pkg}" -C "${tmp_dir}/out"
  fi

  local server_bin
  server_bin="$(find "${tmp_dir}/out" -type f -name "llama-server" | head -n 1)"
  if [[ -z "${server_bin}" ]]; then
    echo "[fetch-runtime-deps] ERROR: llama-server binary not found inside archive" >&2
    exit 1
  fi

  local bin_dir
  bin_dir="$(dirname "${server_bin}")"
  cp -f "${server_bin}" "${LLAMA_DIR}/llama-server"
  chmod +x "${LLAMA_DIR}/llama-server"
  find "${bin_dir}" -maxdepth 1 \( -type f -o -type l \) -name "*.dylib" -exec cp -a {} "${LLAMA_DIR}/" \;
  echo "[fetch-runtime-deps] Installed llama-server into ${LLAMA_DIR}"
}

fetch_transcribe
if [[ "${FETCH_LLAMA}" -eq 1 ]]; then
  fetch_llama
fi
