set -eu
test "$(id -u ubuntu)" = 1000
test "$(id -g ubuntu)" = 1000
test "$(getent passwd ubuntu | cut -d: -f6)" = /home/ubuntu
mountpoint -q /home
test "$(findmnt -n -o FSTYPE /home)" = ext4
test "$(stat -f -c %T /dev/shm)" = tmpfs
for dir in /run /tmp /var/tmp /var/log /root; do
    test ! -L "$dir"
    mount -t tmpfs -o mode=755,nodev,nosuid tmpfs "$dir"
done
chmod 1777 /tmp /var/tmp
chmod 700 /root
mkdir -m700 /dev/shm/caudra
mkdir -p /var/log/apt
ln -sfnT /run/machine-id /etc/machine-id
tr -d '-' </proc/sys/kernel/random/uuid >/run/machine-id
test ! -L /home/ubuntu
if test "$1" = new; then
    test ! -e /home/ubuntu
    mkdir -m700 /home/ubuntu
    chown ubuntu:ubuntu /home/ubuntu
    runuser -u ubuntu -- cp -R /etc/skel/. /home/ubuntu/
fi
test -d /home/ubuntu
test "$(stat -c %u:%g /home/ubuntu)" = 1000:1000
