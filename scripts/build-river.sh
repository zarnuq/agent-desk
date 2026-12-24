#!/bin/sh
# Build a private river with patches/river applied, from Portage's cached sources.
#
# river 0.5.2 ends, and every app of the session with it, when a window closes before it was ever
# shown: patches/river/focus-of-unmapped-window.patch says why. Sessions use the result instead of
# /usr/bin/river, which stays as it is. No downloads, no elevation.
#
#     scripts/build-river.sh [FOLDER]     default ~/.cache/agent-desk/river
set -eu
version=0.5.2
zig=${ZIG:-/usr/bin/zig-bin-0.17.1}
files=${DISTDIR:-/var/cache/distfiles}
patch=$(realpath "$(dirname "$0")")/../patches/river/focus-of-unmapped-window.patch
out=${1:-${XDG_CACHE_HOME:-$HOME/.cache}/agent-desk/river}

work=$(mktemp -d "${TMPDIR:-/tmp}/agent-river-XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir "$work/river" "$work/packages"
tar -xf "$files/river-$version.tar.gz" -C "$work/river" --strip-components=1
patch -d "$work/river" -p1 < "$patch"
# What build.zig.zon names, under the names it uses.
grep -o '\.hash = "[^"]*"' "$work/river/build.zig.zon" | cut -d'"' -f2 | while read -r name; do
    mkdir "$work/packages/$name"
    tar -xf "$files/$name.tar.gz" -C "$work/packages/$name" --strip-components=1
done
(cd "$work/river" && ZIG_GLOBAL_CACHE_DIR="$work/cache" ZIG_LOCAL_CACHE_DIR="$work/cache" "$zig" build --system "$work/packages" --prefix "$work/out" \
    -Doptimize=ReleaseSafe -Dpie=true -Dxwayland=true -Dman-pages=false)
mkdir -p "$out"
cp -r "$work/river/LICENSES" "$out/"
# Beside it first: a desktop that runs keeps the one it has.
cp "$work/out/bin/river" "$out/river.new"
mv "$out/river.new" "$out/river"
"$out/river" -version
echo "$out/river"
