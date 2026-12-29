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

`just rust` uses `package.sh --for-run` to maintain a separate signed bundle at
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

## Versioned local release archives

With the directories above, choose an unused positive decimal build number.
Use digits only, without leading zeros. From the checkout root run

```sh
packaging/macos/package.sh --archive 17
python3 -B packaging/macos/test_archive.py 17
```

Cargo supplies the app's workspace version in major.minor.patch form.
The archive uses that marketing version and the supplied build number.
For 0.1.0 on Apple silicon the output directory is
`$CARGO_TARGET_DIR/archives/rune-mail-0.1.0-17-arm64/`. It contains a
same-named ZIP and its `.zip.sha256` file. From that directory verify with
`shasum -a 256 -c rune-mail-0.1.0-17-arm64.zip.sha256`.

Before publishing the pair together, the script extracts the ZIP and checks
bundle metadata, mailto registration, icon renditions, executable architecture,
deployment target and ad hoc signature. It refuses to overwrite an existing
release directory. The archive workflow leaves the standalone and managed
launch bundles in place. The tests repeat extraction, check invalid metadata
on a temporary copy and confirm that collisions and invalid inputs fail.

The checksum detects corruption. Distribution signing and notarization are
separate steps. This workflow builds for the native architecture and does
not promise byte-identical ZIPs across builds.

## Owner-only Developer ID distribution

Use a trusted Mac, a reviewed checkout and an M20A archive you built locally
from that checkout. Its adjacent checksum guards against corruption. Do not
substitute a downloaded archive or checksum. Build the archive with the same
native architecture and Cargo workspace version as the signing environment.
Use the absolute build and scratch directories above.

The owner needs the Developer ID Application certificate and its private key
available to codesign, Xcode command line tools including notarytool and
stapler, and a working notarytool Keychain profile. Choose the certificate's
full common name, including the team suffix, and independently confirm the
10-character team ID against the developer account. Configure the profile
interactively outside the repository. Never put passwords, API keys or
private key material in these variables, scripts or build logs.

Only the following explicit step signs and submits to Apple. The three
environment variables are certificate name, expected team ID and existing
profile name. Substitute the corresponding local values and the same build
number used for the local archive.

```sh
export RUNE_MAIL_DEVELOPER_ID='Developer ID Application: Example Company (ABCDEFGHIJ)'
export RUNE_MAIL_TEAM_ID='ABCDEFGHIJ'
export RUNE_MAIL_NOTARY_PROFILE='existing-profile-name'
python3 -B packaging/macos/distribute.py --sign-and-submit 17
```

The workflow checks a private copy of the input and signs it with hardened
runtime and a secure timestamp. It checks the signature, team and identity
before submission. It waits up to 45 minutes for acceptance. After rejection
or timeout, check the submission status and log privately in your Apple
account before retrying. A timeout can leave the request in progress.

After acceptance, the script staples and validates the app, creates a new ZIP,
extracts it and rechecks the bundle, signature, ticket and Gatekeeper assessment.
The final ZIP and SHA-256 file appear together under
`$CARGO_TARGET_DIR/distribution/rune-mail-VERSION-BUILD-ARCH/`. No prior
release is replaced. The source archive stays ad hoc signed. Hosting and
automatic updates are separate steps. The input allowlist covers today's
bundle layout. Review the allowlist and signing order before adding nested
executables or frameworks.

### Owner acceptance checks

Use a separate Mac with normal Gatekeeper settings. Download the final ZIP in
a browser so macOS applies quarantine. Compare its SHA-256 against the trusted
release digest, extract it using Archive Utility and inspect the app with
`codesign --verify --deep --strict`, `xcrun stapler validate` and
`spctl --assess --type execute`. Keep quarantine in place.

1. For a fresh install use a clean macOS user. Copy the app into Applications,
   launch normally and confirm the expected developer and version. Check
   sign-in with a test account, notifications and a mailto link.
2. For upgrade testing use a separate user with a previous version and a
   disposable mailbox. Make a draft with an attachment, quit, replace the
   previous app and check that account access, the draft, its attachment and
   any held send survive. Confirm the upgrade causes no duplicate send.

### Offline developer tests

`python3 -B packaging/macos/test_distribute.py` runs offline simulations with
all external command launches blocked. It needs an absolute scratch TMPDIR.
Use the M20A test above separately to check a real local ad hoc ZIP. Neither
test submits to Apple.
