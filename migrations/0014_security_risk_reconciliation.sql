-- Append-only risk policy, manual review and normalized capture reconciliation.
SET LOCAL search_path=kepler_payments,pg_catalog;
ALTER TABLE service_credentials DROP CONSTRAINT service_credentials_role_check;
ALTER TABLE service_credentials ADD CONSTRAINT service_credentials_role_check CHECK(role IN
 ('intent_reader','intent_writer','ledger_reader','ledger_writer','payment_reader','payment_operator','payment_executor','event_consumer',
 'fx_reader','fx_quoter','fx_poster','settlement_reader','settlement_operator','settlement_approver','settlement_recorder','travel_reader','travel_operator',
 'refund_reader','refund_operator','refund_approver','refund_recorder','merchant_reader','merchant_operator','merchant_reviewer','partner_reader',
 'checkout_reader','checkout_operator','financial_analyst','risk_reviewer','risk_approver','reconciliation_importer','financial_auditor'));
CREATE TABLE risk_policies(
 tenant_id uuid NOT NULL REFERENCES tenants(id),id uuid NOT NULL, currency text NOT NULL CHECK(currency IN ('USD','UZS','SAR','EUR','GBP','AED','KZT','TRY','IDR','MYR','BDT','JPY','KWD')),
 max_authorize_minor bigint NOT NULL CHECK(max_authorize_minor>0), hourly_authorize_minor bigint NOT NULL CHECK(hourly_authorize_minor>=max_authorize_minor),
 hourly_authorize_count integer NOT NULL CHECK(hourly_authorize_count BETWEEN 1 AND 100000),created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 PRIMARY KEY(tenant_id,id));
CREATE INDEX risk_policy_latest ON risk_policies(tenant_id,currency,created_at DESC,id DESC);
CREATE TABLE risk_reviews(
 tenant_id uuid NOT NULL,id uuid NOT NULL,intent_id uuid NOT NULL,revision bigint NOT NULL CHECK(revision>0),
 action text NOT NULL CHECK(action IN('hold','release')),reason text NOT NULL CHECK(reason IN('manual_review','compliance_review','suspected_duplicate','risk_anomaly','review_completed')),
 actor_id uuid NOT NULL,correlation_id uuid NOT NULL,request_id uuid NOT NULL,idempotency_key text NOT NULL CHECK(idempotency_key~'^[A-Za-z0-9_.:-]{1,128}$'),
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),PRIMARY KEY(tenant_id,id),UNIQUE(tenant_id,intent_id,revision),UNIQUE(tenant_id,idempotency_key),
 FOREIGN KEY(tenant_id,intent_id) REFERENCES payment_intents(tenant_id,id),FOREIGN KEY(tenant_id,actor_id) REFERENCES service_credentials(tenant_id,id),
 CHECK((action='release')=(reason='review_completed')));
CREATE TABLE capture_reconciliation_reports(
 tenant_id uuid NOT NULL,id uuid NOT NULL,route_id uuid NOT NULL,statement_ref text NOT NULL CHECK(statement_ref~'^[A-Za-z0-9_.:-]{1,128}$'),
 from_at timestamptz NOT NULL,until_at timestamptz NOT NULL,source_sha256 text NOT NULL CHECK(source_sha256~'^[a-f0-9]{64}$'),
 input jsonb NOT NULL CHECK(jsonb_typeof(input)='object'),result jsonb NOT NULL CHECK(jsonb_typeof(result)='array' AND jsonb_array_length(result)<=80),
 actor_id uuid NOT NULL,correlation_id uuid NOT NULL,request_id uuid NOT NULL,idempotency_key text NOT NULL CHECK(idempotency_key~'^[A-Za-z0-9_.:-]{1,128}$'),
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),PRIMARY KEY(tenant_id,id),UNIQUE(tenant_id,route_id,statement_ref),UNIQUE(tenant_id,idempotency_key),
 FOREIGN KEY(tenant_id,route_id) REFERENCES provider_routes(tenant_id,id),FOREIGN KEY(tenant_id,actor_id) REFERENCES service_credentials(tenant_id,id),
 CHECK(until_at>from_at AND until_at-from_at<=interval '31 days'));
CREATE FUNCTION risk_policy_lock(t uuid) RETURNS void LANGUAGE sql SET search_path=pg_catalog AS $$ SELECT pg_advisory_xact_lock(hashtextextended(t::text,31014+100)) $$;
CREATE FUNCTION risk_policy_stamp() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
BEGIN PERFORM risk_policy_lock(NEW.tenant_id);NEW.created_at:=clock_timestamp();RETURN NEW;END $$;
CREATE TRIGGER risk_policy_stamp BEFORE INSERT ON risk_policies FOR EACH ROW EXECUTE FUNCTION risk_policy_stamp();
CREATE FUNCTION risk_review_guard() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
DECLARE prior risk_reviews%ROWTYPE; wanted text;
BEGIN
 PERFORM pg_advisory_xact_lock(hashtextextended(NEW.tenant_id::text||':'||NEW.intent_id::text,31003));
 wanted:=CASE WHEN NEW.action='hold' THEN 'risk_reviewer' ELSE 'risk_approver' END;
 IF NOT EXISTS(SELECT 1 FROM service_credentials c JOIN tenants t ON t.id=c.tenant_id WHERE c.tenant_id=NEW.tenant_id AND c.id=NEW.actor_id AND c.role=wanted AND c.revoked_at IS NULL AND c.expires_at>clock_timestamp() AND t.enabled) THEN RAISE EXCEPTION 'risk permission denied' USING ERRCODE='42501';END IF;
 SELECT * INTO prior FROM risk_reviews WHERE tenant_id=NEW.tenant_id AND intent_id=NEW.intent_id ORDER BY revision DESC LIMIT 1;
 IF NEW.revision<>coalesce(prior.revision,0)+1 OR (NEW.action='hold' AND prior.action='hold') OR (NEW.action='release' AND (prior.action IS DISTINCT FROM 'hold' OR prior.actor_id=NEW.actor_id)) THEN RAISE EXCEPTION 'invalid risk transition' USING ERRCODE='23514';END IF;
 NEW.created_at:=clock_timestamp();RETURN NEW;
END $$;
CREATE TRIGGER risk_review_guard BEFORE INSERT ON risk_reviews FOR EACH ROW EXECUTE FUNCTION risk_review_guard();
CREATE FUNCTION risk_dispatch_guard() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
DECLARE p risk_policies%ROWTYPE; last_action text; cur text:=NEW.snapshot#>>'{money,currency}'; op text:=NEW.snapshot#>>'{last_operation,kind}'; amt bigint:=(NEW.snapshot#>>'{last_operation,money,amount_minor}')::bigint; used numeric; n bigint; live_route boolean;
BEGIN
 IF NEW.event_type<>'dispatch_claimed' OR op NOT IN('authorize','capture') THEN RETURN NEW;END IF;
 -- Existing lifecycle append guard takes the intent lock first. Lock tenant policy before reading it.
 PERFORM risk_policy_lock(NEW.tenant_id);
 SELECT action INTO last_action FROM risk_reviews WHERE tenant_id=NEW.tenant_id AND intent_id=NEW.intent_id ORDER BY revision DESC LIMIT 1;
 IF last_action='hold' THEN RAISE EXCEPTION 'risk review hold' USING ERRCODE='23514';END IF;
 SELECT * INTO p FROM risk_policies WHERE tenant_id=NEW.tenant_id AND currency=cur ORDER BY created_at DESC,id DESC LIMIT 1;
 IF NOT FOUND THEN
  SELECT EXISTS(SELECT 1 FROM provider_intent_bindings b JOIN provider_routes r ON (r.tenant_id,r.id)=(b.tenant_id,b.route_id) WHERE b.tenant_id=NEW.tenant_id AND b.intent_id=NEW.intent_id AND r.manifest->>'environment'='live') INTO live_route;
  IF live_route THEN RAISE EXCEPTION 'live risk policy required' USING ERRCODE='23514';END IF;
  RETURN NEW;
 END IF;
 IF op='authorize' THEN
  NEW.created_at:=clock_timestamp();
  SELECT coalesce(sum((snapshot#>>'{last_operation,money,amount_minor}')::numeric),0),count(*) INTO used,n FROM payment_lifecycle_events
   WHERE tenant_id=NEW.tenant_id AND currency=cur AND event_type='dispatch_claimed' AND snapshot#>>'{last_operation,kind}'='authorize' AND created_at>NEW.created_at-interval '1 hour';
  IF amt>p.max_authorize_minor OR used+amt>p.hourly_authorize_minor OR n>=p.hourly_authorize_count THEN RAISE EXCEPTION 'risk velocity limit' USING ERRCODE='23514';END IF;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER zzz_risk_dispatch_guard BEFORE INSERT ON payment_lifecycle_events FOR EACH ROW EXECUTE FUNCTION risk_dispatch_guard();
CREATE INDEX risk_authorize_hour ON payment_lifecycle_events(tenant_id,currency,created_at) WHERE event_type='dispatch_claimed' AND snapshot#>>'{last_operation,kind}'='authorize';
CREATE INDEX capture_recon_period ON payment_lifecycle_events(tenant_id,provider_route,created_at) WHERE event_type='provider_evidence' AND snapshot#>>'{last_operation,kind}'='capture' AND snapshot#>>'{last_operation,phase}'='succeeded';
CREATE FUNCTION capture_reconciliation_guard() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
BEGIN
 IF NEW.until_at>clock_timestamp() OR NOT EXISTS(SELECT 1 FROM service_credentials c JOIN tenants t ON t.id=c.tenant_id WHERE c.tenant_id=NEW.tenant_id AND c.id=NEW.actor_id AND c.role='reconciliation_importer' AND c.revoked_at IS NULL AND c.expires_at>clock_timestamp() AND t.enabled) THEN RAISE EXCEPTION 'invalid reconciliation import' USING ERRCODE='42501';END IF;
 NEW.created_at:=clock_timestamp();RETURN NEW;
END $$;
CREATE TRIGGER capture_reconciliation_guard BEFORE INSERT ON capture_reconciliation_reports FOR EACH ROW EXECUTE FUNCTION capture_reconciliation_guard();
DO $$ DECLARE t text; BEGIN FOREACH t IN ARRAY ARRAY['risk_policies','risk_reviews','capture_reconciliation_reports'] LOOP
 EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY',t);
 EXECUTE format('CREATE POLICY risk_tenant_scope ON %I USING(tenant_id=nullif(current_setting(''kepler.tenant_id'',true),'''')::uuid AND nullif(current_setting(''kepler.partner_id'',true),'''') IS NULL) WITH CHECK(tenant_id=nullif(current_setting(''kepler.tenant_id'',true),'''')::uuid AND nullif(current_setting(''kepler.partner_id'',true),'''') IS NULL)',t);
 EXECUTE format('CREATE TRIGGER risk_no_mutation BEFORE UPDATE OR DELETE ON %I FOR EACH ROW EXECUTE FUNCTION ledger_immutable()',t);
 EXECUTE format('CREATE TRIGGER risk_no_truncate BEFORE TRUNCATE ON %I FOR EACH STATEMENT EXECUTE FUNCTION ledger_immutable()',t);
 EXECUTE format('REVOKE ALL ON %I FROM PUBLIC',t);
 END LOOP; END $$;
-- Existing intent audit is append-only even for an accidentally over-granted runtime.
CREATE TRIGGER audit_no_mutation BEFORE UPDATE OR DELETE ON audit_events FOR EACH ROW EXECUTE FUNCTION ledger_immutable();
CREATE TRIGGER audit_no_truncate BEFORE TRUNCATE ON audit_events FOR EACH STATEMENT EXECUTE FUNCTION ledger_immutable();
-- Fixed-minute authenticated request budget. One bounded row per credential; shared across replicas.
CREATE TABLE request_rate_buckets(
 tenant_id uuid NOT NULL,actor_id uuid NOT NULL,minute_at timestamptz NOT NULL,used integer NOT NULL CHECK(used BETWEEN 1 AND 600),
 PRIMARY KEY(tenant_id,actor_id),FOREIGN KEY(tenant_id,actor_id) REFERENCES service_credentials(tenant_id,id));
ALTER TABLE request_rate_buckets ENABLE ROW LEVEL SECURITY;
CREATE POLICY rate_actor_scope ON request_rate_buckets USING(tenant_id=nullif(current_setting('kepler.tenant_id',true),'')::uuid AND actor_id=nullif(current_setting('kepler.rate_actor_id',true),'')::uuid)
 WITH CHECK(tenant_id=nullif(current_setting('kepler.tenant_id',true),'')::uuid AND actor_id=nullif(current_setting('kepler.rate_actor_id',true),'')::uuid);
REVOKE ALL ON request_rate_buckets FROM PUBLIC;
SET LOCAL search_path TO DEFAULT;
