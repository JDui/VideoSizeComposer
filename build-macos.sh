#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")" && pwd)"
cd "$ROOT"

for tool in ffmpeg ffprobe; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "$tool is required. Refusing to create a macOS app that cannot inspect or encode video." >&2
    exit 1
  fi
done

pnpm tauri build --bundles app
cargo build --manifest-path src-tauri/Cargo.toml --release --features custom-protocol --bin vsc

RELEASE_DIR="${CARGO_TARGET_DIR:-$ROOT/src-tauri/target}/release"
APP="$RELEASE_DIR/bundle/macos/VideoSize Composer.app"
MACOS_DIR="$APP/Contents/MacOS"
if [[ ! -d "$MACOS_DIR" ]]; then
  echo "macOS bundle was not created at: $APP" >&2
  exit 1
fi

cp "$(command -v ffmpeg)" "$MACOS_DIR/ffmpeg"
cp "$(command -v ffprobe)" "$MACOS_DIR/ffprobe"
cp "$RELEASE_DIR/vsc" "$MACOS_DIR/vsc"
mkdir -p "$APP/Contents/Resources/skills"
cp -R "$ROOT/skills/video-size-composer" "$APP/Contents/Resources/skills/"
chmod 755 "$MACOS_DIR/ffmpeg" "$MACOS_DIR/ffprobe" "$MACOS_DIR/vsc"
codesign --force --deep --sign - "$APP"

echo "macOS app with FFmpeg tools:"
echo "$APP"
