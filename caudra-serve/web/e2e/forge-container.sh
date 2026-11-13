#!/usr/bin/env bash
# Starts or stops a disposable Gitea or Forgejo server over HTTPS for
# integrations-forge-live.pw.ts. Never used in CI.
#
#   e2e/forge-container.sh start [gitea|forgejo]
#   e2e/forge-container.sh stop [gitea|forgejo]
#
# `start` writes `export` lines for the spec, the token among them, to the
# owner-only file `$FORGE_OUT/env` and prints only its path. Source it before
# `bun e2e/run.ts integrations-forge-live.pw.ts`. FORGE_HOST must be the name
# this machine dials the Docker host by, as the certificate is issued for it.
set -euo pipefail

ACTION=${1:-}
KIND=${2:-gitea}
HOST=${FORGE_HOST:-localhost}
PORT=${FORGE_PORT:-3443}
NAME="caudra-forge-live-$KIND"
OUT=${FORGE_OUT:-${TMPDIR:-/tmp}/$NAME}
ADMIN=tester
REVIEWER=reviewer
TLS=/data/tls
READY_ATTEMPTS=90

case $KIND in
  gitea) IMAGE=docker.gitea.com/gitea:28.3.0 PREFIX=GITEA ;;
  forgejo) IMAGE=codeberg.org/forgejo/forgejo:17.0.1 PREFIX=FORGEJO ;;
  *) echo "Unknown kind $KIND. Use gitea or forgejo." >&2; exit 2 ;;
esac

stop() {
  docker rm -f -v "$NAME" >/dev/null 2>&1 || true
  rm -rf "$OUT"
}

cli() {
  docker exec -u git "$NAME" "$KIND" "$@"
}

start() {
  stop
  mkdir -p "$OUT"
  chmod 700 "$OUT"
  docker run -d --name "$NAME" -p "$PORT:3000" \
    -e "${PREFIX}__database__DB_TYPE=sqlite3" \
    -e "${PREFIX}__security__INSTALL_LOCK=true" \
    -e "${PREFIX}__service__DISABLE_REGISTRATION=true" \
    -e "${PREFIX}__server__PROTOCOL=https" \
    -e "${PREFIX}__server__DOMAIN=${HOST}" \
    -e "${PREFIX}__server__ROOT_URL=https://${HOST}:${PORT}/" \
    -e "${PREFIX}__server__CERT_FILE=${TLS}/cert.pem" \
    -e "${PREFIX}__server__KEY_FILE=${TLS}/key.pem" \
    -e "${PREFIX}__server__DISABLE_SSH=true" \
    --entrypoint sh "$IMAGE" \
    -c "mkdir -p ${TLS} && cd ${TLS} && ${KIND} cert --host ${HOST} >/dev/null 2>&1 && chown -R git:git ${TLS} && exec /usr/bin/entrypoint /usr/bin/s6-svscan /etc/s6" >/dev/null
  local ca="$OUT/ca.pem"
  for _ in $(seq "$READY_ATTEMPTS"); do
    if docker cp "$NAME:${TLS}/cert.pem" "$ca" >/dev/null 2>&1 \
      && curl -fsS --cacert "$ca" "https://${HOST}:${PORT}/api/v1/version" >/dev/null 2>&1; then
      break
    fi
    sleep 2
  done
  curl -fsS --cacert "$ca" "https://${HOST}:${PORT}/api/v1/version" >/dev/null
  for user in "$ADMIN" "$REVIEWER"; do
    local admin=()
    [[ $user == "$ADMIN" ]] && admin=(--admin)
    cli admin user create "${admin[@]}" --username "$user" --email "$user@example.invalid" \
      --password "$(openssl rand -hex 16)" --must-change-password=false >/dev/null
  done
  local token
  token=$(cli admin user generate-access-token --username "$ADMIN" --token-name live --scopes all --raw)
  (
    umask 077
    cat >"$OUT/env" <<EOF
export CAUDRA_E2E_FORGE_LIVE_KIND=$KIND
export CAUDRA_E2E_FORGE_LIVE_HOST=$HOST:$PORT
export CAUDRA_E2E_FORGE_LIVE_TOKEN=$token
export CAUDRA_E2E_FORGE_LIVE_REVIEWER=$REVIEWER
export CAUDRA_INTEGRATIONS_CA_FILE=$ca
EOF
  )
  echo "$OUT/env"
}

case $ACTION in
  start) start ;;
  stop) stop ;;
  *) echo "Usage: $0 start|stop [gitea|forgejo]" >&2; exit 2 ;;
esac
