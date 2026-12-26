# MalasDoh on iPhone and iPad

MalasDoh runs on iOS and iPadOS 15 and newer. It is the same app as on the
desktop, drawn with Metal through wgpu; it keeps clear of the notch, the
home indicator and the on-screen keyboard, and the keyboard comes up when
you tap a text field or the terminal.

**Status: early.** It has run in the iPad Simulator but not yet on a real
device.

On an iPhone it uses its phone layout: the connection list fills the screen
until you pick one, and inside a connection Terminals, Files and This
device take turns. Taps open things, the terminal has a row of the keys an
iPhone keyboard lacks (Esc, Tab, Ctrl, arrows, Paste…), and a text field
being typed in has a Paste button under it. In the terminal, swipe to
scroll back, pinch to zoom, and press and hold to select text.

With "Lock with fingerprint, face or PIN" on (Settings), the screen is also
covered in the app switcher.

iOS stops an app's connections soon after it goes to the background.
MalasDoh reconnects them when you come back; what ran in a lasting terminal
(tmux on the server) is still there, while an ordinary terminal starts
again. Open one from … → ⟳ More terminals, or turn on "Terminals keep
running if the connection drops" in the connection's settings to make them
all last.

Building needs a Mac with Xcode, and the Rust targets:

```sh
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
```

## In the Simulator

```sh
ios/build-app.sh
open -a Simulator          # start an iPhone or iPad in it
xcrun simctl install booted target/ios/simulator/MalasDoh.app
xcrun simctl launch booted io.github.nasi-lemak.malasdoh
```

## On your iPhone or iPad

Apple only lets signed apps onto a device. You need an Apple developer
account (the free one works, with apps that expire after 7 days; the paid
one, for the App Store and TestFlight, is 99 USD a year).

1. In Xcode, Settings → Accounts, add your Apple ID. That gives you a
   signing identity; `security find-identity -v -p codesigning` shows its
   name.
2. Make a development provisioning profile for the bundle ID
   `io.github.nasi-lemak.malasdoh` (or your own) that includes your device:
   at developer.apple.com, or by letting Xcode make one for an empty app with
   that bundle ID.
3. Build, sign and install:

   ```sh
   MALASDOH_IOS_IDENTITY="Apple Development: Your Name (TEAMID)" \
   MALASDOH_IOS_PROFILE=~/Downloads/MalasDoh.mobileprovision \
   ios/build-app.sh --device
   xcrun devicectl device install app --device <name or id> target/ios/device/MalasDoh.app
   ```

   With your own bundle ID, also set `MALASDOH_IOS_BUNDLE_ID`.

## App Store and TestFlight

This needs the paid Apple Developer Program. `ios/build-app.sh --appstore`
makes `target/ios/MalasDoh-<version>-<build>.ipa`, signed for the App
Store; the release workflow can make and upload it on every `v*` tag.

### Once, in your Apple account

1. **App ID:** at developer.apple.com, Certificates, Identifiers & Profiles →
   Identifiers → +, an explicit App ID for `io.github.nasi-lemak.malasdoh`
   (or your own: it cannot change after the first upload). No capabilities
   are needed.
2. **Distribution certificate:** in Xcode, Settings → Accounts → Manage
   Certificates → + → Apple Distribution. To use it elsewhere (CI), export
   it from Keychain Access (My Certificates, right-click, Export) as a `.p12`
   with a password.
3. **App Store profile:** Profiles → + → App Store Connect, for that App ID
   and certificate. Download the `.mobileprovision`.
4. **The app in App Store Connect:** Apps → + → New App, with that bundle ID.
5. **An API key, for uploading:** App Store Connect → Users and Access →
   Integrations → App Store Connect API → Team Keys → +, with the App Manager
   role. Note its Key ID and the Issuer ID, and download the `.p8` (it can be
   downloaded only once).

### Build and upload by hand, on a Mac

```sh
MALASDOH_IOS_IDENTITY="Apple Distribution: Your Name (TEAMID)" \
MALASDOH_IOS_PROFILE=~/Downloads/MalasDoh_AppStore.mobileprovision \
MALASDOH_IOS_BUILD=1 \
ios/build-app.sh --appstore
```

Each upload needs a higher build number (`MALASDOH_IOS_BUILD`); the version
is the one in `Cargo.toml`. Upload the `.ipa` with Apple's Transporter app,
or with the API key (saved as `~/.appstoreconnect/private_keys/AuthKey_<key id>.p8`):

```sh
xcrun altool --upload-app --type ios --file target/ios/MalasDoh-*.ipa \
    --apiKey <key id> --apiIssuer <issuer id>
```

### Or let the release workflow do it

Add these secrets to the repository (Settings → Secrets and variables →
Actions); `base64 -i file | pbcopy` copies a file as base64:

| Secret | What |
| --- | --- |
| `IOS_DISTRIBUTION_P12_BASE64` | the exported `.p12`, as base64 |
| `IOS_DISTRIBUTION_P12_PASSWORD` | its password |
| `IOS_APPSTORE_PROFILE_BASE64` | the App Store `.mobileprovision`, as base64 |
| `APPSTORE_CONNECT_KEY_ID` | the API key's Key ID |
| `APPSTORE_CONNECT_ISSUER_ID` | the Issuer ID |
| `APPSTORE_CONNECT_KEY` | the `.p8` file's text |

With your own bundle ID, also add the variable `IOS_BUNDLE_ID`. Then each
`v*` tag uploads a build, numbered with the workflow's run number (so do not
also upload higher numbers by hand). Run by hand, the workflow only builds
and signs, which checks the secrets.

### Then, in App Store Connect

- The build appears in TestFlight after Apple has processed it (some
  minutes). It is marked "Missing Compliance" until you answer the
  encryption questions: MalasDoh does its own encryption (SSH's standard
  algorithms), not only Apple's. Once you know your answer, it can go in
  `ios/Info.plist` as `ITSAppUsesNonExemptEncryption` so it is not asked for
  each build.
- Install it with the TestFlight app on your iPhone and iPad, and try it.
- On the app's page: screenshots (iPhone 6.9" and iPad 13"; the largest
  iPhone and the 13-inch iPad Pro in the Simulator give the right sizes), a
  description, a privacy policy URL, App Privacy ("Data Not Collected"), the
  age rating, and the build.
- In the review notes, give App Review a server to connect to (host, user,
  password): they cannot try an SSH client without one.

### What the package has that the development build did not need

- **Icons** from `ios/Assets.xcassets`, one 1024-pixel picture
  (`ios/draw-icon.py` draws it) that Xcode's `actool` makes every size from.
- **The SDK keys** Xcode would write into `Info.plist` (`DTSDKName`,
  `DTXcode`…), which the App Store requires.
- **A privacy manifest** (`ios/PrivacyInfo.xcprivacy`): no tracking, no data
  collected, and why it reads file times and the clock.
  `ios/check-privacy.sh` fails the build if the program starts using
  another API Apple asks a reason for.
- **The local network text** iOS shows before the app first reaches a
  server on your network.

## Lock, share, hardware keyboard

- **App lock:** Settings → General → "Lock with fingerprint, face or PIN" (Face ID, Touch ID or the passcode).
  MalasDoh then asks when it starts and when you come back after half a
  minute away; open connections stay open behind the lock.
- **Share:** in "This device", Share… on a file hands it to another app
  (mail, a viewer, a chat).
- **A hardware keyboard** (a tablet's) hides the terminal's row of extra keys.

## How it fits together

- `crates/malasdoh-ios`: the app's program: eframe's iOS window, the app,
  and the glue: the keyboard's frame, the clipboard (UIPasteboard) and the
  document picker.
- `ios/Info.plist`, `ios/Assets.xcassets` and `ios/PrivacyInfo.xcprivacy`:
  the bundle's description, icon and privacy manifest. `ios/build-app.sh`
  builds the program and assembles and signs `MalasDoh.app` around it, and
  packs the `.ipa` for the App Store.
- Passwords you ask it to remember are kept in the iOS Keychain.
- Files you pick are copied into the app; downloads and saved files go to
  its Documents folder, which the Files app shows under "On My iPhone".

CI builds the App Store package (signed ad hoc, since it has no Apple
account) and the Simulator app, and starts the app in an iPad Simulator on
every pull request (`.github/workflows/mobile.yml`).

## Not there yet

- **Not yet uploaded to the App Store:** the package is built and checked
  in CI, but signing, upload and review need the Apple account.
- Not yet tried on a real iPhone or iPad.
