set -eu
uid=$(id -u -- "$1")
if [ "$uid" = 0 ]; then
    echo "restrict-admin: $1 is root" >&2
    exit 1
fi
while read -r _ _ _ _ target options _; do
    case ",$options," in
        *,nosuid,*) ;;
        *) mount -o "remount,bind,nosuid,$options" "$target" ;;
    esac
done </proc/self/mountinfo
while read -r _ _ _ _ target options _; do
    case ",$options," in
        *,nosuid,*) ;;
        *)
            echo "restrict-admin: $target still honours set-user-ID programs" >&2
            exit 1
            ;;
    esac
done </proc/self/mountinfo
