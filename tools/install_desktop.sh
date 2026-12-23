#!/usr/bin/env bash
# Installs (or removes) the dsh-rs desktop entry and icon (the
# "notifications and desktop icon" task).
#
# Usage:
#   tools/install_desktop.sh              install
#   tools/install_desktop.sh --uninstall  remove
#
# Install writes exactly two files, under $HOME:
#   ~/.local/share/applications/dsh-rs.desktop
#   ~/.local/share/icons/hicolor/scalable/apps/dsh-rs.svg
# The desktop entry points at this repo's app built in release mode
# (app/target/release/dsh-app) with an absolute path, and its icon name is
# the icon this script installs. The window's app id is "dsh-rs"
# (app/src/main.rs, WindowOptions.app_id), matching the desktop file's
# name, so the dock groups the window under the dsh-rs icon.
#
# Running the install twice changes nothing: a file whose content already
# matches is left untouched — not even its mtime moves.
#
# --uninstall removes only those two files: no other file is touched, no
# cache is rebuilt, and the (now empty) directories are left in place.
set -euo pipefail

REPO=$(CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
APP="$REPO/app/target/release/dsh-app"
DESKTOP_DIR="$HOME/.local/share/applications"
DESKTOP_FILE="$DESKTOP_DIR/dsh-rs.desktop"
ICON_DIR="$HOME/.local/share/icons/hicolor/scalable/apps"
ICON_FILE="$ICON_DIR/dsh-rs.svg"
ICON_SRC="$REPO/app/assets/dsh-rs.svg"

die() { echo "install_desktop: $*" >&2; exit 1; }

uninstall() {
    # Only the two files this script writes: nothing else is removed.
    rm -f "$DESKTOP_FILE" "$ICON_FILE"
    echo "removed $DESKTOP_FILE"
    echo "removed $ICON_FILE"
}

install() {
    [ -f "$APP" ] || die "app not built: $APP is missing (build it first: cd app && cargo build --release)"
    [ -f "$ICON_SRC" ] || die "icon source missing: $ICON_SRC"

    # The desktop entry: the app id "dsh-rs" is the window's app_id and the
    # icon name; StartupWMClass covers the X11 dock matching.
    desktop_content="[Desktop Entry]
Type=Application
Version=1.1
Name=Rustia
Comment=Chat client for the dsh-rs local agent
Exec=$APP
Icon=dsh-rs
Terminal=false
Categories=Development;
Keywords=agent;chat;dsh;rustia;
StartupWMClass=dsh-rs"

    mkdir -p "$DESKTOP_DIR" "$ICON_DIR"

    # Idempotent: a file that already holds exactly this content is left
    # untouched, so a second run changes nothing.
    if [ -f "$DESKTOP_FILE" ] && [ "$(cat "$DESKTOP_FILE")" = "$desktop_content" ]; then
        echo "unchanged $DESKTOP_FILE"
    else
        printf '%s\n' "$desktop_content" > "$DESKTOP_FILE"
        echo "wrote $DESKTOP_FILE"
    fi

    if [ -f "$ICON_FILE" ] && cmp -s "$ICON_SRC" "$ICON_FILE"; then
        echo "unchanged $ICON_FILE"
    else
        cp "$ICON_SRC" "$ICON_FILE"
        echo "wrote $ICON_FILE"
    fi

    # Validate when the tool is around; its verdict goes to the terminal.
    if command -v desktop-file-validate >/dev/null 2>&1; then
        desktop-file-validate "$DESKTOP_FILE" && echo "desktop-file-validate: ok"
    else
        echo "desktop-file-validate not found: skipped"
    fi
}

case "${1:-}" in
    "")          install ;;
    --uninstall) uninstall ;;
    *)           die "usage: tools/install_desktop.sh [--uninstall]" ;;
esac