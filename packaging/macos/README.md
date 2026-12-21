# Build a local macOS app bundle

Use a Mac with the pinned Rust toolchain, Apple command-line build tools and Python 3.
Run from the checkout with an absolute Cargo build directory separate from the workspace
`target/release` and an absolute scratch directory.

```sh
export CARGO_TARGET_DIR="$PWD/target/cx"
export TMPDIR="$PWD/target/tmp/m5e"
mkdir -p "$CARGO_TARGET_DIR" "$TMPDIR"
packaging/macos/package.sh
```

The script performs a locked, offline production build and assembles
`$CARGO_TARGET_DIR/rune-mail.app`. It generates every icon rendition from the repository’s
root `logo.png`, signs the bundle ad hoc, verifies it, and publishes it
atomically. It refuses to overwrite a bundle at that path. Choose another build directory
if you want to keep an existing bundle and build a second one. The script does not use any
distribution identity.

`just run` uses `package.sh --for-run` to maintain a separate signed bundle at
`$CARGO_TARGET_DIR/run/rune-mail.app` so macOS can identify the app for notifications.
Only this generated copy is refreshed on rebuild. The standalone package is left alone.

Direct launches such as `just demo` embed the same `logo.png` for the Dock and app
switcher. Replace this square PNG to update both launch paths. A 1024 × 1024
source avoids upscaling the largest rendition.

Inspect the result without launching it.

```sh
bundle="$CARGO_TARGET_DIR/rune-mail.app"
plutil -lint "$bundle/Contents/Info.plist"
lipo -archs "$bundle/Contents/MacOS/rune-mail"
otool -L "$bundle/Contents/MacOS/rune-mail"
codesign --verify --strict --verbose=2 "$bundle"
iconutil --convert iconset --output "$TMPDIR/verified.iconset" \
  "$bundle/Contents/Resources/RuneMail.icns"
sips -g pixelWidth -g pixelHeight "$TMPDIR/verified.iconset/"*.png
```

The bundle declares macOS 14 or later and contains the production executable for
the native build architecture. Local validation covers bundle structure and signing.
Running on other macOS versions, distribution signing, notarization and launching
with a real mailbox remain outside the packaging workflow.
