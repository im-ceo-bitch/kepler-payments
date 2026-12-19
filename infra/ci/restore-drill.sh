#!/usr/bin/env bash
# CI only. Never run against a production database or with real customer data.
set -euo pipefail
umask 077
: "${ADMIN_DATABASE_URL:?missing isolated source URL}"
: "${RESTORE_DATABASE_URL:?missing isolated destination URL}"
[[ ${KEPLER_ENV:-} == test ]] || { echo 'Restore drill requires test environment' >&2; exit 1; }
[[ $ADMIN_DATABASE_URL =~ ^postgres://kepler_owner:[^@]+@localhost:5432/kepler_test$ && $RESTORE_DATABASE_URL =~ ^postgres://kepler_owner:[^@]+@localhost:5432/kepler_restore_test$ ]] || { echo 'CI loopback database URLs required' >&2; exit 1; }
source_db=$(psql -XAt "$ADMIN_DATABASE_URL" -v ON_ERROR_STOP=1 -c 'SELECT current_database()')
target_db=$(psql -XAt "$RESTORE_DATABASE_URL" -v ON_ERROR_STOP=1 -c 'SELECT current_database()')
[[ $source_db == kepler_test && $target_db == kepler_restore_test ]] || { echo 'Unexpected test database names' >&2; exit 1; }
[[ $(psql -XAt "$RESTORE_DATABASE_URL" -v ON_ERROR_STOP=1 -c "SELECT to_regnamespace('kepler_payments') IS NULL AND to_regclass('public._sqlx_migrations') IS NULL") == t ]] || { echo 'Destination is not empty' >&2; exit 1; }
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
snapshot() {
  # Stream canonical rows to SHA-256; never print financial rows or credential hashes.
  psql -XqAt "$1" -v ON_ERROR_STOP=1 -f infra/ci/snapshot.sql | sha256sum | cut -d ' ' -f 1
}
start=$SECONDS
before=$(snapshot "$ADMIN_DATABASE_URL")
pg_dump --format=custom --no-owner --no-privileges --file="$work/fixture.dump" "$ADMIN_DATABASE_URL"
pg_restore --exit-on-error --single-transaction --no-owner --no-privileges --dbname="$RESTORE_DATABASE_URL" "$work/fixture.dump"
psql -X "$RESTORE_DATABASE_URL" -v ON_ERROR_STOP=1 -v runtime_role=kepler_runtime -f infra/grant-runtime.sql
# Same logical rows (including migration history and immutable event IDs).
after=$(snapshot "$RESTORE_DATABASE_URL")
[[ $before == "$after" ]] || { echo 'Restored logical data differ' >&2; exit 1; }
psql -X "$RESTORE_DATABASE_URL" -v ON_ERROR_STOP=1 -f infra/verify-integrity.sql
printf 'CI logical backup/restore verified in %s seconds\n' "$((SECONDS-start))"
