set -eu
mode=$1
etc=${CAUDRA_UPDATE_ETC:-/etc}
parts=${CAUDRA_UPDATE_PARTS:-/run/caudra-update}
owner=${CAUDRA_UPDATE_OWNER:-0}
scripts=$etc/caudra/upgrade.d
script_minutes=10
running=$parts.script
if test "$mode" = stop; then
    test ! -f "$running" || kill -KILL "-$(cat "$running")" 2>/dev/null || true
    rm -f "$running"
    exit 0
fi
ID=
ID_LIKE=
test ! -f "$etc/os-release" || . "$etc/os-release"
manager=
for id in $ID $ID_LIKE; do
    case $id in
        debian | ubuntu) manager=apt-get ;;
        fedora | rhel | centos) manager=dnf ;;
        alpine) manager=apk ;;
        arch) manager=pacman ;;
        *) continue ;;
    esac
    break
done
command -v "$manager" >/dev/null || manager=
if test -z "$manager"; then
    ID=
    test -n "$(ls "$scripts" 2>/dev/null)" || exit 3
fi
if test "$mode" = check; then
    echo "$ID"
    exit 0
fi

packages() {
    case $manager in
        apt-get) dpkg-query -W -f '${Package} ${Version} ${Architecture}\n' ;;
        dnf) rpm -qa ;;
        apk) apk info -v ;;
        pacman) pacman -Q ;;
    esac | sort | cksum
}

warn() {
    printf '\ncaudra-warning: %s\n' "$1"
}

root_only() {
    test -n "$(find "$1" -prune -type "$2" -user "$owner" ! -perm -020 ! -perm -002)"
}

run_scripts() {
    for directory in "$etc" "$etc/caudra" "$scripts"; do
        if ! root_only "$directory" d; then
            warn "The upgrade scripts did not run. Only root may own and change $directory."
            return
        fi
    done
    for script in "$scripts"/*; do
        test -e "$script" || test -L "$script" || continue
        name=${script##*/}
        if ! root_only "$script" f || ! test -x "$script"; then
            warn "The upgrade script $name did not run. It must be an executable file that only root owns and can change."
            continue
        fi
        echo "Running the upgrade script $name"
        code=0
        HOME=/root PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
            timeout -k 10 "$((script_minutes * 60))" "$script" </dev/null &
        group=$!
        echo "$group" >"$running"
        wait "$group" || code=$?
        kill -KILL "-$group" 2>/dev/null || true
        rm -f "$running"
        case $code in
            0) changed=1 ;;
            4) ;;
            124 | 137 | 143) warn "The upgrade script $name was stopped after $script_minutes minutes." ;;
            *) warn "The upgrade script $name failed (exit code $code)." ;;
        esac
    done
}

before=$(packages)
case $manager in
    apt-get)
        export DEBIAN_FRONTEND=noninteractive
        sources=
        if test "$mode" = mirrors && test "$ID" = kali; then
            rm -rf "$parts"
            mkdir -m700 "$parts"
            for file in "$etc"/apt/sources.list "$etc"/apt/sources.list.d/*.list "$etc"/apt/sources.list.d/*.sources; do
                test -f "$file" || continue
                name=${file##*/}
                test "$name" != sources.list || name=main.list
                sed 's#://http\.kali\.org/#://kali.download/#g' "$file" >"$parts/$name"
            done
            sources="-o Dir::Etc::SourceList=/dev/null -o Dir::Etc::SourceParts=$parts"
        fi
        apt-get $sources update || exit 1
        apt-get $sources -y -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold full-upgrade || exit 1
        apt-get clean || exit 1
        ;;
    dnf) dnf -y upgrade --refresh || exit 1 ;;
    apk) apk upgrade --update-cache || exit 1 ;;
    pacman) pacman -Syu --noconfirm || exit 1 ;;
esac
changed=
test "$(packages)" = "$before" || changed=1
test ! -d "$scripts" || run_scripts
test -n "$changed" || exit 4
