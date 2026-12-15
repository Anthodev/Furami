#!/usr/bin/env bash

furami_apt_packages() {
    local -a packages=(
        ca-certificates curl build-essential binutils nasm python3-py7zr lld cmake ninja-build meson pkg-config python3 python3-jinja2
        git libvulkan-dev glslang-dev libgl-dev libegl-dev libx11-dev libxext-dev libxrandr-dev
        libxss-dev libxpresent-dev libxinerama-dev libxcursor-dev libxi-dev libxrender-dev libxcb1-dev libxcb-randr0-dev
        libxcb-present-dev libxcb-shm0-dev libxcb-xfixes0-dev libxcb-xinerama0-dev libxcb-xinput-dev
        libxcb-xkb-dev libxcb-keysyms1-dev libxcb-util-dev libxcb-image0-dev libxcb-icccm4-dev
        libxcb-render0-dev libxcb-render-util0-dev libxcb-shape0-dev libxcb-sync-dev
        libxcb-cursor-dev libxkbcommon-dev libxkbcommon-x11-dev libpulse-dev libasound2-dev
        libwayland-dev wayland-protocols libdrm-dev libgbm-dev libfontconfig1-dev libfreetype-dev
        libharfbuzz-dev libass-dev libpcre2-dev libzstd-dev zlib1g-dev libdouble-conversion-dev
        libglib2.0-dev libdbus-1-dev libx11-xcb-dev libv4l-dev
    )
    printf '%s\n' "${packages[@]}"
}

furami_apt_check_package_receipt() {
    cmp -s -- "$1" <(furami_apt_packages) || {
        printf 'APT direct package receipt differs from trusted list: %s\n' "$1" >&2
        return 1
    }
}

furami_apt_download() {
    _furami_apt_download /var/cache/apt/archives /apt-deb-cache /usr/lib/apt/apt-helper \
        _furami_apt_mirror_pool "$@"
}

_furami_apt_mirror_pool() {
    install -d -m 0700 -o _apt -- "$1"
}

_furami_apt_verify_file() {
    local file=$1 size=$2 hash=$3 actual
    [[ -f "$file" && ! -L "$file" ]] || return 1
    actual=$(stat -c '%s' -- "$file") && [[ "$actual" == "$size" ]] || return 1
    actual=$(sha256sum < "$file") && [[ "${actual%% *}" == "$hash" ]]
}

_furami_apt_copy_verified() {
    local source=$1 target=$2 size=$3 hash=$4
    [[ -f "$source" && ! -L "$source" ]] &&
        cp --no-dereference --reflink=auto -- "$source" "$target" &&
        _furami_apt_verify_file "$target" "$size" "$hash"
}

_furami_apt_fetch_mirror() (
    local helper=$1 url=$2 output=$3 size=$4 result reason
    set -o pipefail
    # Authorization errors and unknown helper failures are not mirror misses.
    if reason=$(
        if timeout --kill-after=2s 12s "$helper" -o Acquire::Retries=0 \
            -o Acquire::https::Timeout=8 -o Acquire::https::AllowRedirect=false \
            download-file "$url" "$output" 2>&1 | awk -v url="$url" '
                index($0, "E: Failed to fetch " url " ") == 1 {
                    detail = substr($0, length("E: Failed to fetch " url " ") + 1)
                    sub(/^ +/, "", detail)
                    if (detail ~ /^(Hash Sum mismatch|File has unexpected size)/) invalid = 1
                    else if (detail ~ /^404( |$)/) reason = 3
                    else if (detail ~ /^5[0-9][0-9]( |$)/) reason = 5
                    else if (detail ~ /^(Connection timed out|Operation timed out|Timeout)([ .,:]|$)/ ||
                             detail ~ /^Could not (connect|wait for server fd).*timed out/) reason = 4
                    else if (detail ~ /^(Could not connect to |Could not resolve |Temporary failure resolving |Connection failed|Connection refused|Connection reset by peer|Error reading from server|Network is unreachable)/) reason = 2
                }
                END { print invalid ? 6 : (reason ? reason : 1) }
            '; then
            exit 0
        else
            local -a statuses=("${PIPESTATUS[@]}")
            ((statuses[1] == 0)) || exit 1
            exit "${statuses[0]}"
        fi
    ); then
        return 0
    else
        result=$?
    fi
    [[ "$reason" != 6 ]] || return 1
    case "$result" in
        100) [[ "$reason" != 1 ]] || return 1 ;;
        124|137) reason=4 ;;
        *) return 1 ;;
    esac
    if [[ -e "$output" || -L "$output" ]]; then
        [[ -f "$output" && ! -L "$output" ]] || return 1
        local received
        received=$(stat -c '%s' -- "$output") && ((received < size)) || return 1
        rm -f -- "$output" || return 1
    fi
    case "$reason" in
        2|3|4|5) return "$reason" ;;
        *) return 1 ;;
    esac
)

_furami_apt_download() (
    local archives=$1 cache=$2 helper=$3 prepare_mirror_pool=$4
    shift 4
    export LC_ALL=C
    umask 077
    shopt -s dotglob nullglob

    local expected=${APT_DEBS_SHA256:-} snapshot=${APT_SNAPSHOT:-}
    local name_re='^[a-z0-9][a-z0-9.+-]*_([0-9]+%3a)?[0-9][a-zA-Z0-9.+~-]*_[a-z0-9]+\.deb$'
    [[ "$expected" =~ ^[0-9a-f]{64}$ && "$snapshot" =~ ^[0-9]{8}T[0-9]{6}Z$ ]] || {
        echo 'Invalid APT archive lock' >&2; return 1;
    }
    local -a existing=("$archives"/*.deb)
    [[ -d "$archives" && ! -L "$archives" && ${#existing[@]} == 0 ]] || {
        echo 'Expected an empty live APT archive cache' >&2; return 1;
    }

    local work cache_work='' staged
    work=$(mktemp -d -- "$archives/.furami-apt.XXXXXXXXXX") || return 1
    trap 'rm -rf -- "$work"; if [[ -n "$cache_work" ]]; then rm -rf -- "$cache_work"; fi' EXIT
    trap 'exit 1' HUP INT TERM
    staged="$work/archives"
    chmod 0711 "$work" && mkdir -m 0755 "$staged" || return 1
    local -a apt=(apt-get -o "Dir::Cache::archives=$staged" install --yes --no-install-recommends --download-only)
    local -a names=() missing=() pids=() batch=() retry=()
    local -a mirror_hosts=(mirrors.edge.kernel.org us.archive.ubuntu.com)
    local -a mirror_hits=(0 0) mirror_misses=(0 0)
    local -A paths=() sizes=() hashes=() seen_urls=()
    local name path hash actual line uri size
    local hits=0 fallback=0 result i mirror reason
    if [[ -e "$cache" || -L "$cache" ]]; then
        [[ -d "$cache" && ! -L "$cache" && -w "$cache" ]] || {
            echo 'Invalid shared APT archive cache' >&2; return 1;
        }
        local base="https://snapshot.ubuntu.com/ubuntu/$snapshot/"
        local pool_re='^pool/(main|universe)/[a-z0-9][a-z0-9.+-]*/[a-z0-9][a-z0-9.+-]*/[a-z0-9][a-zA-Z0-9_.+~-]*\.deb$'
        local plan_re="^'([^']+)' ([^ ]+) ([1-9][0-9]{0,14}) SHA256:([0-9a-f]{64})$"
        local decoded
        "${apt[@]}" -qq --print-uris -o Acquire::ForceHash=SHA256 -- "$@" > "$work/plan" 2>/dev/null || {
            echo 'APT could not plan the pinned archive closure' >&2; return 1;
        }
        if IFS= read -r -d '' line < "$work/plan"; then
            echo 'Malformed APT archive plan' >&2; return 1
        fi
        while IFS= read -r line || [[ -n "$line" ]]; do
            [[ "$line" =~ $plan_re ]] || { echo 'Malformed APT archive plan' >&2; return 1; }
            uri=${BASH_REMATCH[1]} name=${BASH_REMATCH[2]} size=${BASH_REMATCH[3]} hash=${BASH_REMATCH[4]}
            path=${uri#"$base"}
            decoded=${path//%2b/+}
            decoded=${decoded//%7e/"~"}
            [[ "$uri" == "$base"* && "$decoded" =~ $pool_re && "$name" =~ $name_re &&
               ! ${hashes[$name]+present} && ! ${seen_urls[$decoded]+present} ]] || {
                echo 'Unsafe or duplicate entry in APT archive plan' >&2; return 1;
            }
            names+=("$name")
            paths[$name]=$path
            sizes[$name]=$size hashes[$name]=$hash seen_urls[$decoded]=1
            printf '%s  /var/cache/apt/archives/%s\n' "$hash" "$name"
        done < "$work/plan" > "$work/planned-receipt" || return 1
        [[ ${#names[@]} -gt 0 ]] && sort -k2,2 -o "$work/planned-receipt" "$work/planned-receipt" &&
            actual=$(sha256sum < "$work/planned-receipt") && [[ "${actual%% *}" == "$expected" ]] || {
                echo 'Planned APT archive receipt differs from lock' >&2; return 1;
            }

        for name in "${names[@]}"; do
            hash=${hashes[$name]}
            path="$cache/$hash.deb"
            if [[ -e "$path" || -L "$path" ]]; then
                _furami_apt_copy_verified "$path" "$staged/$name" "${sizes[$name]}" "$hash" || {
                        echo 'Invalid entry in shared APT archive cache' >&2; return 1;
                    }
                ((hits += 1))
            else
                missing+=("$name")
            fi
        done

        if ((${#missing[@]})); then
            "$prepare_mirror_pool" "$work/mirror" || return 1
        fi
        local offset=0 hard_failure
        while ((offset < ${#missing[@]})); do
            batch=("${missing[@]:offset:8}")
            ((offset += ${#batch[@]}))
            for mirror in "${!mirror_hosts[@]}"; do
                pids=()
                retry=()
                hard_failure=0
                for name in "${batch[@]}"; do
                    _furami_apt_fetch_mirror "$helper" \
                        "https://${mirror_hosts[mirror]}/ubuntu/${paths[$name]}" \
                        "$work/mirror/$name" "${sizes[$name]}" &
                    pids+=("$!")
                done
                for i in "${!pids[@]}"; do
                    name=${batch[i]}
                    if wait "${pids[i]}"; then
                        # Copy before verifying: _apt can still write its download inode.
                        if _furami_apt_copy_verified "$work/mirror/$name" "$staged/$name" \
                            "${sizes[$name]}" "${hashes[$name]}"; then
                            ((mirror_hits[mirror] += 1))
                            continue
                        fi
                        result=1
                    else
                        result=$?
                    fi
                    case "$result" in
                        2) reason='transport error' ;;
                        3) reason='HTTP 404 (missing)' ;;
                        4) reason='timed out' ;;
                        5) reason='HTTP 5xx' ;;
                        *) reason='download or integrity check failed'; hard_failure=1 ;;
                    esac
                    printf 'APT mirror %s: %s: %s\n' "${mirror_hosts[mirror]}" "$name" "$reason" >&2
                    ((mirror_misses[mirror] += 1))
                    retry+=("$name")
                done
                ((hard_failure == 0)) || return 1
                batch=("${retry[@]}")
                ((${#batch[@]})) || break
            done
        done
        local mirrors=$((mirror_hits[0] + mirror_hits[1]))
        fallback=$((${#missing[@]} - mirrors))
        for mirror in "${!mirror_hosts[@]}"; do
            printf 'APT mirror %s: %d verified, %d unavailable\n' \
                "${mirror_hosts[mirror]}" "${mirror_hits[mirror]}" "${mirror_misses[mirror]}"
        done
        printf 'APT archive plan: %d cached, %d mirrored, %d left for the pinned snapshot\n' \
            "$hits" "$mirrors" "$fallback"
    else
        fallback=1
    fi
    if ((fallback)); then
        "${apt[@]}" -- "$@" >/dev/null 2>&1 || {
            echo 'APT could not download the pinned snapshot archives' >&2; return 1;
        }
    fi

    local -a downloaded=("$staged"/*.deb)
    [[ ${#downloaded[@]} -gt 0 ]] || { echo 'APT produced no archives' >&2; return 1; }
    for path in "${downloaded[@]}"; do
        name=${path##*/}
        [[ "$name" =~ $name_re && -f "$path" && ! -L "$path" ]] || {
            echo 'Unexpected file in staged APT archives' >&2; return 1;
        }
    done
    sha256sum -- "${downloaded[@]}" > "$work/received" || return 1
    while read -r hash path; do
        printf '%s  /var/cache/apt/archives/%s\n' "$hash" "${path##*/}"
    done < "$work/received" > "$work/receipt" || return 1
    actual=$(sha256sum < "$work/receipt") && [[ "${actual%% *}" == "$expected" ]] || {
        echo 'Downloaded APT archive receipt differs from lock' >&2; return 1;
    }

    if ((${#missing[@]})); then
        cache_work=$(mktemp -d -- "$cache/.furami-apt.XXXXXXXXXX") || return 1
        for name in "${missing[@]}"; do
            hash=${hashes[$name]}
            cp --reflink=auto -- "$staged/$name" "$cache_work/$hash.deb" &&
                mv -fT -- "$cache_work/$hash.deb" "$cache/$hash.deb" || return 1
        done
    fi
    for path in "${downloaded[@]}"; do
        mv -T -- "$path" "$archives/${path##*/}" || return 1
    done
    printf 'Verified %d APT archives against the locked receipt\n' "${#downloaded[@]}"
)
