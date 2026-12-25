#!/bin/sh
# Builds the iOS / iPadOS app bundle, on a Mac with Xcode.
#
#   ios/build-app.sh                 # for the Simulator: target/ios/simulator/MalasDoh.app
#   ios/build-app.sh --device        # for your iPhone or iPad: target/ios/device/MalasDoh.app
#   ios/build-app.sh --appstore      # for the App Store and TestFlight:
#                                    #   target/ios/MalasDoh-<version>-<build>.ipa
#
# Needs the Rust targets, once:
#   rustup target add aarch64-apple-ios aarch64-apple-ios-sim
#
# --device and --appstore sign the app, with your Apple developer identity
# and a provisioning profile for the bundle ID below (docs/ios.md says how to
# get them):
#   MALASDOH_IOS_IDENTITY="Apple Development: Your Name (TEAMID)"     # --device
#   MALASDOH_IOS_IDENTITY="Apple Distribution: Your Name (TEAMID)"    # --appstore
#   MALASDOH_IOS_PROFILE=/path/to/profile.mobileprovision    # development or App Store
#   MALASDOH_IOS_BUNDLE_ID=com.example.malasdoh              # if the profile's ID differs
#   MALASDOH_IOS_BUILD=42      # the build number; each upload needs a higher one
# MALASDOH_IOS_IDENTITY=- signs ad hoc, without a profile: only to check the
# package (CI does), since neither a device nor the App Store accepts it.
set -eu

kind=simulator
case "${1:-}" in
--device) kind=device ;;
--appstore) kind=appstore ;;
"") ;;
*) echo "usage: $0 [--device | --appstore]" >&2; exit 2 ;;
esac
min_ios=15.0
bundle_id=${MALASDOH_IOS_BUNDLE_ID:-io.github.nasi-lemak.malasdoh}

here=$(cd "$(dirname "$0")" && pwd)
root=$(dirname "$here")
cd "$root"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
build=${MALASDOH_IOS_BUILD:-$version}

if [ $kind = simulator ]; then
    sdk=iphonesimulator
    platform=iPhoneSimulator
    case $(uname -m) in arm64) target=aarch64-apple-ios-sim ;; *) target=x86_64-apple-ios ;; esac
else
    sdk=iphoneos
    platform=iPhoneOS
    target=aarch64-apple-ios
    : "${MALASDOH_IOS_IDENTITY:?set MALASDOH_IOS_IDENTITY to your signing identity}"
    if [ "$MALASDOH_IOS_IDENTITY" != - ]; then
        : "${MALASDOH_IOS_PROFILE:?set MALASDOH_IOS_PROFILE to your .mobileprovision}"
    fi
fi

export IPHONEOS_DEPLOYMENT_TARGET=$min_ios
cargo build --release --target $target -p malasdoh-ios

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
app=target/ios/$kind/MalasDoh.app
rm -rf "$app"
mkdir -p "$app"
cp "target/$target/release/MalasDoh" "$app/"
cp "$here/PrivacyInfo.xcprivacy" "$app/"
printf 'APPL????' > "$app/PkgInfo"

plist=$app/Info.plist
sed -e "s/@VERSION@/$version/g" -e "s/@BUILD@/$build/g" -e "s/@PLATFORM@/$platform/" \
    -e "s/@MIN_IOS@/$min_ios/" -e "s/@BUNDLE_ID@/$bundle_id/" "$here/Info.plist" > "$plist"

# The icons: Assets.car and the small PNGs, all made from the 1024-pixel
# icon, and the Info.plist keys that name them.
xcrun actool "$here/Assets.xcassets" --compile "$app" --platform $sdk \
    --minimum-deployment-target $min_ios --app-icon AppIcon \
    --target-device iphone --target-device ipad \
    --output-partial-info-plist "$tmp/icons.plist" \
    --errors --warnings --output-format human-readable-text
/usr/libexec/PlistBuddy -c "Merge $tmp/icons.plist" "$plist" >/dev/null

# What Xcode writes about the SDK and the build machine; the App Store
# refuses an upload without it.
sdk_version=$(xcrun --sdk $sdk --show-sdk-version)
sdk_build=$(xcrun --sdk $sdk --show-sdk-build-version)
xcode_version=$(xcodebuild -version | sed -n 's/^Xcode //p')
xcode_build=$(xcodebuild -version | sed -n 's/^Build version //p')
dt_xcode=$(echo "$xcode_version.0.0" | awk -F. '{ printf "%d%d%d", $1, $2, $3 }')
for entry in \
    "BuildMachineOSBuild $(sw_vers -buildVersion)" \
    "DTCompiler com.apple.compilers.llvm.clang.1_0" \
    "DTPlatformBuild $sdk_build" \
    "DTPlatformName $sdk" \
    "DTPlatformVersion $sdk_version" \
    "DTSDKBuild $sdk_build" \
    "DTSDKName $sdk$sdk_version" \
    "DTXcode $dt_xcode" \
    "DTXcodeBuild $xcode_build"; do
    /usr/libexec/PlistBuddy -c "Add :${entry%% *} string ${entry#* }" "$plist"
done
plutil -lint "$plist" >/dev/null
plutil -convert binary1 "$plist"

if [ $kind = simulator ]; then
    # The Simulator on Apple silicon runs only signed code; an ad-hoc
    # signature is enough.
    codesign --force --sign - "$app"
    echo "Built $app. Run it with:"
    echo "  open -a Simulator    # then start an iPhone or iPad in it"
    echo "  xcrun simctl install booted $app && xcrun simctl launch booted $bundle_id"
    exit 0
fi

if [ "$MALASDOH_IOS_IDENTITY" = - ]; then
    codesign --force --sign - "$app"
else
    cp "$MALASDOH_IOS_PROFILE" "$app/embedded.mobileprovision"
    security cms -D -i "$MALASDOH_IOS_PROFILE" > "$tmp/profile.plist"
    profile_id=$(/usr/libexec/PlistBuddy -c 'Print :Entitlements:application-identifier' "$tmp/profile.plist")
    case "$profile_id" in
    *."$bundle_id" | *.\*) ;;
    *) echo "the profile is for $profile_id, not $bundle_id: set MALASDOH_IOS_BUNDLE_ID" >&2; exit 1 ;;
    esac
    /usr/libexec/PlistBuddy -x -c 'Print :Entitlements' "$tmp/profile.plist" > "$tmp/entitlements.plist"
    codesign --force --sign "$MALASDOH_IOS_IDENTITY" --entitlements "$tmp/entitlements.plist" \
        --generate-entitlement-der "$app"
fi
codesign --verify --strict "$app"

if [ $kind = device ]; then
    echo "Built $app. Install it with: xcrun devicectl device install app --device <device> $app"
    exit 0
fi

# The App Store package.
sh "$here/check-privacy.sh" "$app"
mkdir "$tmp/Payload"
cp -R "$app" "$tmp/Payload/"
ipa=$root/target/ios/MalasDoh-$version-$build.ipa
rm -f "$ipa"
(cd "$tmp" && zip -qry "$ipa" Payload)
echo "Built $ipa (version $version, build $build)."
if [ "$MALASDOH_IOS_IDENTITY" = - ]; then
    echo "It is signed ad hoc, for checking only; the App Store needs your distribution identity."
else
    echo "Upload it with the Transporter app, or:"
    echo "  xcrun altool --upload-app --type ios --file $ipa --apiKey <key id> --apiIssuer <issuer id>"
fi
