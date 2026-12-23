set -eu
PATH=/usr/sbin:/usr/bin:/sbin:/bin
for name in $(env | sed -n 's/^\([A-Za-z_][A-Za-z0-9_]*\)=.*/\1/p'); do
    test "$name" = PATH || unset "$name"
done
export PATH LC_ALL=C
umask 022
root=/opt/caudra-node
mountinfo=/proc/self/mountinfo
uid=0
gid=0
arch=$(uname -m)
stage=$root/staging
archive=$stage/caudra.tar.gz
work=$stage/work
versions=$root/versions
active=$root/active
command=$root/caudra
compact_licenses="ATTRIBUTION.txt LICENSE NOTICE THIRD_PARTY_NOTICES.txt attribution.tar.gz manifest.json "

fail() {
    echo "install-node: $2" >&2
    exit "$1"
}

test "$#" = 5 || fail 2 "usage: caudra-install-node check|activate|prepare|install TAG TARGET ARCHIVE_SHA256 BINARY_SHA256"
action=$1
tag=$2
target=$3
archive_sha256=$4
binary_sha256=$5
case $action in
    check | activate | prepare | install) ;;
    *) fail 2 "unknown action: $action" ;;
esac
case $tag in
    *[!0-9A-Za-z.+-]*) fail 2 "invalid tag: $tag" ;;
esac
printf '%s\n' "$tag" | grep -Eqx 'v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?(\+[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?' ||
    fail 2 "invalid tag: $tag"
for digest in "$archive_sha256" "$binary_sha256"; do
    case $digest in
        *[!0-9a-f]*) fail 2 "invalid SHA-256 digest: $digest" ;;
    esac
    test "${#digest}" = 64 || fail 2 "invalid SHA-256 digest: $digest"
done
case $target in
    x86_64-unknown-linux-musl) machine=62 ;;
    aarch64-unknown-linux-musl) machine=183 ;;
    *) fail 2 "unsupported target: $target" ;;
esac
test "${target%%-*}" = "$arch" || fail 3 "$target does not run on this $arch computer"
build="$tag $target $archive_sha256 $binary_sha256"
binary=$versions/$tag/bin/caudra

mounted() {
    awk -v root="$root" -v writable="$1" '
        {
            for (i = 7; i < NF && $i != "-"; i++);
            type = $(i + 1)
            source = $(i + 2)
        }
        device != "" && ($5 == "/" || index(root, $5 "/") == 1) { shadowed = 1 }
        $5 == "/" { system_device = $3 }
        $5 == "/home" { home_device = $3 }
        $5 == root {
            device = $3
            disk = $4 == "/" && type == "ext4" && source ~ /^\/dev\//
            options = "," $6 ","
        }
        index($5, root "/") == 1 { nested = 1 }
        END {
            exit !(disk && !shadowed && !nested && device != system_device && device != home_device &&
                options !~ /,noexec,/ && (writable == "" || options !~ /,ro,/))
        }
    ' "$mountinfo"
}

unsafe() {
    find "$@" \( ! -uid "$uid" -o ! -gid "$gid" -o -perm /022 -o ! \( -type f -o -type d \) \) -print
}

field() {
    value=$(od -An -tu"$2" -j"$1" -N"$2" -v "$file" | tr -d ' ') && test -n "$value" && echo "$value"
}

elf() {
    file=$1
    set -- $(od -An -tu1 -N20 -v "$file")
    test "$#" = 20 && test "$1 $2 $3 $4 $5 $6 $7" = "127 69 76 70 2 1 1" &&
        { test "${17}" = 2 || test "${17}" = 3; } && test "${18}" = 0 &&
        test "$((${19} + ${20} * 256))" = "$machine" &&
        offset=$(field 32 8) && count=$(field 56 2) && test "$(field 54 2)" = 56 &&
        test "$offset" -le 4096 && test "$count" -ge 1 && test "$count" -le 64 || return 1
    while test "$count" -gt 0; do
        count=$((count - 1))
        segment=$(field $((offset + count * 56)) 4) && test "$segment" != 3 || return 1
    done
}

verified() {
    dir=$1
    test -d "$dir" && listing=$(unsafe "$dir") && test -z "$listing" &&
        test "$(ls -A "$dir" | tr '\n' ' ')" = "bin build sha256sums share " &&
        test "$(cat "$dir/build")" = "$build" &&
        grep -qx "$binary_sha256  bin/caudra" "$dir/sha256sums" &&
        test "$(cut -c67- "$dir/sha256sums" | sort)" = "$(cd "$dir" && find bin share -type f | sort)" &&
        (cd "$dir" && sha256sum --quiet --strict -c sha256sums) >/dev/null 2>&1 &&
        test -n "$(find "$dir/bin/caudra" -perm 755)" &&
        elf "$dir/bin/caudra"
}

inspect() {
    tar tzf "$archive" >"$work/entries" && tar tvzf "$archive" >"$work/types" &&
        test "$(wc -c <"$work/entries")" -le 16777216 || return 1
    awk '
        { name = $0; sub(/^\.\//, "", name); sub(/\/$/, "", name) }
        name ~ /[[:cntrl:]\\:]/ || name ~ /(^|\/)\.\.?($|\/)/ || name ~ /\/\// ||
            (name != "caudra" && name != "licenses" && name !~ /^licenses\//) || seen[name]++ { exit 1 }
        END { if (NR > 100000) exit 1 }
    ' "$work/entries" || return 1
    awk -v count="$(wc -l <"$work/entries")" '
        substr($0, 1, 1) !~ /^[-d]$/ { exit 1 }
        {
            size = $2 ~ /^[0-9]+$/ ? $5 : $3
            if (size !~ /^[0-9]+$/ || size + bytes > 2147483648) exit 1
            bytes += size
            entries++
        }
        END { if (entries != count) exit 1 }
    ' "$work/types"
}

licensed() {
    dir=$1
    test -s "$dir/manifest.json" && test -s "$dir/ATTRIBUTION.txt" && test -s "$dir/NOTICE" || return 1
    case $(head -n 1 "$dir/ATTRIBUTION.txt") in
        "CAUDRA-ATTRIBUTION compact-v2") schema=2 ;;
        "CAUDRA-ATTRIBUTION "*) return 1 ;;
        *) schema=1 ;;
    esac
    awk -v schema="$schema" -v target="$target" '
        $0 == "  \"schema_version\": " schema "," { schema_found = 1 }
        $0 == "  \"layout\": \"compact\"," { compact = 1 }
        $0 == "  \"target\": \"" target "\"" || $0 == "  \"target\": \"" target "\"," { target_found = 1 }
        /^      "path": "/ {
            split($0, part, "\"")
            name = part[4]
            if (name !~ /^(LICENSE|NOTICE|THIRD_PARTY_NOTICES[.]txt|ATTRIBUTION[.]txt|attribution[.]tar[.]gz)$/ || seen[name]++) exit 1
        }
        name != "" && /^      "sha256": "[0-9a-f]+",$/ {
            split($0, part, "\"")
            print part[4] "  " name
            name = ""
        }
        END { exit !(schema_found && target_found && (schema == 1 || compact)) }
    ' "$dir/manifest.json" >"$work/licenses" || return 1
    test "$schema" = 2 || return 0
    test "$(ls -A "$dir" | tr '\n' ' ')" = "$compact_licenses" && test "$(wc -l <"$work/licenses")" = 5 &&
        (cd "$dir" && sha256sum --quiet --strict -c "$work/licenses") >/dev/null 2>&1 &&
        gzip -t "$dir/attribution.tar.gz"
}

mounted "$(test "$action" = check || echo writable)" || fail 3 "$root is not this computer's own Caudra disk"
if test "$action" = check; then
    listing=$(unsafe "$root" "$versions" "$active" -maxdepth 0) && test -z "$listing" &&
        test "$(cat "$active")" = "$build" && verified "$versions/$tag" || fail 4 "$tag is not installed"
    echo "$binary"
    exit 0
fi

test ! -L "$versions" && test ! -L "$active" || fail 1 "unexpected link on the Caudra disk"
mkdir -p "$versions"
listing=$(unsafe "$root" "$versions" -maxdepth 0) && test -z "$listing" || fail 1 "$root is not private to root"
chmod 755 "$root" "$versions"
if test "$action" = prepare; then
    rm -rf -- "$stage"
    mkdir -m 700 -- "$stage"
    (umask 077 && : >"$archive")
    echo "$archive"
    exit 0
fi

if test "$action" = activate; then
    verified "$versions/$tag" || fail 4 "$tag is not installed"
fi
current=
if test -f "$active"; then
    read -r current _ <"$active" || :
fi
for dir in "$versions"/*; do
    case ${dir##*/} in
        "$tag" | "$current") ;;
        *) rm -rf -- "$dir" ;;
    esac
done
if test "$action" = install && ! verified "$versions/$tag"; then
    test -f "$archive" && listing=$(unsafe "$stage" "$archive" -maxdepth 0) && test -z "$listing" ||
        fail 4 "no archive is staged for $tag"
    test "$(sha256sum <"$archive")" = "$archive_sha256  -" || {
        rm -f -- "$archive"
        fail 4 "the staged archive is incomplete or is not $tag"
    }
    trap 'rm -rf -- "$work"' EXIT
    trap 'exit 1' HUP INT TERM
    rm -rf -- "$work"
    mkdir -- "$work" "$work/payload"
    inspect || fail 1 "the archive holds unsafe, unexpected or oversized entries"
    tar -xzf "$archive" -C "$work/payload" --no-same-owner --no-same-permissions || fail 1 "cannot extract the archive"
    tree=$work/tree
    mkdir -p -- "$tree/bin" "$tree/share/licenses"
    test -f "$work/payload/caudra" && test -d "$work/payload/licenses" || fail 1 "the archive lacks caudra or its licenses"
    mv -- "$work/payload/caudra" "$tree/bin/caudra"
    mv -- "$work/payload/licenses" "$tree/share/licenses/caudra"
    licensed "$tree/share/licenses/caudra" || fail 1 "the archive's license bundle is incomplete or is not for $target"
    find "$tree" -type d -exec chmod 755 {} +
    find "$tree" -type f -exec chmod 644 {} +
    chmod 755 "$tree/bin/caudra"
    (cd "$tree" && find bin share -type f -exec sha256sum {} +) >"$tree/sha256sums"
    echo "$build" >"$tree/build"
    verified "$tree" || fail 1 "the archive's caudra binary is not the $target build of $tag"
    rm -rf -- "$versions/$tag"
    mv -- "$tree" "$versions/$tag"
fi
sync -f "$root"
rm -rf -- "$command.new"
ln -s -- "versions/$tag/bin/caudra" "$command.new"
mv -fT -- "$command.new" "$command"
rm -rf -- "$active.new"
echo "$build" >"$active.new"
mv -fT -- "$active.new" "$active"
sync -f "$root"
rm -rf -- "$stage"
echo "$binary"
