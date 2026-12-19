-- Existing tenants remain internal/legacy until a managed profile is registered.
-- A managed tenant can only be registered before its first intent.
SET LOCAL search_path=kepler_payments,pg_catalog;
ALTER TABLE service_credentials DROP CONSTRAINT service_credentials_role_check;
ALTER TABLE service_credentials ADD COLUMN partner_id uuid;
ALTER TABLE service_credentials ADD CONSTRAINT service_credentials_role_check CHECK(role IN
 ('intent_reader','intent_writer','ledger_reader','ledger_writer','payment_reader','payment_operator','payment_executor','event_consumer',
 'fx_reader','fx_quoter','fx_poster','settlement_reader','settlement_operator','settlement_approver','settlement_recorder','travel_reader','travel_operator',
 'refund_reader','refund_operator','refund_approver','refund_recorder','merchant_reader','merchant_operator','merchant_reviewer','partner_reader'));
ALTER TABLE service_credentials ADD CONSTRAINT credential_partner_scope CHECK((role='partner_reader')=(partner_id IS NOT NULL));

CREATE TABLE organization_records(
 tenant_id uuid NOT NULL REFERENCES tenants(id), id uuid NOT NULL, organization_id uuid NOT NULL,
 kind text NOT NULL CHECK(kind IN('merchant','partner')), revision bigint NOT NULL CHECK(revision>0),
 status text NOT NULL CHECK(status IN('pending','active','suspended')),
 action text NOT NULL CHECK(action IN('register','activate','suspend','configure')),
 document jsonb NOT NULL, idempotency_key text NOT NULL CHECK(idempotency_key~'^[A-Za-z0-9_.:-]{1,128}$'),
 request_hash bytea NOT NULL CHECK(octet_length(request_hash)=32), actor_id uuid NOT NULL, correlation_id uuid NOT NULL, request_id uuid NOT NULL,
 created_at timestamptz NOT NULL,
 PRIMARY KEY(tenant_id,id),UNIQUE(tenant_id,organization_id,revision),UNIQUE(tenant_id,idempotency_key),
 FOREIGN KEY(tenant_id,actor_id) REFERENCES service_credentials(tenant_id,id),
 CHECK((kind='merchant')=(tenant_id=organization_id)),
 CHECK((document->>'record_id')::uuid IS NOT DISTINCT FROM id AND (document->>'id')::uuid IS NOT DISTINCT FROM organization_id
 AND document->>'kind' IS NOT DISTINCT FROM kind AND (document->>'revision')::bigint IS NOT DISTINCT FROM revision
 AND document->>'status' IS NOT DISTINCT FROM status AND (document#>>'{audit,actor_id}')::uuid IS NOT DISTINCT FROM actor_id
 AND (document#>>'{audit,correlation_id}')::uuid IS NOT DISTINCT FROM correlation_id AND (document#>>'{audit,request_id}')::uuid IS NOT DISTINCT FROM request_id
 AND (document#>>'{audit,created_at}')::timestamptz IS NOT DISTINCT FROM created_at)
);
CREATE UNIQUE INDEX organization_external_ref ON organization_records(tenant_id,kind,(document#>>'{profile,external_ref}')) WHERE revision=1;
CREATE VIEW organization_current WITH(security_invoker=true) AS
 SELECT DISTINCT ON(tenant_id,organization_id) * FROM organization_records ORDER BY tenant_id,organization_id,revision DESC;
CREATE FUNCTION merchant_lock(t uuid) RETURNS void LANGUAGE sql SET search_path=pg_catalog AS $$
 SELECT pg_advisory_xact_lock(hashtextextended(t::text,31013))
$$;
CREATE FUNCTION merchant_active(s text,doc jsonb) RETURNS boolean LANGUAGE sql VOLATILE SET search_path=pg_catalog AS $$
 SELECT coalesce(s='active' AND (doc#>>'{review,valid_until}')::timestamptz>clock_timestamp(),false)
$$;
CREATE FUNCTION merchant_policy_valid(p jsonb) RETURNS boolean LANGUAGE plpgsql IMMUTABLE SET search_path=pg_catalog AS $$
BEGIN
 IF NOT coalesce(jsonb_typeof(p)='object' AND jsonb_typeof(p->'limits')='array' AND jsonb_array_length(p->'limits') BETWEEN 1 AND 13
  AND (p->>'platform_margin_cap_bps')::integer BETWEEN 0 AND 10000 AND (p->>'settlement_delay_days')::integer BETWEEN 0 AND 365,false) THEN RETURN false;END IF;
 RETURN NOT EXISTS(SELECT 1 FROM jsonb_array_elements(p->'limits') l WHERE NOT coalesce(
  l->>'currency' IN('USD','UZS','SAR','EUR','GBP','AED','KZT','TRY','IDR','MYR','BDT','JPY','KWD')
  AND l->>'transaction_max_minor'~'^[1-9][0-9]{0,18}$' AND l->>'daily_max_minor'~'^[1-9][0-9]{0,18}$'
  AND (l->>'transaction_max_minor')::bigint>0 AND (l->>'daily_max_minor')::bigint>=(l->>'transaction_max_minor')::bigint,false))
 AND (SELECT count(DISTINCT l->>'currency') FROM jsonb_array_elements(p->'limits') l)=jsonb_array_length(p->'limits');
END $$;
CREATE FUNCTION merchant_review_valid(p jsonb,kyc boolean,at_time timestamptz) RETURNS boolean LANGUAGE sql IMMUTABLE SET search_path=pg_catalog AS $$
 SELECT coalesce(jsonb_typeof(p)='object' AND p->>'agreement_ref'~'^[A-Za-z0-9_.:-]{1,128}$' AND p->>'kyb_ref'~'^[A-Za-z0-9_.:-]{1,128}$'
 AND ((NOT kyc AND p->>'kyc_ref' IS NULL) OR p->>'kyc_ref'~'^[A-Za-z0-9_.:-]{1,128}$')
 AND (p->>'valid_until')::timestamptz>at_time AND (p->>'valid_until')::timestamptz<=at_time+interval '366 days',false)
$$;
CREATE FUNCTION merchant_guard_organization() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
DECLARE prior organization_records%ROWTYPE; actor_role text; p jsonb:=NEW.document->'profile';
BEGIN
 PERFORM merchant_lock(NEW.tenant_id);
 SELECT role INTO actor_role FROM service_credentials WHERE tenant_id=NEW.tenant_id AND id=NEW.actor_id AND revoked_at IS NULL AND expires_at>clock_timestamp();
 SELECT * INTO prior FROM organization_current WHERE tenant_id=NEW.tenant_id AND organization_id=NEW.organization_id;
 IF NEW.created_at>clock_timestamp()+interval '1 second' OR NEW.created_at<clock_timestamp()-interval '1 minute'
 OR NOT coalesce(length(p->>'legal_name') BETWEEN 1 AND 200 AND p->>'external_ref'~'^[A-Za-z0-9_.:-]{1,128}$' AND p->>'country'~'^[A-Z]{2}$'
 AND p->>'category' IN('tour_operator','travel_agency','corporate','airline','hotel','transfer','esim','insurer','visa','payment_partner','other_supplier')
 AND jsonb_typeof(p->'kyc_required')='boolean',false)
 OR (NEW.kind='merchant' AND NOT merchant_policy_valid(NEW.document->'policy'))
 OR (NEW.kind='partner' AND NEW.document->'policy' IS DISTINCT FROM 'null'::jsonb) THEN
  RAISE EXCEPTION 'invalid organization profile or policy' USING ERRCODE='23514';
 END IF;
 IF prior.id IS NULL THEN
  IF NEW.revision<>1 OR NEW.status<>'pending' OR NEW.action<>'register' OR actor_role IS DISTINCT FROM 'merchant_operator'
   OR NEW.document->'review' IS DISTINCT FROM 'null'::jsonb OR NEW.document->'reason_ref' IS DISTINCT FROM 'null'::jsonb
   OR (NEW.kind='merchant' AND EXISTS(SELECT 1 FROM payment_intents WHERE tenant_id=NEW.tenant_id))
   OR (NEW.kind='partner' AND NOT EXISTS(SELECT 1 FROM organization_current WHERE tenant_id=NEW.tenant_id AND organization_id=NEW.tenant_id AND kind='merchant'))
  THEN RAISE EXCEPTION 'organization registration not allowed' USING ERRCODE='23514'; END IF;
 ELSE
  IF actor_role IS DISTINCT FROM 'merchant_reviewer' OR NEW.revision<>prior.revision+1 OR NEW.kind<>prior.kind
   OR NEW.created_at<prior.created_at OR NEW.document->'profile' IS DISTINCT FROM prior.document->'profile'
   OR (prior.revision=1 AND NEW.actor_id=prior.actor_id) THEN RAISE EXCEPTION 'organization revision or reviewer invalid' USING ERRCODE='23514'; END IF;
  CASE NEW.action
  WHEN 'activate' THEN
   IF NEW.status<>'active' OR NEW.document->'policy' IS DISTINCT FROM prior.document->'policy' OR NEW.document->'reason_ref' IS DISTINCT FROM 'null'::jsonb
    OR NOT merchant_review_valid(NEW.document->'review',(p->>'kyc_required')::boolean,NEW.created_at)
    THEN RAISE EXCEPTION 'activation requires current verified review' USING ERRCODE='23514'; END IF;
  WHEN 'suspend' THEN
   IF prior.status='suspended' OR NEW.status<>'suspended' OR NEW.document->'policy' IS DISTINCT FROM prior.document->'policy'
    OR NEW.document->'review' IS DISTINCT FROM prior.document->'review' OR NOT coalesce(NEW.document->>'reason_ref'~'^[A-Za-z0-9_.:-]{1,128}$',false)
    THEN RAISE EXCEPTION 'invalid suspension' USING ERRCODE='23514';END IF;
  WHEN 'configure' THEN
   IF NEW.kind<>'merchant' OR NEW.status<>prior.status OR NEW.document->'review' IS DISTINCT FROM prior.document->'review'
   OR NOT coalesce(NEW.document->>'reason_ref'~'^[A-Za-z0-9_.:-]{1,128}$',false)
   THEN RAISE EXCEPTION 'invalid configuration revision' USING ERRCODE='23514';END IF;
  ELSE RAISE EXCEPTION 'unknown organization transition' USING ERRCODE='23514';
  END CASE;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER merchant_organization_guard BEFORE INSERT ON organization_records FOR EACH ROW EXECUTE FUNCTION merchant_guard_organization();

CREATE FUNCTION merchant_credential_guard() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
BEGIN
 IF TG_OP='UPDATE' THEN
  IF (NEW.id,NEW.tenant_id,NEW.role,NEW.secret_digest,NEW.created_at,NEW.expires_at,NEW.partner_id) IS DISTINCT FROM
   (OLD.id,OLD.tenant_id,OLD.role,OLD.secret_digest,OLD.created_at,OLD.expires_at,OLD.partner_id)
   OR (OLD.revoked_at IS NOT NULL AND NEW.revoked_at IS DISTINCT FROM OLD.revoked_at)
   THEN RAISE EXCEPTION 'credential scope and revocation immutable' USING ERRCODE='23514';END IF;
 ELSIF NEW.role='partner_reader' THEN
  PERFORM merchant_lock(NEW.tenant_id);
  IF NOT EXISTS(SELECT 1 FROM organization_current WHERE tenant_id=NEW.tenant_id AND organization_id=NEW.partner_id AND kind='partner' AND merchant_active(status,document))
  THEN RAISE EXCEPTION 'partner credential requires approved partner' USING ERRCODE='23514';END IF;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER merchant_credential_scope_guard BEFORE INSERT OR UPDATE ON service_credentials FOR EACH ROW EXECUTE FUNCTION merchant_credential_guard();

-- Admission guards deliberately leave recovery, cancellations, refunds and existing obligations accessible.
CREATE FUNCTION merchant_check_limit(t uuid,c text,m bigint,claim boolean,at_time timestamptz) RETURNS void LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
DECLARE o organization_records%ROWTYPE; lim jsonb; used numeric; day_start timestamptz; day_end timestamptz;
BEGIN
 PERFORM merchant_lock(t);
 SELECT * INTO o FROM organization_current WHERE tenant_id=t AND organization_id=t;
 IF NOT FOUND THEN RETURN;END IF;
 SELECT value INTO lim FROM jsonb_array_elements(o.document#>'{policy,limits}') WHERE value->>'currency'=c;
 IF NOT merchant_active(o.status,o.document) OR lim IS NULL OR m<=0 OR m>(lim->>'transaction_max_minor')::bigint
 THEN RAISE EXCEPTION 'merchant admission unavailable' USING ERRCODE='23514';END IF;
 day_start:=date_trunc('day',at_time AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'; day_end:=day_start+interval '24 hours';
 IF claim THEN
  SELECT coalesce(sum(intent_amount),0) INTO used FROM payment_lifecycle_events WHERE tenant_id=t AND currency=c AND created_at>=day_start AND created_at<day_end
   AND event_type='dispatch_claimed' AND snapshot#>>'{last_operation,kind}'='authorize';
 ELSE
  SELECT coalesce(sum(amount_minor),0) INTO used FROM payment_intents WHERE tenant_id=t AND currency=c AND created_at>=day_start AND created_at<day_end;
 END IF;
 IF used+m>(lim->>'daily_max_minor')::numeric THEN RAISE EXCEPTION 'merchant daily admission exceeded' USING ERRCODE='23514';END IF;
END $$;
CREATE INDEX merchant_draft_day ON payment_intents(tenant_id,currency,created_at);
CREATE INDEX merchant_claim_day ON payment_lifecycle_events(tenant_id,currency,created_at) WHERE event_type='dispatch_claimed' AND snapshot#>>'{last_operation,kind}'='authorize';
CREATE FUNCTION merchant_guard_draft() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
BEGIN
 PERFORM merchant_lock(NEW.tenant_id);
 IF EXISTS(SELECT 1 FROM organization_current WHERE tenant_id=NEW.tenant_id AND organization_id=NEW.tenant_id) THEN
  NEW.created_at:=clock_timestamp();PERFORM merchant_check_limit(NEW.tenant_id,NEW.currency,NEW.amount_minor,false,NEW.created_at);
 END IF;RETURN NEW;
END $$;
-- Must follow travel/settlement lock acquisition; merchant mutations never acquire their locks.
CREATE TRIGGER zz_merchant_draft_guard BEFORE INSERT ON payment_intents FOR EACH ROW EXECUTE FUNCTION merchant_guard_draft();
CREATE FUNCTION merchant_guard_dispatch() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
DECLARE o organization_records%ROWTYPE; op text:=NEW.snapshot#>>'{last_operation,kind}'; cur text:=NEW.snapshot#>>'{money,currency}';
BEGIN
 IF NEW.event_type NOT IN('command','dispatch_claimed') OR op NOT IN('authorize','capture') THEN RETURN NEW;END IF;
 PERFORM merchant_lock(NEW.tenant_id);
 SELECT * INTO o FROM organization_current WHERE tenant_id=NEW.tenant_id AND organization_id=NEW.tenant_id;
 IF NOT FOUND THEN RETURN NEW;END IF;
 IF NOT merchant_active(o.status,o.document) THEN RAISE EXCEPTION 'merchant is not admitted' USING ERRCODE='23514';END IF;
 IF op='authorize' THEN
  IF NOT EXISTS(SELECT 1 FROM settlement_plans p JOIN merchant_plan_terms m ON (m.tenant_id,m.plan_id)=(p.tenant_id,p.id) WHERE p.tenant_id=NEW.tenant_id AND p.intent_id=NEW.intent_id)
   OR EXISTS(SELECT 1 FROM settlement_plans p JOIN settlement_components c ON (c.tenant_id,c.plan_id)=(p.tenant_id,p.id)
     WHERE p.tenant_id=NEW.tenant_id AND p.intent_id=NEW.intent_id AND c.partner_id IS NOT NULL AND NOT EXISTS(
       SELECT 1 FROM organization_current x WHERE x.tenant_id=c.tenant_id AND x.organization_id=c.partner_id AND x.kind='partner' AND merchant_active(x.status,x.document)))
  THEN RAISE EXCEPTION 'merchant authorization requires pinned plan and approved partners' USING ERRCODE='23514';END IF;
  NEW.created_at:=clock_timestamp();
  PERFORM merchant_check_limit(NEW.tenant_id,cur,(NEW.snapshot#>>'{money,amount_minor}')::bigint,true,NEW.created_at);
 END IF;RETURN NEW;
END $$;
CREATE TRIGGER zz_merchant_dispatch_guard BEFORE INSERT ON payment_lifecycle_events FOR EACH ROW EXECUTE FUNCTION merchant_guard_dispatch();

-- Pin negotiated rules per plan; subsequent policy updates cannot silently reprice existing obligations.
CREATE TABLE merchant_plan_terms(
 tenant_id uuid NOT NULL,plan_id uuid NOT NULL,policy_record_id uuid NOT NULL,
 PRIMARY KEY(tenant_id,plan_id),
 FOREIGN KEY(tenant_id,plan_id) REFERENCES settlement_plans(tenant_id,id),
 FOREIGN KEY(tenant_id,policy_record_id) REFERENCES organization_records(tenant_id,id)
);
CREATE FUNCTION merchant_guard_terms() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
BEGIN
 PERFORM merchant_lock(NEW.tenant_id);
 IF NOT EXISTS(SELECT 1 FROM organization_current o WHERE o.tenant_id=NEW.tenant_id AND o.organization_id=NEW.tenant_id AND o.id=NEW.policy_record_id AND merchant_active(o.status,o.document))
 THEN RAISE EXCEPTION 'invalid merchant plan policy pin' USING ERRCODE='23514', CONSTRAINT='merchant_policy_guard';END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER merchant_terms_guard BEFORE INSERT ON merchant_plan_terms FOR EACH ROW EXECUTE FUNCTION merchant_guard_terms();
CREATE FUNCTION merchant_pin_plan() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
DECLARE o organization_records%ROWTYPE;
BEGIN
 PERFORM merchant_lock(NEW.tenant_id);
 SELECT * INTO o FROM organization_current WHERE tenant_id=NEW.tenant_id AND organization_id=NEW.tenant_id;
 IF FOUND THEN
  IF NOT merchant_active(o.status,o.document) THEN RAISE EXCEPTION 'merchant plan not admitted' USING ERRCODE='23514', CONSTRAINT='merchant_policy_guard';END IF;
  INSERT INTO merchant_plan_terms(tenant_id,plan_id,policy_record_id) VALUES(NEW.tenant_id,NEW.id,o.id);
 END IF;RETURN NULL;
END $$;
CREATE TRIGGER zz_merchant_plan_pin AFTER INSERT ON settlement_plans FOR EACH ROW EXECUTE FUNCTION merchant_pin_plan();
CREATE FUNCTION merchant_guard_component() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
DECLARE terms record;
BEGIN
 IF NEW.partner_id IS NULL THEN RETURN NEW;END IF;
 SELECT p.created_at,o.document->'policy' policy INTO terms FROM merchant_plan_terms m JOIN organization_records o ON (o.tenant_id,o.id)=(m.tenant_id,m.policy_record_id)
 JOIN settlement_plans p ON (p.tenant_id,p.id)=(m.tenant_id,m.plan_id) WHERE m.tenant_id=NEW.tenant_id AND m.plan_id=NEW.plan_id;
 IF FOUND AND (NOT EXISTS(SELECT 1 FROM organization_current WHERE tenant_id=NEW.tenant_id AND organization_id=NEW.partner_id AND kind='partner' AND merchant_active(status,document))
  OR NEW.due_at<terms.created_at+make_interval(days=>(terms.policy->>'settlement_delay_days')::integer))
 THEN RAISE EXCEPTION 'partner or settlement date not admitted' USING ERRCODE='23514', CONSTRAINT='merchant_policy_guard';END IF;RETURN NEW;
END $$;
CREATE TRIGGER zz_merchant_component_guard BEFORE INSERT ON settlement_components FOR EACH ROW EXECUTE FUNCTION merchant_guard_component();
CREATE FUNCTION merchant_check_margin() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
DECLARE pid uuid; allowed numeric; actual numeric;
BEGIN
 IF TG_TABLE_NAME='settlement_plans' THEN pid:=NEW.id; ELSE pid:=NEW.plan_id; END IF;
 SELECT floor(p.total_minor::numeric*(o.document#>>'{policy,platform_margin_cap_bps}')::numeric/10000) INTO allowed
 FROM merchant_plan_terms m JOIN organization_records o ON (o.tenant_id,o.id)=(m.tenant_id,m.policy_record_id)
 JOIN settlement_plans p ON (p.tenant_id,p.id)=(m.tenant_id,m.plan_id) WHERE m.tenant_id=NEW.tenant_id AND m.plan_id=pid;
 IF FOUND THEN
  SELECT coalesce(sum(p.budget),0) INTO actual FROM settlement_positions p JOIN settlement_components c ON (c.tenant_id,c.plan_id,c.id)=(p.tenant_id,p.plan_id,p.component_id)
   WHERE p.tenant_id=NEW.tenant_id AND p.plan_id=pid AND c.kind='platform_margin';
  IF actual>allowed THEN RAISE EXCEPTION 'platform margin exceeds pinned cap' USING ERRCODE='23514', CONSTRAINT='merchant_policy_guard';END IF;
 END IF;RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER merchant_plan_margin AFTER INSERT ON settlement_plans DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION merchant_check_margin();
CREATE CONSTRAINT TRIGGER merchant_adjustment_margin AFTER INSERT ON settlement_adjustments DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION merchant_check_margin();

-- Safe partner notification projection. No bank references, amounts, booking or other partner IDs.
CREATE TABLE partner_notifications(
 tenant_id uuid NOT NULL,partner_id uuid NOT NULL,id uuid NOT NULL,sequence bigint NOT NULL CHECK(sequence>0),
 source_id uuid NOT NULL,kind text NOT NULL CHECK(kind IN('settlement_changed','return_changed')),created_at timestamptz NOT NULL,
 PRIMARY KEY(tenant_id,id),UNIQUE(tenant_id,partner_id,sequence),UNIQUE(tenant_id,partner_id,source_id),
 FOREIGN KEY(tenant_id,source_id) REFERENCES outbox_events(tenant_id,id)
);
CREATE FUNCTION merchant_notice_targets(t uuid,source_id uuid) RETURNS TABLE(partner_id uuid,kind text) LANGUAGE sql STABLE SET search_path=kepler_payments,pg_catalog AS $$
 SELECT DISTINCT p.partner_id,CASE WHEN e.event_type='settlement.changed.v1' THEN 'settlement_changed' ELSE 'return_changed' END
 FROM outbox_events e
 JOIN LATERAL (
  SELECT c.partner_id FROM settlement_components c WHERE c.tenant_id=t AND c.plan_id=(e.payload->>'plan_id')::uuid AND e.payload->>'kind'='plan_created'
  UNION ALL SELECT c.partner_id FROM settlement_funding_lines l JOIN settlement_components c ON (c.tenant_id,c.plan_id,c.id)=(l.tenant_id,l.plan_id,l.component_id) WHERE l.tenant_id=t AND l.funding_id=e.settlement_record_id
  UNION ALL SELECT c.partner_id FROM settlement_adjustments a JOIN settlement_components c ON c.tenant_id=a.tenant_id AND c.plan_id=a.plan_id AND c.id IN(a.from_component_id,a.to_component_id) WHERE a.tenant_id=t AND a.id=e.settlement_record_id
  UNION ALL SELECT c.partner_id FROM settlement_releases r JOIN settlement_components c ON (c.tenant_id,c.plan_id,c.id)=(r.tenant_id,r.plan_id,r.component_id) WHERE r.tenant_id=t AND r.id=e.settlement_record_id
  UNION ALL SELECT b.partner_id FROM settlement_batches b WHERE b.tenant_id=t AND b.id=(e.payload->>'batch_id')::uuid
  UNION ALL SELECT c.partner_id FROM refund_allocations a JOIN settlement_components c ON (c.tenant_id,c.plan_id,c.id)=(a.tenant_id,a.plan_id,a.component_id) WHERE a.tenant_id=t AND a.case_id=e.refund_case_id
 )p ON true
 JOIN organization_current o ON o.tenant_id=t AND o.organization_id=p.partner_id AND o.kind='partner'
 WHERE e.tenant_id=t AND e.id=source_id AND e.event_type IN('settlement.changed.v1','refund.changed.v1','dispute.changed.v1')
$$;
CREATE FUNCTION merchant_notify_partner() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
DECLARE target record;
BEGIN
 IF NEW.event_type NOT IN('settlement.changed.v1','refund.changed.v1','dispute.changed.v1') THEN RETURN NULL;END IF;
 PERFORM merchant_lock(NEW.tenant_id);
 FOR target IN SELECT * FROM merchant_notice_targets(NEW.tenant_id,NEW.id) LOOP
  INSERT INTO partner_notifications(tenant_id,partner_id,id,sequence,source_id,kind,created_at)
  SELECT NEW.tenant_id,target.partner_id,gen_random_uuid(),coalesce(max(sequence),0)+1,NEW.id,target.kind,clock_timestamp()
  FROM partner_notifications WHERE tenant_id=NEW.tenant_id AND partner_id=target.partner_id;
 END LOOP;RETURN NULL;
END $$;
CREATE TRIGGER merchant_partner_notify AFTER INSERT ON outbox_events FOR EACH ROW EXECUTE FUNCTION merchant_notify_partner();

DO $$ DECLARE t text; BEGIN
 FOREACH t IN ARRAY ARRAY['organization_records','merchant_plan_terms','partner_notifications'] LOOP
  EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY',t);
  EXECUTE format('CREATE POLICY tenant_scope ON %I USING(tenant_id=nullif(current_setting(''kepler.tenant_id'',true),'''')::uuid) WITH CHECK(tenant_id=nullif(current_setting(''kepler.tenant_id'',true),'''')::uuid)',t);
  EXECUTE format('CREATE TRIGGER merchant_no_mutation BEFORE UPDATE OR DELETE ON %I FOR EACH ROW EXECUTE FUNCTION ledger_immutable()',t);
  EXECUTE format('CREATE TRIGGER merchant_no_truncate BEFORE TRUNCATE ON %I FOR EACH STATEMENT EXECUTE FUNCTION ledger_immutable()',t);
 END LOOP;
END $$;
-- Restrictive policies cap partner-reader access even within the same tenant.
CREATE POLICY partner_org_scope ON organization_records AS RESTRICTIVE USING(nullif(current_setting('kepler.partner_id',true),'') IS NULL OR organization_id=nullif(current_setting('kepler.partner_id',true),'')::uuid)
 WITH CHECK(nullif(current_setting('kepler.partner_id',true),'') IS NULL);
CREATE POLICY partner_notice_scope ON partner_notifications AS RESTRICTIVE USING(nullif(current_setting('kepler.partner_id',true),'') IS NULL OR partner_id=nullif(current_setting('kepler.partner_id',true),'')::uuid)
 WITH CHECK(nullif(current_setting('kepler.partner_id',true),'') IS NULL);
CREATE POLICY partner_terms_scope ON merchant_plan_terms AS RESTRICTIVE USING(nullif(current_setting('kepler.partner_id',true),'') IS NULL)
 WITH CHECK(nullif(current_setting('kepler.partner_id',true),'') IS NULL);
REVOKE ALL ON organization_records,organization_current,merchant_plan_terms,partner_notifications FROM PUBLIC;
SET LOCAL search_path TO DEFAULT;
