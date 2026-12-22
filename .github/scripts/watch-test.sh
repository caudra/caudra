set -eu

"$@" &
tests=$!
while sleep 10 && kill -0 "$tests" 2>/dev/null; do
  memory=$(awk '/^MemAvailable:/ {print int($2 / 1024)}' /proc/meminfo)
  swap=$(awk '/^SwapTotal:/ {total = $2} /^SwapFree:/ {free = $2} END {print int((total - free) / 1024)}' /proc/meminfo)
  disk=$(df -BM --output=avail / | tail -1 | tr -dc 0-9)
  echo "resources: ${memory} MiB memory available, ${swap} MiB swap used, ${disk} MiB free on /"
  if [ "$memory" -lt 1024 ] || [ "$disk" -lt 2048 ]; then
    echo "::error::stopped $1 before the runner ran out of memory or disk"
    ps -eo rss,comm --sort=-rss | head -15
    du -sh target ~/.cache/sccache 2>/dev/null || true
    pkill -P "$tests" || true
    kill "$tests" || true
    exit 1
  fi
done
wait "$tests"
