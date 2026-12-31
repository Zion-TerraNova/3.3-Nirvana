#!/usr/bin/env bash
# make-icons.sh — ikony klienta z kanonického loga 3.3 (D-021, canon 2026-11-17).
#
#   bash scripts/make-icons.sh
#
# Vstupy (dva kanony, každý na jinou věc):
#   design/brand/favicon-kanon/exports/zion-33-1024.png
#     → **čtvercový emblém** = ikona appky, tray, favicon (schváleno 2026-11-17)
#   design/brand/logo-kanon/ZION_3_3_LOGO_KANON_MASTER.png
#     → horizontální lockup; z něj se bere levý emblém pro hero v UI
#
# Výstup: build/icon.png 1024², build/icon.icns, build/icon.ico,
#         build/trayTemplate.png/@2x (mono template pro macOS menu bar),
#         src/renderer/assets/logo-mark.webp (hero), logo-favicon.webp (hlavička)
#
# Pravidlo balíčku favicony: **negenerovat znovu** — kopírují se hotové exporty.
# Když favicon kánon chybí, skript spadne (radši žádná ikona než jiná kresba).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
REPO="$(cd "$ROOT/../.." && pwd)"
CANON="$REPO/design/brand/logo-kanon"
MASTER="$CANON/ZION_3_3_LOGO_KANON_MASTER.png"
MANIFEST="$CANON/manifest.json"
FAV="$REPO/design/brand/favicon-kanon"
FAV_MANIFEST="$FAV/manifest.json"
FAV_ICON="$FAV/exports/zion-33-1024.png"
FAV_512="$FAV/exports/zion-33-512.png"
OUT="$ROOT/build"
BG="#0A1824"   # inkoust z masteru (vzorek rohu)

command -v magick >/dev/null || { echo "chybí ImageMagick (brew install imagemagick)" >&2; exit 1; }
[ -f "$MASTER" ] || { echo "chybí kanonické logo: $MASTER" >&2; exit 1; }

# Favicon kánon: master i export 1024 musí sedět na manifest (jinak stop).
[ -f "$FAV_ICON" ] || { echo "chybí favicon kánon: $FAV_ICON" >&2; exit 1; }
if [ -f "$FAV_MANIFEST" ]; then
  FAV_EXPECTED="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["master_sha256"])' "$FAV_MANIFEST")"
  FAV_ACTUAL="$(shasum -a 256 "$FAV/ZION_33_FAVICON_KANON_MASTER.png" | awk '{print $1}')"
  if [ "$FAV_EXPECTED" != "$FAV_ACTUAL" ]; then
    echo "SHA256 favicon masteru nesedí — neexportuji." >&2
    exit 1
  fi
fi

# Ověření masteru proti manifestu (nikdy neexportuj z jiné varianty).
if [ -f "$MANIFEST" ]; then
  EXPECTED="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["sha256"])' "$MANIFEST")"
  ACTUAL="$(shasum -a 256 "$MASTER" | awk '{print $1}')"
  if [ "$EXPECTED" != "$ACTUAL" ]; then
    echo "SHA256 masteru nesedí s manifestem — neexportuji." >&2
    echo "  expected $EXPECTED" >&2
    echo "  actual   $ACTUAL" >&2
    exit 1
  fi
fi

mkdir -p "$OUT"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# Levý emblém: levá část plátna (do 800 px, pravý glyf začíná ~848), trim na kresbu.
magick "$MASTER" -crop 800x724+0+0 +repage -fuzz 10% -trim +repage "$TMP/mark.png"

# Čtvercová ikona appky = hotový export z favicon kánonu (žádné překreslování).
magick "$FAV_ICON" -resize 1024x1024 -depth 8 -strip "$OUT/icon.png"

# macOS .icns
mkdir -p "$TMP/icon.iconset"
for size in 16 32 64 128 256 512; do
  magick "$OUT/icon.png" -resize "${size}x${size}" -depth 8 -strip "$TMP/icon.iconset/icon_${size}x${size}.png"
  double=$((size * 2))
  magick "$OUT/icon.png" -resize "${double}x${double}" -depth 8 -strip "$TMP/icon.iconset/icon_${size}x${size}@2x.png"
done
iconutil -c icns "$TMP/icon.iconset" -o "$OUT/icon.icns"

# Windows .ico
magick "$OUT/icon.png" -define icon:auto-resize=256,48,32,16 "$OUT/icon.ico"

# Tray template (mono): alfa z jasu emblému, barva černá (macOS si ji přebarví).
for size in 32 64; do
  magick "$FAV_512" -colorspace Gray -level 8%,70% -alpha copy \
    -fill black -colorize 100 -resize "${size}x${size}" -strip "$TMP/tray-${size}.png"
done
cp "$TMP/tray-32.png" "$OUT/trayTemplate.png"
cp "$TMP/tray-64.png" "$OUT/trayTemplate@2x.png"

# Hero emblém pro UI: 512², průhledné okraje (jemný vignette), aby sedl na karty.
# (Kresba se nemění — jen se ořezává a míchá do pozadí, což kanon povoluje.)
ASSETS="$ROOT/src/renderer/assets"
mkdir -p "$ASSETS"
magick "$TMP/mark.png" -resize 512x512 -alpha off -strip "$TMP/mark-512.png"
magick \( "$TMP/mark-512.png" \) \
  \( -size 512x512 radial-gradient:white-black -level 0%,78% -blur 0x26 \) \
  -compose CopyOpacity -composite -strip "$TMP/mark-alpha.png"
cwebp -quiet -q 88 "$TMP/mark-alpha.png" -o "$ASSETS/logo-mark.webp"

# Hlavička klienta: čtvercový emblém (favicon kánon) — v 26 px je čitelnější než lockup.
magick "$FAV/exports/zion-33-64.png" -resize 64x64 -depth 8 -strip "$TMP/fav-64.png"
cwebp -quiet -q 92 "$TMP/fav-64.png" -o "$ASSETS/logo-favicon.webp"

echo "hotovo → $OUT"
ls -1sh "$OUT"/icon.png "$OUT"/icon.icns "$OUT"/icon.ico "$OUT"/trayTemplate*.png \
  "$ROOT/src/renderer/assets/logo-favicon.webp" "$ROOT/src/renderer/assets/logo-mark.webp"
