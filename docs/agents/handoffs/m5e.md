# M5 E local macOS bundle

Built the production app at `target/cx/rune-mail.app` using the pinned toolchain.
The executable is ARM64, with bundle identifier `dev.runemail.app`, version 0.1.0,
and a declared minimum of macOS 14. The linker reports macOS 11 as the minimum for
the binary. Older system compatibility was not tested.

## Files

- `packaging/macos/package.sh` builds the locked, offline production executable,
  assembles, signs and validates the bundle, and refuses an existing output.
- `packaging/macos/Info.plist` provides the bundle metadata.
- `packaging/macos/icon.swift` draws the original envelope icon and generates the
  standard ten resolutions. `iconutil` compiles the ICNS.
- `packaging/macos/README.md` documents the local build and inspection commands.

## Verification

With `CARGO_TARGET_DIR="$PWD/target/cx"` and `TMPDIR="$PWD/target/tmp/m5e"`,
`packaging/macos/package.sh` built and verified the app. `plutil` validated the
metadata. `file` and `lipo` confirmed an ARM64 Mach-O executable. `otool -L`
showed only system runtime dependencies. `codesign --verify --strict` passed,
and `codesign -dv` reported an ad-hoc signature. The extracted ICNS contained
all ten entries with dimensions from 16 to 1024 pixels. A dummy existing bundle
was refused and its marker file remained. The packaged binary had no headless
tooling marker.

`cargo fmt --all --check` and workspace Clippy passed against the app source. The
script passed `bash -n`. The workspace's `target/release/rune-mail` did not change.
The app was never launched, installed or registered. Distribution signing,
notarization and live testing remain separate.
