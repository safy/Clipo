#!/bin/sh
# Install Clipo (Linux) for the current user.
#
# This is not a packaging nicety. The GlobalShortcuts portal refuses an app it
# cannot identify — measured on GNOME 50 as `NotAllowed: An app id is required`
# — and identity means an installed .desktop file plus a process launched into
# a desktop-created systemd scope. A binary you run from a terminal gets no
# global shortcuts at all, so "installed" is what makes the main gesture exist.
#
#   ./install.sh            # debug build, fast, for testing
#   ./install.sh --release  # what you would actually use
set -eu

PROFILE=debug
CARGO_ARGS=""
if [ "${1:-}" = "--release" ]; then
    PROFILE=release
    CARGO_ARGS="--release"
fi

APP_ID=dev.ohgawa.Clipo
BIN_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/clipo"
ICON_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor/scalable/apps"
DESKTOP_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
TARGET_DIR="${CARGO_TARGET_DIR:-target}"

echo "building ($PROFILE)…"
cargo build -p clipo-linux $CARGO_ARGS

mkdir -p "$BIN_DIR" "$DESKTOP_DIR" "$ICON_DIR"
install -m 755 "$TARGET_DIR/$PROFILE/clipo" "$BIN_DIR/clipo"

# The mark, as the vector it was drawn as: the desktop rasterises it at whatever
# size it needs, which is every size, and the tray asks for it by the same name.
install -m 644 assets/brand.svg "$ICON_DIR/$APP_ID.svg"

# StartupNotify=false because the daemon shows no window of its own: with it on,
# the shell would spin a launch cursor until it gave up.
cat > "$DESKTOP_DIR/$APP_ID.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=Clipo
GenericName=Screenshot tool
Comment=Capture a region of the screen
Exec=$BIN_DIR/clipo
Icon=$APP_ID
Terminal=false
StartupNotify=false
Categories=Graphics;Utility;
Keywords=screenshot;capture;screen;
# The types Clipo offers to open. On Linux this is a property of the
# installation rather than a runtime toggle: an application does not rewrite its
# own desktop entry, so "open with Clipo" is decided here and read-only after.
MimeType=image/png;image/jpeg;image/gif;image/webp;image/bmp;image/tiff;
DESKTOP

update-desktop-database "$DESKTOP_DIR" 2>/dev/null || true
gtk-update-icon-cache -qtf "${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor" 2>/dev/null || true

echo
echo "installed:"
echo "  $BIN_DIR/clipo"
echo "  $DESKTOP_DIR/$APP_ID.desktop"
echo "  $ICON_DIR/$APP_ID.svg"
echo
echo "Launch it from your applications menu — NOT from this terminal."
echo "Only a desktop-launched process gets the app identity the shortcut"
echo "portal requires."
echo
echo "To remove:  rm -rf '$BIN_DIR' '$DESKTOP_DIR/$APP_ID.desktop' '$ICON_DIR/$APP_ID.svg'"
