#!/usr/bin/env bash
# Install EchoChamber Desktop on Linux.
#
# By default this downloads the latest GitHub release and installs it for the
# current user under ~/.local. Run from a source checkout with --build to build
# and install the local tree instead.
set -euo pipefail

REPO="${ECHOCHAMBER_REPO:-gojoGS/echochamber}"
PREFIX=""
VERSION=""
FROM_TAR=""
BUILD=0
UNINSTALL=0
SUDO=""

usage() {
  cat <<'EOF'
Install EchoChamber Desktop on Linux.

Usage: install.sh [OPTIONS]

Options:
  --version VERSION   Release to install (for example 7 or v7). Default: latest.
  --prefix DIR        Install prefix. Default: ~/.local (or /usr/local as root).
  --from-tar FILE     Install from a release .tar.gz instead of downloading it.
  --build             Build the desktop app from the source checkout next to
                      this script and install that build instead of a release.
  --uninstall         Remove EchoChamber from the chosen prefix.
  -h, --help          Show this help.

Installed files:
  PREFIX/bin/echochamber
  PREFIX/share/applications/echochamber.desktop
  PREFIX/share/icons/hicolor/512x512/apps/echochamber.png

Examples:
  ./install.sh
  ./install.sh --version 7
  ./install.sh --prefix /usr/local
  ./install.sh --build
  ./install.sh --uninstall
EOF
}

die() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

need_value() {
  # need_value OPTION_NAME OPTION_VALUE ARG_COUNT
  if [ "$3" -lt 2 ] || [ -z "$2" ]; then
    die "option $1 requires an argument"
  fi
}

have() {
  command -v "$1" >/dev/null 2>&1
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --version)
      need_value "$1" "${2:-}" "$#"
      VERSION="$2"
      shift 2
      ;;
    --version=*)
      VERSION="${1#*=}"
      [ -n "$VERSION" ] || die "option --version requires an argument"
      shift
      ;;
    --prefix)
      need_value "$1" "${2:-}" "$#"
      PREFIX="$2"
      shift 2
      ;;
    --prefix=*)
      PREFIX="${1#*=}"
      [ -n "$PREFIX" ] || die "option --prefix requires an argument"
      shift
      ;;
    --from-tar)
      need_value "$1" "${2:-}" "$#"
      FROM_TAR="$2"
      shift 2
      ;;
    --from-tar=*)
      FROM_TAR="${1#*=}"
      [ -n "$FROM_TAR" ] || die "option --from-tar requires an argument"
      shift
      ;;
    --build)
      BUILD=1
      shift
      ;;
    --uninstall)
      UNINSTALL=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    --)
      shift
      if [ "$#" -gt 0 ]; then
        die "unexpected argument: $1"
      fi
      ;;
    -*)
      die "unknown option: $1 (try --help)"
      ;;
    *)
      die "unexpected argument: $1 (try --help)"
      ;;
  esac
done

if [ "$UNINSTALL" -eq 1 ]; then
  if [ "$BUILD" -eq 1 ] || [ -n "$FROM_TAR" ] || [ -n "$VERSION" ]; then
    die "--uninstall cannot be combined with --build, --from-tar, or --version"
  fi
fi
if [ -n "$FROM_TAR" ] && [ "$BUILD" -eq 1 ]; then
  die "--from-tar cannot be combined with --build"
fi
if [ -n "$FROM_TAR" ] && [ -n "$VERSION" ]; then
  die "--from-tar cannot be combined with --version"
fi
if [ -n "$VERSION" ]; then
  case "$VERSION" in
    *[!A-Za-z0-9._-]*) die "invalid version: $VERSION" ;;
  esac
fi

[ "$(uname -s)" = "Linux" ] || die "this installer only supports Linux (detected $(uname -s))"

case "$PREFIX" in
  "~")
    PREFIX="${HOME:?HOME is not set}"
    ;;
  "~/"*)
    PREFIX="${HOME:?HOME is not set}/${PREFIX#\~/}"
    ;;
esac

if [ -z "$PREFIX" ]; then
  if [ "$(id -u)" -eq 0 ]; then
    PREFIX="/usr/local"
  else
    [ -n "${HOME:-}" ] || die "HOME is not set; pass --prefix DIR"
    PREFIX="$HOME/.local"
  fi
fi

case "$PREFIX" in
  /*) ;;
  *) die "--prefix must be an absolute path: $PREFIX" ;;
esac
if [[ "$PREFIX" == *$'\n'* || "$PREFIX" == *$'\r'* || "$PREFIX" == *$'\t'* ]]; then
  die "--prefix must not contain newlines, carriage returns, or tabs"
fi

while [ "$PREFIX" != "/" ] && [ "${PREFIX%/}" != "$PREFIX" ]; do
  PREFIX="${PREFIX%/}"
done

BIN_DIR="$PREFIX/bin"
BIN_PATH="$BIN_DIR/echochamber"
ICON_DIR="$PREFIX/share/icons/hicolor/512x512/apps"
ICON_PATH="$ICON_DIR/echochamber.png"
APPS_DIR="$PREFIX/share/applications"
DESKTOP_PATH="$APPS_DIR/echochamber.desktop"
ICON_THEME_DIR="$PREFIX/share/icons/hicolor"

path_writable() {
  local path="$1"
  while [ ! -e "$path" ]; do
    path="$(dirname "$path")"
  done
  [ -w "$path" ]
}

if [ "$(id -u)" -ne 0 ]; then
  for dir in "$BIN_DIR" "$ICON_DIR" "$APPS_DIR"; do
    if ! path_writable "$dir"; then
      command -v sudo >/dev/null 2>&1 \
        || die "cannot write to $PREFIX and sudo is not available; pass a writable --prefix"
      SUDO="sudo"
      break
    fi
  done
fi

run_root() {
  if [ -n "$SUDO" ]; then
    sudo "$@"
  else
    "$@"
  fi
}

refresh_caches() {
  if [ -d "$APPS_DIR" ] && have update-desktop-database; then
    run_root update-desktop-database -q "$APPS_DIR" >/dev/null 2>&1 || true
  fi
  if [ -d "$ICON_THEME_DIR" ] && have gtk-update-icon-cache; then
    run_root gtk-update-icon-cache -q -t "$ICON_THEME_DIR" >/dev/null 2>&1 || true
  fi
}

if [ "$UNINSTALL" -eq 1 ]; then
  removed=0
  for file in "$BIN_PATH" "$ICON_PATH" "$DESKTOP_PATH"; do
    if [ -e "$file" ] || [ -L "$file" ]; then
      run_root rm -f -- "$file"
      printf 'Removed %s\n' "$file"
      removed=1
    fi
  done
  if [ "$removed" -eq 0 ]; then
    printf 'EchoChamber is not installed under %s\n' "$PREFIX"
    exit 0
  fi
  refresh_caches
  # Desktop database tools create cache files next to the .desktop entries.
  # Remove them when no applications remain in this directory.
  if [ -d "$APPS_DIR" ] \
    && [ -z "$(find "$APPS_DIR" -maxdepth 1 -type f -name '*.desktop' -print -quit)" ]; then
    run_root rm -f -- "$APPS_DIR/mimeinfo.cache" "$APPS_DIR/intent.cache"
  fi
  if [ -d "$ICON_THEME_DIR" ] \
    && [ -z "$(find "$ICON_THEME_DIR" -type f ! -name 'icon-theme.cache' -print -quit)" ]; then
    run_root rm -f -- "$ICON_THEME_DIR/icon-theme.cache"
  fi
  printf 'Uninstalled EchoChamber from %s\n' "$PREFIX"
  exit 0
fi

WORKDIR="$(mktemp -d "${TMPDIR:-/tmp}/echochamber-install.XXXXXX")"
trap 'rm -rf "$WORKDIR"' EXIT

fetch_final_url() {
  local url="$1"
  if have curl; then
    curl -fsSL --retry 3 --connect-timeout 20 -o /dev/null -w '%{url_effective}' "$url"
  elif have wget; then
    wget -qO- "https://api.github.com/repos/${REPO}/releases/latest" \
      | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' \
      | head -n 1
  else
    die "curl or wget is required to download EchoChamber"
  fi
}

download_file() {
  local url="$1" dest="$2"
  printf 'Downloading %s\n' "$url"
  if have curl; then
    curl -fL --retry 3 --connect-timeout 20 -o "$dest" "$url" \
      || die "failed to download $url"
  elif have wget; then
    wget -q -O "$dest" "$url" || die "failed to download $url"
  else
    die "curl or wget is required to download EchoChamber"
  fi
}

extract_release() {
  local tarball="$1"
  local listing="$WORKDIR/entries.txt"
  local extract_dir="$WORKDIR/extract"
  local found

  tar -tzf "$tarball" >"$listing" 2>/dev/null \
    || die "not a valid .tar.gz release archive: $tarball"
  if grep -Eq '(^/|(^|/)\.\.(/|$))' "$listing"; then
    die "refusing to extract unsafe paths from $tarball"
  fi

  mkdir -p "$extract_dir"
  tar -xzf "$tarball" -C "$extract_dir" \
    || die "failed to extract $tarball"

  found="$(find "$extract_dir" -type f -path '*/bin/echochamber' -print -quit)"
  [ -n "$found" ] || die "release archive is missing bin/echochamber"
  SRC_BIN="$found"

  found="$(find "$extract_dir" -type f -path '*/share/icons/hicolor/512x512/apps/echochamber.png' -print -quit)"
  [ -n "$found" ] || die "release archive is missing the 512x512 app icon"
  SRC_ICON="$found"
}

SRC_BIN=""
SRC_ICON=""

if [ -n "$FROM_TAR" ]; then
  [ -f "$FROM_TAR" ] || die "release archive not found: $FROM_TAR"
  printf 'Using release archive %s\n' "$FROM_TAR"
  extract_release "$FROM_TAR"
elif [ "$BUILD" -eq 1 ]; then
  SCRIPT_PATH="${BASH_SOURCE[0]:-}"
  if [ -z "$SCRIPT_PATH" ] || [ ! -f "$SCRIPT_PATH" ]; then
    die "--build must be run from an EchoChamber source checkout (install.sh next to Cargo.toml)"
  fi
  REPO_ROOT="$(cd "$(dirname "$SCRIPT_PATH")" && pwd)"
  [ -f "$REPO_ROOT/Cargo.toml" ] && [ -f "$REPO_ROOT/echochamber-desktop/Cargo.toml" ] \
    || die "--build must be run from an EchoChamber source checkout (install.sh next to Cargo.toml)"
  have cargo || die "cargo is required for --build"

  printf 'Building EchoChamber Desktop (release)...\n'
  (cd "$REPO_ROOT" && cargo build --release --locked -p echochamber-desktop) \
    || die "cargo build failed"

  TARGET_DIR="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
  case "$TARGET_DIR" in
    /*) ;;
    *) TARGET_DIR="$REPO_ROOT/$TARGET_DIR" ;;
  esac
  SRC_BIN="$TARGET_DIR/release/echochamber-desktop"
  SRC_ICON="$REPO_ROOT/icon.png"
  [ -f "$SRC_BIN" ] || die "build did not produce $SRC_BIN"
  [ -f "$SRC_ICON" ] || die "app icon not found: $SRC_ICON"
else
  if [ -n "$VERSION" ]; then
    case "$VERSION" in
      v*) TAG="$VERSION" ;;
      *) TAG="v$VERSION" ;;
    esac
  else
    final_url="$(fetch_final_url "https://github.com/${REPO}/releases/latest")" \
      || die "could not determine the latest EchoChamber release"
    TAG="${final_url##*/}"
    [ -n "$TAG" ] || die "could not determine the latest EchoChamber release"
    case "$TAG" in
      *[!A-Za-z0-9._-]*) die "invalid release tag returned by GitHub: $TAG" ;;
    esac
  fi
  ASSET_VERSION="${TAG#v}"

  case "$(uname -m)" in
    x86_64|amd64) ARCH="x86_64" ;;
    *) die "no prebuilt Linux release for $(uname -m); run ./install.sh --build from a source checkout" ;;
  esac

  TARBALL="$WORKDIR/echochamber-${ASSET_VERSION}-linux-${ARCH}.tar.gz"
  download_file \
    "https://github.com/${REPO}/releases/download/${TAG}/echochamber-${ASSET_VERSION}-linux-${ARCH}.tar.gz" \
    "$TARBALL"
  extract_release "$TARBALL"
fi

# Build a desktop entry with an absolute Exec path so it works even when
# ~/.local/bin is not on the session PATH.
desktop_escape() {
  local value="$1"
  value="${value//\\/\\\\}"
  value="${value//\"/\\\"}"
  value="${value//\`/\\\`}"
  value="${value//\$/\\\$}"
  value="${value//%/%%}"
  printf '%s' "$value"
}

EXEC_VALUE="\"$(desktop_escape "$BIN_PATH")\""

DESKTOP_TMP="$WORKDIR/echochamber.desktop"
cat >"$DESKTOP_TMP" <<EOF
[Desktop Entry]
Type=Application
Version=1.0
Name=EchoChamber
Comment=OpenCode client
Exec=$EXEC_VALUE
TryExec=$BIN_PATH
Icon=echochamber
Terminal=false
Categories=Development;
StartupNotify=true
EOF

printf 'Installing EchoChamber to %s\n' "$PREFIX"
run_root mkdir -p -- "$BIN_DIR" "$ICON_DIR" "$APPS_DIR"
run_root install -m 0755 -- "$SRC_BIN" "$BIN_PATH"
run_root install -m 0644 -- "$SRC_ICON" "$ICON_PATH"
run_root install -m 0644 -- "$DESKTOP_TMP" "$DESKTOP_PATH"
refresh_caches

printf 'Installed EchoChamber:\n'
printf '  %s\n' "$BIN_PATH"
printf '  %s\n' "$DESKTOP_PATH"
printf '  %s\n' "$ICON_PATH"

case ":${PATH:-}:" in
  *":$BIN_DIR:"*) ;;
  *)
    printf '\nNote: %s is not on your PATH; launch EchoChamber from your app menu,\n' "$BIN_DIR"
    printf 'or add it to PATH to run `echochamber` from a terminal.\n'
    ;;
esac
