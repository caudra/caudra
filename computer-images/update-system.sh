set -eu
mode=$1
etc=${CAUDRA_UPDATE_ETC:-/etc}
parts=${CAUDRA_UPDATE_PARTS:-/run/caudra-update}
rea=${CAUDRA_UPDATE_REA:-/usr/local/bin/rea}
npm_cache=${CAUDRA_UPDATE_NPM_CACHE:-/var/cache/caudra-npm}
ID=
ID_LIKE=
. "$etc/os-release"
manager=
for id in $ID $ID_LIKE; do
    case $id in
        debian | ubuntu) manager=apt ;;
        fedora | rhel | centos) manager=dnf ;;
        alpine) manager=apk ;;
        arch) manager=pacman ;;
        *) continue ;;
    esac
    break
done
test -n "$manager" || exit 3
if test "$mode" = check; then
    echo "$ID"
    exit 0
fi

packages() {
    case $manager in
        apt) dpkg-query -W -f '${Package} ${Version} ${Architecture}\n' ;;
        dnf) rpm -qa ;;
        apk) apk info -v ;;
        pacman) pacman -Q ;;
    esac | sort | cksum
}

rea_version() {
    timeout -k 10 60 "$rea" --version </dev/null || true
}

before=$(packages)
case $manager in
    apt)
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
if test -x "$rea"; then
    before=$(rea_version)
    if npm_config_prefix=${rea%/bin/rea} npm_config_cache=$npm_cache timeout -k 10 600 "$rea" update </dev/null; then
        test "$(rea_version)" = "$before" || changed=1
    else
        printf '\ncaudra-warning: %s\n' "The system packages are up to date, but the REA update failed."
    fi
    rm -rf "$npm_cache" || true
fi
test -n "$changed" || exit 4
