#!/bin/sh
# Checks that the privacy manifest declares every "required reason" API the
# built program uses, as App Store Connect does when a build is uploaded.
#
#   ios/check-privacy.sh path/to/MalasDoh.app
#
# Looks for the system calls by name (undefined symbols) and for the
# Objective-C names (class, selector and key names, which objc2 looks up as
# strings). Fails when a category is used but not declared; says so when one
# is declared but not seen, which is allowed.
set -eu
app=$1
binary=$app/MalasDoh
manifest=$app/PrivacyInfo.xcprivacy
[ -f "$manifest" ] || { echo "no PrivacyInfo.xcprivacy in $app"; exit 1; }

symbols=$( (xcrun nm -u "$binary" 2>/dev/null || nm -u "$binary") | awk '{ print $NF }')
names=$(strings -a "$binary")

uses() { # category, symbol regex, string regex
    found=""
    if [ -n "$2" ]; then
        found=$(printf '%s\n' "$symbols" | grep -E "^($2)\$" | sort -u || true)
    fi
    if [ -n "$3" ]; then
        found="$found $(printf '%s\n' "$names" | grep -oE "$3" | sort -u || true)"
    fi
    found=$(echo $found)
    if [ -n "$found" ]; then
        echo "$1: $found"
        used="$used $1"
    fi
}
used=""
uses FileTimestamp '_(f|l)?stat(at)?(\$INODE64)?|_f?getattrlist(at|bulk)?' \
    'NSFile(Creation|Modification)Date|NSURL(ContentModification|Creation)DateKey'
uses SystemBootTime '_mach_absolute_time' 'systemUptime'
uses DiskSpace '_f?statv?fs(64)?(\$INODE64)?' \
    'NSFileSystem(Free)?Size|NSURLVolume(Available|Total)Capacity[A-Za-z]*Key'
uses ActiveKeyboards '' 'activeInputModes'
uses UserDefaults '' 'NSUserDefaults'

status=0
for category in $used; do
    if ! grep -q "NSPrivacyAccessedAPICategory$category<" "$manifest"; then
        echo "error: uses $category but PrivacyInfo.xcprivacy does not declare it"
        status=1
    fi
done
for category in $(grep -oE 'NSPrivacyAccessedAPICategory[A-Za-z]+' "$manifest" | sed 's/NSPrivacyAccessedAPICategory//'); do
    case " $used " in
    *" $category "*) ;;
    *) echo "note: declares $category, which the program does not seem to use" ;;
    esac
done
[ $status = 0 ] && echo "privacy manifest: ok"
exit $status
