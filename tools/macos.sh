#!/bin/bash
# Собирает .app и .dmg из уже собранного yamusic-rs (target/release/yamusic-rs).
# Значок .icns собирается из icons/app.svg (через sips; запасной вариант —
# packaging/icons/*.png). Подпись: Developer ID, если задан MACOS_SIGN_IDENTITY, иначе
# ad-hoc. Нотаризация включается, если задан MACOS_NOTARY_PROFILE (связка ключей нотаризации).
# Результат: target/macos/yamusic-rs-<arch>.dmg и target/macos/Yamusic-rs.app.
set -euo pipefail
cd "$(dirname "$0")/.."

VERSION=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
case "$(uname -m)" in
  arm64 | aarch64) ARCH=arm64 ;;
  x86_64) ARCH=x86_64 ;;
  *) echo "Неподдерживаемая архитектура: $(uname -m)" >&2; exit 1 ;;
esac

OUT=target/macos
APP="$OUT/Yamusic-rs.app"
BIN="${MACOS_BIN:-target/release/yamusic-rs}"

if [ ! -f "$BIN" ]; then
  echo "Нет $BIN — сначала cargo build --release" >&2
  exit 1
fi

rm -rf "$APP" "$OUT/dmg"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"

# Значок: .icns из iconset. Исходник 1024 — отрендеренный app.svg, если QuickLook смог;
# иначе берём готовые PNG из packaging/icons и растягиваем 256 до 512.
ICONSET="$OUT/AppIcon.iconset"
rm -rf "$ICONSET"
mkdir -p "$ICONSET"
TMP=$(mktemp -d)
trap 'rm -rf "$TMP" "$ICONSET"' EXIT
# qlmanage рисует SVG с белым непрозрачным фоном, а sips сохраняет прозрачность.
sips -s format png icons/app.svg --out "$TMP/app.svg.png" >/dev/null 2>&1 || true
SRC="$TMP/app.svg.png"
if [ -f "$SRC" ]; then
  sips -z 1024 1024 "$SRC" --out "$TMP/1024.png" >/dev/null
  for s in 16 32 64 128 256 512; do
    sips -z "$s" "$s" "$TMP/1024.png" --out "$TMP/${s}.png" >/dev/null
  done
else
  cp packaging/icons/16.png "$TMP/16.png"
  cp packaging/icons/32.png "$TMP/32.png"
  cp packaging/icons/64.png "$TMP/64.png"
  cp packaging/icons/128.png "$TMP/128.png"
  cp packaging/icons/256.png "$TMP/256.png"
  sips -z 512 512 "$TMP/256.png" --out "$TMP/512.png" >/dev/null
  cp "$TMP/512.png" "$TMP/1024.png"
fi
cp "$TMP/16.png"   "$ICONSET/icon_16x16.png"
cp "$TMP/32.png"   "$ICONSET/icon_16x16@2x.png"
cp "$TMP/32.png"   "$ICONSET/icon_32x32.png"
cp "$TMP/64.png"   "$ICONSET/icon_32x32@2x.png"
cp "$TMP/128.png"  "$ICONSET/icon_128x128.png"
cp "$TMP/256.png"  "$ICONSET/icon_128x128@2x.png"
cp "$TMP/256.png"  "$ICONSET/icon_256x256.png"
cp "$TMP/512.png"  "$ICONSET/icon_256x256@2x.png"
cp "$TMP/512.png"  "$ICONSET/icon_512x512.png"
cp "$TMP/1024.png" "$ICONSET/icon_512x512@2x.png"
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/AppIcon.icns"

cp "$BIN" "$APP/Contents/MacOS/yamusic-rs"
chmod 755 "$APP/Contents/MacOS/yamusic-rs"
sed "s/__VERSION__/$VERSION/g" packaging/macos/Info.plist > "$APP/Contents/Info.plist"

IDENTITY="${MACOS_SIGN_IDENTITY:-}"
if [ -n "$IDENTITY" ]; then
  codesign --force --options runtime --timestamp \
    --entitlements packaging/macos/entitlements.plist \
    --sign "$IDENTITY" "$APP"
else
  codesign --force --sign - "$APP"
fi
codesign --verify --deep --strict --verbose=2 "$APP"

# Нотаризация .app: zip → submit → staple.
if [ -n "${MACOS_NOTARY_PROFILE:-}" ]; then
  ditto -c -k --keepParent "$APP" "$OUT/Yamusic-rs.zip"
  xcrun notarytool submit "$OUT/Yamusic-rs.zip" --keychain-profile "$MACOS_NOTARY_PROFILE" --wait
  xcrun stapler staple "$APP"
fi

# DMG: приложение и ярлык на /Applications.
STAGE="$OUT/dmg"
mkdir -p "$STAGE"
cp -R "$APP" "$STAGE/"
ln -s /Applications "$STAGE/Applications"
DMG="$OUT/yamusic-rs-$ARCH.dmg"
hdiutil create -volname "Яндекс Музыка RS" -srcfolder "$STAGE" -ov -format UDZO "$DMG" >/dev/null
if [ -n "$IDENTITY" ]; then
  codesign --force --sign "$IDENTITY" --timestamp "$DMG"
fi
if [ -n "${MACOS_NOTARY_PROFILE:-}" ]; then
  xcrun notarytool submit "$DMG" --keychain-profile "$MACOS_NOTARY_PROFILE" --wait
  xcrun stapler staple "$DMG"
fi
shasum -a 256 "$DMG"
