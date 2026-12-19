SET LOCAL search_path=kepler_payments,pg_catalog;
ALTER TABLE service_credentials DROP CONSTRAINT service_credentials_role_check;
ALTER TABLE service_credentials ADD CONSTRAINT service_credentials_role_check CHECK(role IN
 ('intent_reader','intent_writer','ledger_reader','ledger_writer','payment_reader','payment_operator','payment_executor','event_consumer',
 'fx_reader','fx_quoter','fx_poster','settlement_reader','settlement_operator','settlement_approver','settlement_recorder','travel_reader','travel_operator',
 'refund_reader','refund_operator','refund_approver','refund_recorder','merchant_reader','merchant_operator','merchant_reviewer','partner_reader',
 'checkout_reader','checkout_operator','financial_analyst'));
CREATE TABLE checkout_sessions(
 tenant_id uuid NOT NULL,id uuid NOT NULL CHECK(id<>'00000000-0000-0000-0000-000000000000'),
 intent_id uuid NOT NULL,country text NOT NULL CHECK(country~'^[A-Z]{2}$'),
 require_partial_capture boolean NOT NULL,max_risk_bps integer NOT NULL CHECK(max_risk_bps BETWEEN 0 AND 10000),
 currency text NOT NULL,amount_minor bigint NOT NULL CHECK(amount_minor>0),
 idempotency_key text NOT NULL CHECK(idempotency_key~'^[A-Za-z0-9_.:-]{1,128}$'),
 actor_id uuid NOT NULL,correlation_id uuid NOT NULL,request_id uuid NOT NULL,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),expires_at timestamptz NOT NULL,
 PRIMARY KEY(tenant_id,id),UNIQUE(tenant_id,idempotency_key),
 FOREIGN KEY(tenant_id,intent_id,currency,amount_minor) REFERENCES payment_intents(tenant_id,id,currency,amount_minor),
 FOREIGN KEY(tenant_id,actor_id) REFERENCES service_credentials(tenant_id,id),
 CHECK(expires_at=created_at+interval '15 minutes')
);
CREATE INDEX checkout_sessions_intent ON checkout_sessions(tenant_id,intent_id,created_at DESC);
CREATE FUNCTION checkout_guard_insert() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
BEGIN
 -- Same lock as Payment Lifecycle. Expiry never mutates the payment itself.
 PERFORM pg_advisory_xact_lock(hashtextextended(NEW.tenant_id::text||':'||NEW.intent_id::text,31003));
 IF NOT EXISTS(SELECT 1 FROM service_credentials c JOIN tenants t ON t.id=c.tenant_id
  WHERE c.tenant_id=NEW.tenant_id AND c.id=NEW.actor_id AND c.role='checkout_operator'
  AND c.revoked_at IS NULL AND c.expires_at>clock_timestamp() AND t.enabled) THEN
  RAISE EXCEPTION 'checkout role required' USING ERRCODE='42501';
 END IF;
 NEW.created_at:=clock_timestamp(); NEW.expires_at:=NEW.created_at+interval '15 minutes';
 IF EXISTS(SELECT 1 FROM payment_lifecycle_events WHERE tenant_id=NEW.tenant_id AND intent_id=NEW.intent_id)
 OR EXISTS(SELECT 1 FROM checkout_sessions WHERE tenant_id=NEW.tenant_id AND intent_id=NEW.intent_id AND expires_at>NEW.created_at) THEN
  RAISE EXCEPTION 'checkout unavailable for this intent' USING ERRCODE='23514';
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER checkout_insert_guard BEFORE INSERT ON checkout_sessions FOR EACH ROW EXECUTE FUNCTION checkout_guard_insert();
CREATE TRIGGER checkout_no_mutation BEFORE UPDATE OR DELETE ON checkout_sessions FOR EACH ROW EXECUTE FUNCTION ledger_immutable();
CREATE TRIGGER checkout_no_truncate BEFORE TRUNCATE ON checkout_sessions FOR EACH STATEMENT EXECUTE FUNCTION ledger_immutable();
ALTER TABLE checkout_sessions ENABLE ROW LEVEL SECURITY;
CREATE POLICY checkout_tenant_scope ON checkout_sessions USING(tenant_id=nullif(current_setting('kepler.tenant_id',true),'')::uuid AND nullif(current_setting('kepler.partner_id',true),'') IS NULL)
 WITH CHECK(tenant_id=nullif(current_setting('kepler.tenant_id',true),'')::uuid AND nullif(current_setting('kepler.partner_id',true),'') IS NULL);
REVOKE ALL ON checkout_sessions FROM PUBLIC;
-- Bounded UTC period reports; indexes preserve exact data and prior migrations.
CREATE INDEX intelligence_lifecycle_period ON payment_lifecycle_events(tenant_id,created_at) WHERE event_type='provider_evidence';
CREATE INDEX intelligence_intent_period ON payment_intents(tenant_id,created_at);
CREATE INDEX intelligence_refund_period ON refund_events(tenant_id,created_at) WHERE journal_id IS NOT NULL;
CREATE INDEX intelligence_settlement_period ON settlement_batch_events(tenant_id,created_at) WHERE status='settled';
CREATE INDEX intelligence_funding_period ON settlement_funding(tenant_id,created_at);
SET LOCAL search_path TO DEFAULT;
