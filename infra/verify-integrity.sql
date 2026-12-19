-- Run as an approved full-visibility owner against a quiescent database.
\set ON_ERROR_STOP on
SET row_security = off;
SET statement_timeout = '120s';
SET lock_timeout = '10s';
DO $audit$
BEGIN
 IF (SELECT count(*) FROM public._sqlx_migrations WHERE success AND version BETWEEN 1 AND 14) <> 14
 OR EXISTS(SELECT 1 FROM public._sqlx_migrations WHERE NOT success OR version NOT BETWEEN 1 AND 14)
 THEN RAISE EXCEPTION 'unexpected migration history for Block 15 candidate'; END IF;
END $audit$;
\ir ledger-integrity.sql
\ir lifecycle-integrity.sql
\ir provider-integrity.sql
\ir reliability-integrity.sql
\ir routing-integrity.sql
\ir fx-integrity.sql
\ir settlement-integrity.sql
\ir travel-integrity.sql
\ir refund-integrity.sql
\ir merchant-integrity.sql
\ir checkout-integrity.sql
\ir risk-integrity.sql
\echo All financial integrity assertions completed
