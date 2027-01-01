#!/bin/sh
# Assembles the PC preparer kits a Switch release attaches (docs/switch-updates.md).
# usage: sh packaging/switch/preparer/kits.sh TARGET_DIR EXPORTERS OUT
#   TARGET_DIR  cargo target directory holding <triple>/release/horizon-prepare[.exe]
#   EXPORTERS   an exporter bundle (horizon-prepare compile-exporters): server/, client/, manifest.json
#   OUT         where the four archives go
set -eu
[ $# = 3 ] || { echo "usage: sh $0 TARGET_DIR EXPORTERS OUT" >&2; exit 2; }
target=$(cd "$1" && pwd) exporters=$(cd "$2" && pwd)
mkdir -p "$3"
out=$(cd "$3" && pwd)
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../../.." && pwd)
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT

crlf() { awk '{ printf "%s\r\n", $0 }' "$1" >"$2"; }

for kit in windows-x64:x86_64-pc-windows-gnu linux-x64:x86_64-unknown-linux-musl \
    macos-arm64:aarch64-apple-darwin macos-x64:x86_64-apple-darwin; do
    name=horizon-prepare-26.3-${kit%%:*}
    dir=$stage/$name
    mkdir -p "$dir/exporters"
    git -C "$repo" archive HEAD tools mods/horizon/src/test/java crates/horizon-prepare \
        research-lock.json LICENSE LICENSES | tar -x -C "$dir"
    cp -R "$exporters/server" "$exporters/client" "$exporters/manifest.json" "$dir/exporters/"
    bin=$target/${kit#*:}/release/horizon-prepare
    case $name in
        *windows*)
            cp "$bin.exe" "$dir/"
            crlf "$here/Prepare.bat" "$dir/Prepare.bat"
            crlf "$here/README.txt" "$dir/README.txt"
            rm -f "$out/$name.zip"
            (cd "$stage" && python3 -m zipfile -c "$out/$name.zip" "$name")
            ;;
        *)
            script=prepare.sh
            case $name in *macos*) script=Prepare.command ;; esac
            cp "$bin" "$dir/"
            cp "$here/prepare.sh" "$dir/$script"
            chmod +x "$dir/$script" "$dir/horizon-prepare"
            cp "$here/README.txt" "$dir/"
            tar -czf "$out/$name.tar.gz" -C "$stage" "$name"
            ;;
    esac
done
ls -l "$out"/horizon-prepare-26.3-*
