#!/usr/bin/env bash
set -eu

# ============================================================
# 配置
# ============================================================

REPO="chihqiang/reqlog"
RAW_INSTALL_URL="https://raw.githubusercontent.com/${REPO}/main/install.sh"
BIN_NAME="reqlog"
INSTALL_DIR="${REQLOG_INSTALL_DIR:-/usr/local/bin}"

# 要安装的版本，默认使用 latest 发布。
# 固定版本：export REQLOG_VERSION=v0.0.1
VERSION="${REQLOG_VERSION:-latest}"

if [ "$VERSION" = "latest" ]; then
  RELEASE_BASE="https://github.com/${REPO}/releases/latest/download"
else
  # 去掉前导 v，保持版本格式一致
  VER_STR="${VERSION#v}"
  RELEASE_BASE="https://github.com/${REPO}/releases/download/v${VER_STR}"
fi

# 允许完整覆盖下载基地址
DOWNLOAD_BASE="${REQLOG_DOWNLOAD_URL:-$RELEASE_BASE}"

# 是否跳过 SHA-256 校验，默认不跳过。
SKIP_CHECKSUM="${REQLOG_SKIP_CHECKSUM:-0}"

# ============================================================
# 工具函数
# ============================================================

usage() {
  cat <<USAGE
${BIN_NAME} installer for macOS.

Usage:
  curl -fsSL ${RAW_INSTALL_URL} | bash

Environment:
  REQLOG_VERSION           Version to install (e.g. v0.0.1). Default: latest release.
  REQLOG_INSTALL_DIR       Install directory. Default: /usr/local/bin
  REQLOG_DOWNLOAD_URL      Custom release asset base URL (overrides version auto-resolution).
  REQLOG_SKIP_CHECKSUM     Set to 1 to skip SHA-256 verification.

Examples:
  curl -fsSL ${RAW_INSTALL_URL} | sudo bash
  curl -fsSL ${RAW_INSTALL_URL} | REQLOG_VERSION=v0.0.1 bash
  curl -fsSL ${RAW_INSTALL_URL} | REQLOG_INSTALL_DIR="\$HOME/.local/bin" bash
USAGE
}

say() {
  printf '%s\n' "$*"
}

fail() {
  printf '%s install: %s\n' "$BIN_NAME" "$*" >&2
  exit 1
}

need_cmd() {
  command -v "$1" >/dev/null 2>&1 || fail "missing required command: $1"
}

download() {
  url="$1"
  out="$2"

  if command -v curl >/dev/null 2>&1; then
    # 标准输出是终端时显示进度条，否则静默下载
    if [ -t 1 ]; then
      curl -fSL# "$url" -o "$out"
    else
      curl -fsSL "$url" -o "$out"
    fi
  elif command -v wget >/dev/null 2>&1; then
    wget -q "$url" -O "$out"
  else
    fail "curl or wget is required"
  fi
}

detect_platform() {
  os="$(uname -s)"
  arch="$(uname -m)"

  case "$os" in
    Darwin) platform="apple-darwin" ;;
    *)      fail "unsupported OS: $os (${BIN_NAME} supports macOS only)" ;;
  esac

  case "$arch" in
    x86_64|amd64)  cpu="x86_64" ;;
    aarch64|arm64) cpu="aarch64" ;;
    *)             fail "unsupported CPU architecture: $arch" ;;
  esac

  printf '%s-%s' "$cpu" "$platform"
}

# 仅在目标目录不可写时使用 sudo。
resolve_sudo() {
  if [ -d "$INSTALL_DIR" ]; then
    if [ ! -w "$INSTALL_DIR" ] ||
      { [ -e "$INSTALL_DIR/$BIN_NAME" ] && [ ! -w "$INSTALL_DIR/$BIN_NAME" ]; }; then
      need_cmd sudo
      sudo_cmd="sudo"
    fi
  elif ! mkdir -p "$INSTALL_DIR" 2>/dev/null; then
    need_cmd sudo
    sudo mkdir -p "$INSTALL_DIR"
    sudo_cmd="sudo"
  fi
}

# 校验下载压缩包的 SHA-256。
# 校验文件缺失时，退化为只在 checksums.txt 中按文件名匹配。
verify_checksum() {
  archive_path="$1"
  archive_file="$(basename "$archive_path")"

  checksums_url="${DOWNLOAD_BASE}/checksums.txt"
  checksums_file="$(mktemp -t "${BIN_NAME}-shasums.XXXXXX" 2>/dev/null || mktemp "/tmp/${BIN_NAME}-shasums.XXXXXX")"

  if ! download "$checksums_url" "$checksums_file" 2>/dev/null; then
    rm -f "$checksums_file"
    say "  Warning: checksum file not available, skipping verification"
    return 0
  fi

  # 找到匹配条目：压缩包文件名在最后一列
  expected=$(grep -F "$archive_file" "$checksums_file" | awk '{print $1}' | head -1)
  rm -f "$checksums_file"

  if [ -z "$expected" ]; then
    say "  Warning: no checksum found for ${archive_file}, skipping verification"
    return 0
  fi

  # 检测平台对应的 sha256 工具
  if command -v sha256sum >/dev/null 2>&1; then
    actual=$(sha256sum "$archive_path" | awk '{print $1}')
  elif command -v shasum >/dev/null 2>&1; then
    actual=$(shasum -a 256 "$archive_path" | awk '{print $1}')
  elif command -v openssl >/dev/null 2>&1; then
    actual=$(openssl dgst -sha256 "$archive_path" | awk '{print $NF}')
  else
    say "  Warning: no sha256 tool found, skipping verification"
    return 0
  fi

  if [ "$expected" != "$actual" ]; then
    fail "checksum mismatch for ${archive_file} (expected ${expected}, got ${actual})"
  fi

  say "  Checksum verified (sha256)"
}

# ============================================================
# 主流程
# ============================================================

case "${1:-}" in
  -h|--help) usage; exit 0 ;;
esac

target="$(detect_platform)"
archive_name="${BIN_NAME}-${target}.tar.gz"
archive_url="${DOWNLOAD_BASE}/${archive_name}"

tmpdir="$(mktemp -d 2>/dev/null || mktemp -d -t "${BIN_NAME}-install")"
stage="$INSTALL_DIR/.${BIN_NAME}.$$"

# 用一个 trap 统一清理临时目录和暂存文件
trap 'rm -rf "$tmpdir"; rm -f "$stage" 2>/dev/null || true' EXIT INT TERM

say "Installing ${BIN_NAME} for ${target}"
say "  From: ${DOWNLOAD_BASE}"
say "  To:   ${INSTALL_DIR}/${BIN_NAME}"
if [ "$VERSION" != "latest" ]; then
  say "  Version: ${VERSION}"
fi
say ""

# --- 下载 ---
say "Downloading ${archive_name}..."
download "$archive_url" "$tmpdir/$archive_name"

# --- 校验和 ---
if [ "$SKIP_CHECKSUM" != "1" ]; then
  verify_checksum "$tmpdir/$archive_name"
fi

# --- 解压 ---
say "Extracting..."
need_cmd tar
tar xzf "$tmpdir/$archive_name" -C "$tmpdir" || fail "extraction failed (is gzip support available in tar?)"

# --- 安装 ---
sudo_cmd=""
resolve_sudo

$sudo_cmd cp "$tmpdir/$BIN_NAME" "$stage"
$sudo_cmd chmod 755 "$stage"
$sudo_cmd mv "$stage" "$INSTALL_DIR/$BIN_NAME"

say ""
say "Installed:"
"$INSTALL_DIR/$BIN_NAME" --version || true

# --- PATH 提示 ---
case ":$PATH:" in
  *":$INSTALL_DIR:"*) ;;
  *)
    say ""
    say "Add ${INSTALL_DIR} to PATH to run ${BIN_NAME} from any terminal."
    ;;
esac

say ""
say "Next steps:"
say "  ${BIN_NAME} init"
say "  ${BIN_NAME} tui --mode system"
