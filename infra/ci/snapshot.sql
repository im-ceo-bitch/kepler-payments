-- Fixture only. Caller hashes stdout; no raw rows in logs or artifacts.
\set ON_ERROR_STOP on
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
SET LOCAL row_security=off;
SET LOCAL timezone='UTC';
SET LOCAL datestyle='ISO, YMD';
SELECT format('SELECT %L; SELECT to_jsonb(t)::text FROM %I.%I t ORDER BY to_jsonb(t)::text COLLATE "C";',n.nspname||'.'||c.relname,n.nspname,c.relname)
FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
WHERE c.relkind='r' AND (n.nspname='kepler_payments' OR (n.nspname='public' AND c.relname='_sqlx_migrations'))
ORDER BY n.nspname,c.relname
\gexec
COMMIT;
