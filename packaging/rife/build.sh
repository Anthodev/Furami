#!/usr/bin/env bash
set -euo pipefail

usage() {
    echo "Usage: bash packaging/rife/build.sh /abs/new-output /abs/source-cache [jobs]" >&2
    exit 2
}
[[ $# == 2 || $# == 3 ]] || usage
output=$1
cache=$2
jobs=${3:-2}
[[ $output == /* && $cache == /* && $jobs =~ ^[1-9][0-9]*$ ]] || usage
recipe=$(cd -- "$(dirname -- "$0")" && pwd)
# Create a fresh output; never overwrite a previous build or a user installation.
mkdir -- "$output"
mkdir -p -- "$cache"
work=$(mktemp -d -- "${TMPDIR:-/tmp}/furami-rife-build.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT

verify() {
    printf '%s  %s\n' "$1" "$2" | sha256sum --check --status
}
while read -r sha name url; do
    [[ -z $sha || $sha == \#* ]] && continue
    cached="$cache/$sha"
    if [[ ! -e $cached ]]; then
        curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' --connect-timeout 30 --max-time 600 --retry 2 --output "$work/fetch" "$url"
        verify "$sha" "$work/fetch" || { echo "Invalid source: $name" >&2; exit 1; }
        # The final cache name is published only after the entire file was copied.
        temp=$(mktemp -- "$cache/.fetch.XXXXXXXX")
        cp -- "$work/fetch" "$temp"
        mv -T -- "$temp" "$cached"
    fi
    mkdir -p -- "$work/$(dirname -- "$name")"
    cp -- "$cached" "$work/$name"
    verify "$sha" "$work/$name" || { echo "Invalid cached source: $name" >&2; exit 1; }
done < "$recipe/sources.lock"

mkdir -p -- "$work/ncnn/glslang"
tar -xzf "$work/ncnn.tar.gz" --strip-components=1 -C "$work/ncnn"
tar -xzf "$work/glslang.tar.gz" --strip-components=1 -C "$work/ncnn/glslang"
cmake -S "$recipe" -B "$work/build" -DCMAKE_BUILD_TYPE=Release -DFURAMI_RIFE_SOURCE="$work/rife" -DFURAMI_NCNN_SOURCE="$work/ncnn"
cmake --build "$work/build" --target furami-rife-helper --parallel "$jobs"
install -m 0755 "$work/build/furami-rife-helper" "$output/furami-rife-helper"
install -Dm0644 "$work/rife/LICENSE" "$output/licenses/rife-ncnn-vulkan.txt"
install -m0644 "$work/ncnn/LICENSE.txt" "$output/licenses/ncnn.txt"
install -m0644 "$work/ncnn/glslang/LICENSE.txt" "$output/licenses/glslang.txt"
install -m0644 "$recipe/../../LICENSE" "$output/licenses/furami.txt"
install -m0644 "$recipe/sources.lock" "$output/sources.lock"
