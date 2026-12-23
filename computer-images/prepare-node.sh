set -eu
export PATH=/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C
umask 077
user=$1
case "$user" in ubuntu|kali) ;; *) exit 1 ;; esac
home=/home/$user
test "$(id -u -- "$user")" = 1000
test "$(id -g -- "$user")" = 1000
test "$(getent passwd -- "$user" | cut -d: -f6)" = "$home"
test "$(realpath -e -- "$home")" = "$home"
test "$(stat -c %u:%g "$home")" = 1000:1000
install=/opt/caudra-node
state=/var/lib/caudra-node
for disk in "$install" "$state"; do
    test "$(realpath -e -- "$disk")" = "$disk"
    test "$(findmnt -n -o FSTYPE --mountpoint "$disk")" = ext4
    test "$(stat -c %u:%g "$disk")" = 0:0
    test -z "$(find "$disk" -maxdepth 0 -perm /022 -print)"
    options=$(findmnt -n -o VFS-OPTIONS --mountpoint "$disk")
    case ,$options, in *,nosuid,*) ;; *) exit 1 ;; esac
    case ,$options, in *,nodev,*) ;; *) exit 1 ;; esac
    case ,$options, in *,noexec,*) test "$disk" = "$state" ;; *) test "$disk" = "$install" ;; esac
done
test "$(stat -c %d "$install")" != "$(stat -c %d "$state")"
source=$state/user
target=$home/.caudra-managed
test ! -L "$source"
if test ! -e "$source"; then
    test "${2:-}" != verify
    mkdir "$source"
    chown 1000:1000 "$source"
fi
test -d "$source"
test "$(stat -c %u:%g:%a "$source")" = 1000:1000:700
test ! -L "$target"
if ! mountpoint -q "$target"; then
    test "${2:-}" != verify
    if test ! -e "$target"; then mkdir "$target"; fi
    test -d "$target"
    (
        cd -P -- "$target"
        test "$(pwd -P)" = "$target"
        test "$(stat -c %u:%g:%a .)" = 0:0:700
        test -z "$(find . -mindepth 1 -maxdepth 1 -print -quit)"
        mount --no-canonicalize --bind "$source" .
    )
fi
test "$(stat -c %d:%i "$source")" = "$(stat -c %d:%i "$target")"
test "$(stat -c %d "$target")" != "$(stat -c %d "$home")"
test "$(findmnt -n -o VFS-OPTIONS --mountpoint "$target")" = "$(findmnt -n -o VFS-OPTIONS --mountpoint "$state")"
