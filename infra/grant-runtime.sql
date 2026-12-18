-- Invoke with psql -v runtime_role=kepler_runtime -f infra/grant-runtime.sql as migration owner.
\set ON_ERROR_STOP on
BEGIN;
GRANT USAGE ON SCHEMA kepler_payments TO :"runtime_role";
GRANT SELECT ON kepler_payments.tenants, kepler_payments.service_credentials TO :"runtime_role";
GRANT SELECT, INSERT ON kepler_payments.payment_intents, kepler_payments.idempotency_records TO :"runtime_role";
GRANT INSERT ON kepler_payments.audit_events, kepler_payments.outbox_events TO :"runtime_role";
GRANT SELECT, INSERT ON kepler_payments.ledger_accounts, kepler_payments.ledger_journals, kepler_payments.ledger_lines TO :"runtime_role";
REVOKE UPDATE, DELETE, TRUNCATE ON kepler_payments.ledger_accounts, kepler_payments.ledger_journals, kepler_payments.ledger_lines FROM :"runtime_role";
GRANT SELECT, INSERT ON kepler_payments.payment_lifecycle_events TO :"runtime_role";
REVOKE UPDATE, DELETE, TRUNCATE ON kepler_payments.payment_lifecycle_events FROM :"runtime_role";
GRANT SELECT ON kepler_payments.provider_routes TO :"runtime_role";
GRANT SELECT, INSERT ON kepler_payments.provider_intent_bindings TO :"runtime_role";
REVOKE INSERT, UPDATE, DELETE, TRUNCATE ON kepler_payments.provider_routes FROM :"runtime_role";
REVOKE UPDATE, DELETE, TRUNCATE ON kepler_payments.provider_intent_bindings FROM :"runtime_role";
GRANT SELECT ON kepler_payments.outbox_events TO :"runtime_role";
GRANT SELECT, INSERT ON kepler_payments.outbox_delivery, kepler_payments.reconciliation_jobs, kepler_payments.webhook_events TO :"runtime_role";
GRANT UPDATE (available_at,attempts,lease_id,lease_actor,lease_until,delivered_at) ON kepler_payments.outbox_delivery TO :"runtime_role";
GRANT UPDATE (available_at,attempts,lease_id,lease_until,completed_at) ON kepler_payments.reconciliation_jobs TO :"runtime_role";
REVOKE UPDATE, DELETE, TRUNCATE ON kepler_payments.outbox_events,kepler_payments.webhook_events FROM :"runtime_role";
REVOKE DELETE, TRUNCATE ON kepler_payments.outbox_delivery,kepler_payments.reconciliation_jobs FROM :"runtime_role";
COMMIT;
