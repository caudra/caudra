set -eu
user=$3
home=/home/$user
test "$(id -u -- "$user")" = 1000
test "$(id -g -- "$user")" = 1000
test "$(getent passwd -- "$user" | cut -d: -f6)" = "$home"
mountpoint -q /home
test "$(findmnt -n -o FSTYPE /home)" = ext4
test "$(stat -f -c %T /dev/shm)" = tmpfs
volatile=/run
if test "$2" = draft; then
    volatile="$volatile /tmp /var/tmp /var/log /root"
fi
for dir in $volatile; do
    test ! -L "$dir"
    mount -t tmpfs -o mode=755,nodev,nosuid tmpfs "$dir"
done
if test "$2" = draft; then
    chmod 1777 /tmp /var/tmp
    chmod 700 /root
    mkdir -p /var/log/apt
fi
mkdir -m700 /dev/shm/caudra
ln -sfnT /run/machine-id /etc/machine-id
tr -d '-' </proc/sys/kernel/random/uuid >/run/machine-id
test ! -L "$home"
if test "$1" = new; then
    test ! -e "$home"
    mkdir -m700 "$home"
    chown 1000:1000 "$home"
    runuser -u "$user" -- cp -R /etc/skel/. "$home/"
fi
test -d "$home"
test "$(stat -c %u:%g "$home")" = 1000:1000
