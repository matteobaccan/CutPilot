#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# Copyright (c) 2026 Matteo Baccan
# https://github.com/matteobaccan/CutPilot

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

TARGET=""
UNIVERSAL=0
SKIP_TESTS=0
DIST=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --target)
      TARGET="${2:-}"
      shift 2
      ;;
    --universal)
      UNIVERSAL=1
      shift
      ;;
    --skip-tests)
      SKIP_TESTS=1
      shift
      ;;
    --dist)
      DIST=1
      shift
      ;;
    -h|--help)
      echo "Uso: $0 [--target <tripla>] [--universal] [--skip-tests] [--dist]"
      exit 0
      ;;
    *)
      echo "Opzione non riconosciuta: $1" >&2
      exit 1
      ;;
  esac
done

UNAME_S="$(uname -s)"
UNAME_M="$(uname -m)"

case "$UNAME_S" in
  Darwin) OS_NAME="macos" ;;
  Linux) OS_NAME="linux" ;;
  *) OS_NAME="$(echo "$UNAME_S" | tr '[:upper:]' '[:lower:]')" ;;
esac

case "$UNAME_M" in
  arm64|aarch64) ARCH_NAME="arm64" ;;
  x86_64|amd64) ARCH_NAME="x64" ;;
  *) ARCH_NAME="$UNAME_M" ;;
esac

if [[ "$SKIP_TESTS" -eq 0 ]]; then
  echo "==> Esecuzione cargo test..."
  cargo test
fi

BIN_PATH=""
if [[ "$UNIVERSAL" -eq 1 ]]; then
  if [[ "$OS_NAME" != "macos" ]]; then
    echo "L'opzione --universal è supportata solo su macOS" >&2
    exit 1
  fi
  echo "==> Compilazione binario universale macOS (aarch64 + x86_64)..."
  rustup target add aarch64-apple-darwin x86_64-apple-darwin >/dev/null 2>&1 || true
  cargo build --release --target aarch64-apple-darwin
  cargo build --release --target x86_64-apple-darwin
  mkdir -p target/universal-apple-darwin/release
  lipo -create \
    target/aarch64-apple-darwin/release/cutpilot \
    target/x86_64-apple-darwin/release/cutpilot \
    -output target/universal-apple-darwin/release/cutpilot
  BIN_PATH="$REPO_ROOT/target/universal-apple-darwin/release/cutpilot"
  ARCH_NAME="universal"
elif [[ -n "$TARGET" ]]; then
  echo "==> Compilazione release per target $TARGET..."
  cargo build --release --target "$TARGET"
  BIN_PATH="$REPO_ROOT/target/$TARGET/release/cutpilot"
  if [[ "$TARGET" == aarch64* ]]; then ARCH_NAME="arm64"; elif [[ "$TARGET" == x86_64* ]]; then ARCH_NAME="x64"; fi
else
  echo "==> Compilazione binario release..."
  cargo build --release
  BIN_PATH="$REPO_ROOT/target/release/cutpilot"
fi

if [[ ! -f "$BIN_PATH" ]]; then
  echo "Binario compilato non trovato in $BIN_PATH" >&2
  exit 1
fi
echo "Compilato: $BIN_PATH"

if [[ "$DIST" -eq 1 ]]; then
  PKG_NAME="cutpilot-${OS_NAME}-${ARCH_NAME}"
  STAGE_DIR="$REPO_ROOT/dist/$PKG_NAME"
  TAR_PATH="$REPO_ROOT/dist/${PKG_NAME}.tar.gz"
  rm -rf "$STAGE_DIR" "$TAR_PATH"
  mkdir -p "$STAGE_DIR"

  cp "$BIN_PATH" "$STAGE_DIR/cutpilot"
  chmod +x "$STAGE_DIR/cutpilot"
  cp "$REPO_ROOT/README.md" "$STAGE_DIR/"
  cp "$REPO_ROOT/LICENSE" "$STAGE_DIR/"
  cp "$REPO_ROOT/.env.example" "$STAGE_DIR/"
  if [[ -f "$REPO_ROOT/assets/branding/icon.png" ]]; then
    cp "$REPO_ROOT/assets/branding/icon.png" "$STAGE_DIR/icon.png"
  fi

  if [[ "$OS_NAME" == "macos" && -f "$REPO_ROOT/assets/branding/icon.png" ]] && command -v sips >/dev/null 2>&1 && command -v iconutil >/dev/null 2>&1; then
    ICONSET_DIR="$REPO_ROOT/dist/CutPilot.iconset"
    rm -rf "$ICONSET_DIR"
    mkdir -p "$ICONSET_DIR"
    for sz in 16 32 128 256 512; do
      sips -z "$sz" "$sz" "$REPO_ROOT/assets/branding/icon.png" --out "$ICONSET_DIR/icon_${sz}x${sz}.png" >/dev/null
      sz2=$((sz * 2))
      if [[ "$sz2" -le 512 ]]; then
        sips -z "$sz2" "$sz2" "$REPO_ROOT/assets/branding/icon.png" --out "$ICONSET_DIR/icon_${sz}x${sz}@2x.png" >/dev/null
      fi
    done
    iconutil -c icns "$ICONSET_DIR" -o "$STAGE_DIR/CutPilot.icns" || true
    rm -rf "$ICONSET_DIR"
  fi

  tar -czf "$TAR_PATH" -C "$REPO_ROOT/dist" "$PKG_NAME"
  rm -rf "$STAGE_DIR"
  echo "Pacchetto creato: $TAR_PATH"
fi
