#!/usr/bin/env bash
# GitHub-hosted Linux runner; only synthetic data and local PostgreSQL.
set -euo pipefail
umask 077
[[ ${KEPLER_ENV:-} == test ]] || { echo 'Smoke requires test environment' >&2; exit 1; }
: "${DATABASE_URL:?missing runtime test URL}"
: "${ADMIN_DATABASE_URL:?missing admin test URL}"
[[ $DATABASE_URL =~ ^postgres://kepler_runtime:[^@]+@localhost:5432/kepler_test$ && $ADMIN_DATABASE_URL =~ ^postgres://kepler_owner:[^@]+@localhost:5432/kepler_test$ ]] || { echo 'CI loopback database URLs required' >&2; exit 1; }
[[ $(psql -XAt "$DATABASE_URL" -v ON_ERROR_STOP=1 -c 'SELECT current_database()') == kepler_test ]] || exit 1
[[ $(psql -XAt "$ADMIN_DATABASE_URL" -v ON_ERROR_STOP=1 -c 'SELECT current_database()') == kepler_test ]] || exit 1
image=${1:?provide local runtime image}
admin=target/release/kepler-payments-admin
name=kepler-ci-smoke-$$
work=$(mktemp -d)
grant_active=0
cleanup() {
  docker rm -f "$name" >/dev/null 2>&1 || true
  if [[ $grant_active == 1 ]]; then
    psql -X "$ADMIN_DATABASE_URL" -v ON_ERROR_STOP=1 -c 'REVOKE TRUNCATE ON kepler_payments.payment_intents FROM kepler_runtime' >/dev/null || true
  fi
  rm -rf -- "$work"
}
trap cleanup EXIT
base=http://127.0.0.1:18080
tenant=$(cat /proc/sys/kernel/random/uuid)
booking=$(cat /proc/sys/kernel/random/uuid)
"$admin" tenant-create "$tenant" >/dev/null
# Store ephemeral token only in a 0600 curl config; no CLI header or stdout.
secret=$("$admin" credential-issue "$tenant" intent_writer 1)
printf 'header = "Authorization: Bearer %s"\n' "$secret" > "$work/auth.conf"
unset secret
printf '{"booking_id":"%s","money":{"currency":"USD","amount_minor":"1500"}}' "$booking" > "$work/request.json"
start() {
  docker run -d --name "$name" --network host --read-only --cap-drop ALL --security-opt no-new-privileges \
    --env DATABASE_URL --env KEPLER_ENV --env KEPLER_BIND=127.0.0.1:18080 "$image" >/dev/null
  for _ in $(seq 1 40); do
    if curl -fsS --max-time 2 "$base/health/ready" >/dev/null 2>&1; then return 0; fi
    sleep 1
  done
  echo 'Runtime did not become ready' >&2; return 1
}
request() {
  curl --silent --show-error --max-time 15 --config "$work/auth.conf" -H 'Content-Type: application/json' \
    -H 'Idempotency-Key: smoke-restart' --data-binary "@$work/request.json" -o "$1" -w '%{http_code}' "$base/v1/payment-intents"
}
start
[[ $(request "$work/first.json") == 201 ]]
# Simulated abrupt crash after successful response, followed by a fresh process.
docker kill --signal KILL "$name" >/dev/null
docker rm "$name" >/dev/null
start
[[ $(request "$work/replayed.json") == 200 ]]
# Match the full stable intent JSON, independent of key ordering.
[[ $(jq -cS . "$work/first.json") == "$(jq -cS . "$work/replayed.json")" ]]
[[ $(psql -XAt "$ADMIN_DATABASE_URL" -v ON_ERROR_STOP=1 -c "SELECT count(*) FROM kepler_payments.payment_intents WHERE tenant_id='$tenant'") == 1 ]]
[[ $(psql -XAt "$ADMIN_DATABASE_URL" -v ON_ERROR_STOP=1 -c "SELECT count(*) FROM kepler_payments.outbox_events WHERE tenant_id='$tenant' AND event_type='payment_intent.draft_created.v1'") == 1 ]]
echo 'Container restart and durable idempotent replay verified'
# Deliberately over-grant the disposable runtime role, then require startup to fail closed.
docker rm -f "$name" >/dev/null
psql -X "$ADMIN_DATABASE_URL" -v ON_ERROR_STOP=1 -c 'GRANT TRUNCATE ON kepler_payments.payment_intents TO kepler_runtime' >/dev/null
grant_active=1
docker run -d --name "$name" --network host --env DATABASE_URL --env KEPLER_ENV --env KEPLER_BIND=127.0.0.1:18080 "$image" >/dev/null
for _ in $(seq 1 20); do
  [[ $(docker inspect -f '{{.State.Running}}' "$name") == false ]] && break
  sleep 1
done
[[ $(docker inspect -f '{{.State.Running}}' "$name") == false ]]
[[ $(docker inspect -f '{{.State.ExitCode}}' "$name") != 0 ]]
docker logs "$name" 2>&1 | grep -F 'unsafe effective database grants or missing row security' >/dev/null
psql -X "$ADMIN_DATABASE_URL" -v ON_ERROR_STOP=1 -c 'REVOKE TRUNCATE ON kepler_payments.payment_intents FROM kepler_runtime' >/dev/null
grant_active=0
docker rm "$name" >/dev/null
start
echo 'Runtime rejected destructive privilege and recovered after revocation'
