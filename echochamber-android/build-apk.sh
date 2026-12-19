#!/usr/bin/env bash
# Build a release EchoChamber APK for one Android ABI without Gradle.
# Usage: echochamber-android/build-apk.sh [arm64-v8a|x86_64]
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
ABI="${1:-arm64-v8a}"

case "$ABI" in
  arm64-v8a)
    TARGET="aarch64-linux-android"
    NDK_PREFIX="aarch64-linux-android"
    ;;
  armeabi-v7a)
    TARGET="armv7-linux-androideabi"
    NDK_PREFIX="armv7a-linux-androideabi"
    ;;
  x86_64)
    TARGET="x86_64-linux-android"
    NDK_PREFIX="x86_64-linux-android"
    ;;
  *)
    echo "unsupported ABI: $ABI (expected arm64-v8a, armeabi-v7a, or x86_64)" >&2
    exit 2
    ;;
esac

SDK="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$HOME/Android/Sdk}}"
NDK="${ANDROID_NDK_LATEST_HOME:-${ANDROID_NDK_HOME:-$(ls -1d "$SDK"/ndk/* 2>/dev/null | sort -V | tail -n 1)}}"
NDK_BIN="$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin"
BUILD_TOOLS="$(ls -1d "$SDK"/build-tools/* | sort -V | tail -n 1)"
PLATFORM="$(ls -1d "$SDK"/platforms/android-* | sort -V | tail -n 1)"
ANDROID_JAR="$PLATFORM/android.jar"
RUNE_DIR="$(python3 - "$ROOT" <<'PY'
import json, subprocess, sys
meta = json.loads(subprocess.check_output(["cargo", "metadata", "--format-version", "1", "--manifest-path", sys.argv[1] + "/Cargo.toml"], cwd=sys.argv[1]))
for pkg in meta["packages"]:
    if pkg["name"] == "rune":
        print(pkg["manifest_path"].rsplit("/crates/rune/", 1)[0])
        break
PY
)"

CC="$NDK_BIN/${NDK_PREFIX}26-clang"
TARGET_ENV="${TARGET//-/_}"
TARGET_UPPER="$(printf '%s' "$TARGET_ENV" | tr '[:lower:]' '[:upper:]')"
export "CC_${TARGET_ENV}=$CC"
export "AR_${TARGET_ENV}=$NDK_BIN/llvm-ar"
export "CARGO_TARGET_${TARGET_UPPER}_LINKER=$CC"

if ! rustup target list --installed | grep -qx "$TARGET"; then
  rustup target add "$TARGET"
fi

PKG="echochamber-android"
LIB_STEM="echochamber_android"
VERSION="${APP_VERSION:-$(awk -F'"' '/^version[[:space:]]*=/{print $2; exit}' "$ROOT/echochamber-android/Cargo.toml")}"
VERSION_CODE="${APP_VERSION_CODE:-$(awk -F'"' '/android:versionCode=/{print $2; exit}' "$ROOT/echochamber-android/AndroidManifest.xml")}"

cargo build --release --manifest-path "$ROOT/Cargo.toml" --target "$TARGET" -p "$PKG"
SO="$ROOT/target/$TARGET/release/lib${LIB_STEM}.so"

OUT="$ROOT/target/android/$PKG/$ABI"
rm -rf "$OUT"
mkdir -p "$OUT/dex" "$OUT/apk/lib/$ABI"

RES_DIR="$ROOT/echochamber-android/res"
"$BUILD_TOOLS/aapt2" compile --dir "$RES_DIR" -o "$OUT/resources.zip"
"$BUILD_TOOLS/aapt2" link -I "$ANDROID_JAR" --manifest "$ROOT/echochamber-android/AndroidManifest.xml" \
  --replace-version --version-code "$VERSION_CODE" --version-name "$VERSION" \
  -o "$OUT/unaligned.apk" "$OUT/resources.zip"

KOTLINC_BIN="$(command -v kotlinc)"
KOTLIN_HOME="$(cd "$(dirname "$KOTLINC_BIN")/.." && pwd)"
if [ -f "$KOTLIN_HOME/lib/kotlin-stdlib.jar" ]; then
  KOTLIN_STDLIB="$KOTLIN_HOME/lib/kotlin-stdlib.jar"
elif [ -f "$KOTLIN_HOME/libexec/lib/kotlin-stdlib.jar" ]; then
  KOTLIN_STDLIB="$KOTLIN_HOME/libexec/lib/kotlin-stdlib.jar"
else
  echo "kotlin-stdlib.jar not found under $KOTLIN_HOME" >&2
  exit 1
fi
kotlinc -cp "$ANDROID_JAR" -jvm-target 11 -d "$OUT/classes.jar" \
  "$RUNE_DIR"/crates/rune/android/src/main/java/dev/rune/*.kt \
  "$ROOT"/echochamber-android/java/dev/echochamber/*.kt
"$BUILD_TOOLS/d8" --lib "$ANDROID_JAR" --min-api 26 --output "$OUT/dex" "$OUT/classes.jar" "$KOTLIN_STDLIB" >/dev/null 2>&1

cp "$OUT"/dex/classes*.dex "$OUT/apk/"
"$NDK_BIN/llvm-strip" --strip-all -o "$OUT/apk/lib/$ABI/lib${LIB_STEM}.so" "$SO"
(cd "$OUT/apk" && zip -q -9 "$OUT/unaligned.apk" classes*.dex && zip -q -9 "$OUT/unaligned.apk" "lib/$ABI/lib${LIB_STEM}.so")

"$BUILD_TOOLS/zipalign" -f -P 16 4 "$OUT/unaligned.apk" "$OUT/aligned.apk"
"$BUILD_TOOLS/zipalign" -c -P 16 4 "$OUT/aligned.apk"

APK="$OUT/echochamber-$VERSION-$ABI-release.apk"
if [ -n "${ANDROID_KEYSTORE:-}" ]; then
  : "${ANDROID_KEYSTORE_PASSWORD:?ANDROID_KEYSTORE_PASSWORD is required when ANDROID_KEYSTORE is set}"
  : "${ANDROID_KEY_ALIAS:?ANDROID_KEY_ALIAS is required when ANDROID_KEYSTORE is set}"
  : "${ANDROID_KEY_PASSWORD:?ANDROID_KEY_PASSWORD is required when ANDROID_KEYSTORE is set}"
  "$BUILD_TOOLS/apksigner" sign \
    --ks "$ANDROID_KEYSTORE" \
    --ks-key-alias "$ANDROID_KEY_ALIAS" \
    --ks-pass env:ANDROID_KEYSTORE_PASSWORD \
    --key-pass env:ANDROID_KEY_PASSWORD \
    --out "$APK" "$OUT/aligned.apk"
else
  KEYSTORE="$ROOT/target/android/echochamber-debug.keystore"
  mkdir -p "$(dirname "$KEYSTORE")"
  if [ ! -f "$KEYSTORE" ]; then
    keytool -genkeypair -noprompt -keystore "$KEYSTORE" -storepass android -keypass android -alias androiddebugkey -keyalg RSA -keysize 2048 -validity 10000 -dname "CN=EchoChamber Debug,O=EchoChamber,C=US" >/dev/null 2>&1
  fi
  "$BUILD_TOOLS/apksigner" sign --ks "$KEYSTORE" --ks-pass pass:android --key-pass pass:android --out "$APK" "$OUT/aligned.apk"
fi
"$BUILD_TOOLS/zipalign" -c -P 16 4 "$APK"
ls -lh "$APK"
