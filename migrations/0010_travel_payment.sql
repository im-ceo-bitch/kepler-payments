SET LOCAL search_path=kepler_payments,pg_catalog;
ALTER TABLE service_credentials DROP CONSTRAINT service_credentials_role_check;
ALTER TABLE service_credentials ADD CONSTRAINT service_credentials_role_check CHECK(role IN
 ('intent_reader','intent_writer','ledger_reader','ledger_writer','payment_reader','payment_operator','payment_executor','event_consumer','fx_reader','fx_quoter','fx_poster','settlement_reader','settlement_operator','settlement_approver','settlement_recorder','travel_reader','travel_operator'));

-- One immutable stream per booking; all records contain their typed canonical document.
CREATE TABLE travel_records(
 tenant_id uuid NOT NULL REFERENCES tenants(id), id uuid NOT NULL, booking_id uuid NOT NULL,
 kind text NOT NULL CHECK(kind IN('contract','attempt','reduction','service_report')),
 intent_id uuid, document jsonb NOT NULL, idempotency_key text NOT NULL CHECK(idempotency_key~'^[A-Za-z0-9_.:-]{1,128}$'),
 request_hash bytea NOT NULL CHECK(octet_length(request_hash)=32),
 actor_id uuid NOT NULL, correlation_id uuid NOT NULL, request_id uuid NOT NULL, created_at timestamptz NOT NULL,
 PRIMARY KEY(tenant_id,id), UNIQUE(tenant_id,kind,idempotency_key), UNIQUE(tenant_id,intent_id),
 FOREIGN KEY(tenant_id,booking_id) REFERENCES travel_records(tenant_id,id) DEFERRABLE INITIALLY DEFERRED,
 FOREIGN KEY(tenant_id,intent_id) REFERENCES payment_intents(tenant_id,id) DEFERRABLE INITIALLY DEFERRED,
 FOREIGN KEY(tenant_id,actor_id) REFERENCES service_credentials(tenant_id,id),
 CHECK((kind='contract')=(id=booking_id)), CHECK((kind='attempt')=(intent_id IS NOT NULL)),
 CHECK((document->>'id')::uuid IS NOT DISTINCT FROM id),
 CHECK((document#>>'{audit,actor_id}')::uuid IS NOT DISTINCT FROM actor_id AND
 (document#>>'{audit,correlation_id}')::uuid IS NOT DISTINCT FROM correlation_id AND
 (document#>>'{audit,request_id}')::uuid IS NOT DISTINCT FROM request_id AND
 (document#>>'{audit,created_at}')::timestamptz IS NOT DISTINCT FROM created_at),
 CHECK(CASE WHEN kind='contract' THEN (document#>>'{request,booking_id}')::uuid IS NOT DISTINCT FROM booking_id
 ELSE (document->>'booking_id')::uuid IS NOT DISTINCT FROM booking_id END),
 CHECK(kind<>'attempt' OR (document->>'intent_id')::uuid IS NOT DISTINCT FROM intent_id)
);
CREATE INDEX travel_booking_records ON travel_records(tenant_id,booking_id,kind,id);
CREATE UNIQUE INDEX travel_external_booking ON travel_records(tenant_id,(document#>>'{request,booking_ref}')) WHERE kind='contract';
CREATE UNIQUE INDEX travel_evidence_once ON travel_records(tenant_id,booking_id,kind,(document#>>'{request,evidence_ref}')) WHERE kind IN('reduction','service_report');
ALTER TABLE travel_records ENABLE ROW LEVEL SECURITY;
CREATE POLICY tenant_scope ON travel_records USING(tenant_id=nullif(current_setting('kepler.tenant_id',true),'')::uuid) WITH CHECK(tenant_id=nullif(current_setting('kepler.tenant_id',true),'')::uuid);
REVOKE ALL ON travel_records FROM PUBLIC;
CREATE TRIGGER travel_no_mutation BEFORE UPDATE OR DELETE ON travel_records FOR EACH ROW EXECUTE FUNCTION ledger_immutable();
CREATE TRIGGER travel_no_truncate BEFORE TRUNCATE ON travel_records FOR EACH STATEMENT EXECUTE FUNCTION ledger_immutable();

CREATE FUNCTION travel_lock(t uuid,b uuid) RETURNS void LANGUAGE sql SET search_path=pg_catalog AS $$
 SELECT pg_advisory_xact_lock(hashtextextended(t::text||':'||b::text,31010))
$$;
CREATE VIEW travel_components WITH(security_invoker=true) AS
 SELECT r.tenant_id,r.booking_id,(c#>>'{definition,id}')::uuid AS component_id,c AS component,
 (c#>>'{definition,rule,amount_minor}')::bigint AS budget
 FROM travel_records r CROSS JOIN LATERAL jsonb_array_elements(r.document#>'{request,components}') c WHERE r.kind='contract';
CREATE VIEW travel_installments WITH(security_invoker=true) AS
 SELECT r.tenant_id,r.booking_id,(i->>'id')::uuid AS installment_id,(i->>'due_at')::timestamptz AS due_at,i AS installment
 FROM travel_records r CROSS JOIN LATERAL jsonb_array_elements(r.document#>'{request,installments}') i WHERE r.kind='contract';
CREATE VIEW travel_attempt_state WITH(security_invoker=true) AS
 SELECT r.tenant_id,r.booking_id,r.id,r.intent_id,(r.document->>'installment_id')::uuid AS installment_id,
 coalesce(l.status,'draft') AS status,coalesce(l.captured,0) AS captured,
 coalesce(f.amount,0) AS funded,p.id AS plan_id
 FROM travel_records r
 LEFT JOIN LATERAL(SELECT status,captured FROM payment_lifecycle_events WHERE tenant_id=r.tenant_id AND intent_id=r.intent_id ORDER BY sequence DESC LIMIT 1) l ON true
 LEFT JOIN settlement_plans p ON p.tenant_id=r.tenant_id AND p.intent_id=r.intent_id
 LEFT JOIN LATERAL(SELECT sum(amount_minor) amount FROM settlement_funding WHERE tenant_id=r.tenant_id AND plan_id=p.id) f ON true
 WHERE r.kind='attempt';
CREATE VIEW travel_positions WITH(security_invoker=true) AS
 SELECT x.*,greatest(original-reduced-allocated,0) AS due,greatest(allocated-original+reduced,0) AS credit
 FROM(
 SELECT i.tenant_id,i.booking_id,i.installment_id,c.component_id,
 coalesce((s.share->>'amount_minor')::numeric,0) AS original,coalesce(d.amount,0) AS reduced,coalesce(f.amount,0) AS allocated
 FROM travel_installments i JOIN travel_components c USING(tenant_id,booking_id)
 LEFT JOIN LATERAL(SELECT share FROM jsonb_array_elements(i.installment->'shares') share WHERE (share->>'component_id')::uuid=c.component_id) s ON true
 LEFT JOIN LATERAL(SELECT sum((document#>>'{request,amount_minor}')::numeric) amount FROM travel_records r
 WHERE r.tenant_id=i.tenant_id AND r.booking_id=i.booking_id AND kind='reduction'
 AND (document#>>'{request,installment_id}')::uuid=i.installment_id AND (document#>>'{request,component_id}')::uuid=c.component_id) d ON true
 LEFT JOIN LATERAL(SELECT sum(l.amount_minor) amount FROM travel_attempt_state a JOIN settlement_funding_lines l ON l.tenant_id=a.tenant_id AND l.plan_id=a.plan_id
 WHERE a.tenant_id=i.tenant_id AND a.booking_id=i.booking_id AND a.installment_id=i.installment_id AND l.component_id=c.component_id) f ON true
 ) x;
CREATE FUNCTION travel_terminal(s text) RETURNS boolean LANGUAGE sql IMMUTABLE AS $$
 SELECT s IN('captured','declined','expired','canceled','partially_captured_closed')
$$;
-- Write guards independently enforce schedule arithmetic and attempts; the Rust
-- domain additionally validates the complete business shape and canonical references.
CREATE FUNCTION travel_guard_record() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
DECLARE contract_doc jsonb; req jsonb:=NEW.document->'request'; cur text; pos record; previous jsonb; expected jsonb;
BEGIN
 PERFORM travel_lock(NEW.tenant_id,NEW.booking_id);
 IF NEW.kind='contract' THEN
  IF EXISTS(SELECT 1 FROM payment_intents WHERE tenant_id=NEW.tenant_id AND booking_id=NEW.booking_id) THEN RAISE EXCEPTION 'existing payment intents' USING ERRCODE='23514'; END IF;
  cur:=req#>>'{money,currency}';
  IF NOT EXISTS(SELECT 1 FROM ledger_accounts WHERE tenant_id=NEW.tenant_id AND id=(req->>'collection_account_id')::uuid AND currency=cur AND class='asset' AND counterparty_id IS NULL)
   OR NOT coalesce(jsonb_array_length(req->'components') BETWEEN 2 AND 32 AND jsonb_array_length(req->'installments') BETWEEN 1 AND 16,false)
   OR NOT coalesce((req#>>'{money,amount_minor}')::bigint>0,false) THEN RAISE EXCEPTION 'invalid travel contract' USING ERRCODE='23514'; END IF;
  IF EXISTS(SELECT 1 FROM jsonb_array_elements(req->'components') c WHERE
   c#>>'{definition,rule,kind}' IS DISTINCT FROM 'fixed'
   OR NOT coalesce((c#>>'{definition,rule,amount_minor}')::bigint>=0,false)
   OR NOT EXISTS(SELECT 1 FROM ledger_accounts a WHERE a.tenant_id=NEW.tenant_id AND a.id=(c#>>'{definition,payable_account_id}')::uuid AND a.currency=cur
    AND a.class='liability'
    AND a.counterparty_id IS NOT DISTINCT FROM (c#>>'{definition,partner_id}')::uuid))
   OR (SELECT count(DISTINCT c#>>'{definition,id}') FROM jsonb_array_elements(req->'components') c)<>jsonb_array_length(req->'components')
   OR (SELECT count(DISTINCT c#>>'{definition,payable_account_id}') FROM jsonb_array_elements(req->'components') c)<>jsonb_array_length(req->'components')
   OR (SELECT sum((c#>>'{definition,rule,amount_minor}')::numeric) FROM jsonb_array_elements(req->'components') c) IS DISTINCT FROM (req#>>'{money,amount_minor}')::numeric
   OR (SELECT count(DISTINCT i->>'id') FROM jsonb_array_elements(req->'installments') i)<>jsonb_array_length(req->'installments')
   OR EXISTS(SELECT 1 FROM jsonb_array_elements(req->'installments') i WHERE NOT coalesce(jsonb_array_length(i->'shares') BETWEEN 1 AND 32,false)
    OR (SELECT count(DISTINCT s->>'component_id') FROM jsonb_array_elements(i->'shares') s)<>jsonb_array_length(i->'shares')
    OR EXISTS(SELECT 1 FROM jsonb_array_elements(i->'shares') s WHERE NOT coalesce((s->>'amount_minor')::bigint>0,false) OR NOT EXISTS(SELECT 1 FROM jsonb_array_elements(req->'components') c WHERE c#>>'{definition,id}'=s->>'component_id')))
   OR EXISTS(SELECT 1 FROM jsonb_array_elements(req->'components') c WHERE (c#>>'{definition,rule,amount_minor}')::numeric IS DISTINCT FROM coalesce((SELECT sum((s->>'amount_minor')::numeric) FROM jsonb_array_elements(req->'installments') i CROSS JOIN LATERAL jsonb_array_elements(i->'shares') s WHERE s->>'component_id'=c#>>'{definition,id}'),0))
   THEN RAISE EXCEPTION 'invalid travel budgets or accounts' USING ERRCODE='23514'; END IF;
  RETURN NEW;
 END IF;
 SELECT document->'request' INTO contract_doc FROM travel_records WHERE tenant_id=NEW.tenant_id AND id=NEW.booking_id AND kind='contract';
 IF NOT FOUND THEN RAISE EXCEPTION 'travel contract missing' USING ERRCODE='23514'; END IF;
 IF NEW.kind='attempt' THEN
  IF EXISTS(SELECT 1 FROM travel_attempt_state WHERE tenant_id=NEW.tenant_id AND booking_id=NEW.booking_id AND (captured<>funded OR (installment_id=(NEW.document->>'installment_id')::uuid AND NOT travel_terminal(status))))
   OR EXISTS(SELECT 1 FROM travel_positions WHERE tenant_id=NEW.tenant_id AND booking_id=NEW.booking_id AND credit>0)
   OR NOT EXISTS(SELECT 1 FROM travel_installments WHERE tenant_id=NEW.tenant_id AND booking_id=NEW.booking_id AND installment_id=(NEW.document->>'installment_id')::uuid AND due_at>clock_timestamp())
   THEN RAISE EXCEPTION 'travel attempt blocked' USING ERRCODE='23514'; END IF;
  SELECT jsonb_agg(jsonb_build_object('component_id',component_id,'amount_minor',due::text) ORDER BY component_id) INTO expected
  FROM travel_positions WHERE tenant_id=NEW.tenant_id AND booking_id=NEW.booking_id AND installment_id=(NEW.document->>'installment_id')::uuid;
  IF expected IS NULL OR expected IS DISTINCT FROM NEW.document->'shares' OR contract_doc#>>'{money,currency}' IS DISTINCT FROM NEW.document#>>'{money,currency}'
    OR (SELECT sum(due) FROM travel_positions WHERE tenant_id=NEW.tenant_id AND booking_id=NEW.booking_id AND installment_id=(NEW.document->>'installment_id')::uuid) IS DISTINCT FROM (NEW.document#>>'{money,amount_minor}')::numeric
    OR NOT coalesce((NEW.document#>>'{money,amount_minor}')::bigint>0,false)
    OR NEW.document#>>'{settlement_plan,collection_account_id}' IS DISTINCT FROM contract_doc->>'collection_account_id'
    THEN RAISE EXCEPTION 'attempt amount mismatch' USING ERRCODE='23514'; END IF;
  SELECT jsonb_agg(jsonb_set(t.component->'definition','{rule,amount_minor}',to_jsonb(p.due::text)) ORDER BY t.component_id) INTO expected
  FROM travel_components t JOIN travel_positions p USING(tenant_id,booking_id,component_id)
  WHERE t.tenant_id=NEW.tenant_id AND t.booking_id=NEW.booking_id AND p.installment_id=(NEW.document->>'installment_id')::uuid;
  IF expected IS DISTINCT FROM NEW.document#>'{settlement_plan,components}' THEN RAISE EXCEPTION 'attempt plan mismatch' USING ERRCODE='23514'; END IF;
 ELSIF NEW.kind='reduction' THEN
  IF EXISTS(SELECT 1 FROM travel_attempt_state WHERE tenant_id=NEW.tenant_id AND booking_id=NEW.booking_id AND (NOT travel_terminal(status) OR captured<>funded)) THEN RAISE EXCEPTION 'travel has pending money' USING ERRCODE='23514'; END IF;
  SELECT * INTO pos FROM travel_positions WHERE tenant_id=NEW.tenant_id AND booking_id=NEW.booking_id AND installment_id=(req->>'installment_id')::uuid AND component_id=(req->>'component_id')::uuid;
  IF NOT FOUND OR NOT coalesce((req->>'amount_minor')::bigint BETWEEN 1 AND pos.original-pos.reduced,false) THEN RAISE EXCEPTION 'invalid travel reduction' USING ERRCODE='23514'; END IF;
 ELSE
  SELECT component INTO contract_doc FROM travel_components WHERE tenant_id=NEW.tenant_id AND booking_id=NEW.booking_id AND component_id=(req->>'component_id')::uuid;
  IF NOT FOUND OR (contract_doc->>'service_units')::bigint<=0 OR NOT coalesce((req->>'fulfilled_units')::bigint>=0 AND (req->>'canceled_units')::bigint>=0 AND (req->>'fulfilled_units')::numeric+(req->>'canceled_units')::numeric<=(contract_doc->>'service_units')::numeric,false) THEN RAISE EXCEPTION 'invalid service quantities' USING ERRCODE='23514'; END IF;
  SELECT document INTO previous FROM travel_records WHERE tenant_id=NEW.tenant_id AND booking_id=NEW.booking_id AND kind='service_report' AND document#>>'{request,component_id}'=req->>'component_id' ORDER BY (document->>'revision')::bigint DESC LIMIT 1;
  IF NOT coalesce((NEW.document->>'revision')::bigint=coalesce((previous->>'revision')::bigint,0)+1
    AND (req->>'fulfilled_units')::bigint>=coalesce((previous#>>'{request,fulfilled_units}')::bigint,0)
    AND (req->>'canceled_units')::bigint>=coalesce((previous#>>'{request,canceled_units}')::bigint,0),false)
    THEN RAISE EXCEPTION 'invalid service revision' USING ERRCODE='23514'; END IF;
 END IF;
 RETURN NEW;
END $$;
CREATE FUNCTION travel_check_attempt_intent() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
BEGIN
 IF NEW.kind='attempt' AND NOT EXISTS(SELECT 1 FROM payment_intents WHERE tenant_id=NEW.tenant_id AND id=NEW.intent_id AND booking_id=NEW.booking_id AND currency=NEW.document#>>'{money,currency}' AND amount_minor=(NEW.document#>>'{money,amount_minor}')::bigint) THEN
 RAISE EXCEPTION 'travel attempt intent mismatch' USING ERRCODE='23514'; END IF;
 RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER travel_attempt_integrity AFTER INSERT ON travel_records DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION travel_check_attempt_intent();
CREATE TRIGGER travel_record_guard BEFORE INSERT ON travel_records FOR EACH ROW EXECUTE FUNCTION travel_guard_record();

CREATE FUNCTION travel_guard_intent() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
BEGIN
 PERFORM travel_lock(NEW.tenant_id,NEW.booking_id);
 IF EXISTS(SELECT 1 FROM travel_records WHERE tenant_id=NEW.tenant_id AND id=NEW.booking_id AND kind='contract')
 AND NOT EXISTS(SELECT 1 FROM travel_records WHERE tenant_id=NEW.tenant_id AND booking_id=NEW.booking_id AND intent_id=NEW.id AND kind='attempt'
 AND document#>>'{money,currency}'=NEW.currency AND (document#>>'{money,amount_minor}')::bigint=NEW.amount_minor)
 THEN RAISE EXCEPTION 'managed booking requires travel attempt' USING ERRCODE='23514'; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER travel_intent_guard BEFORE INSERT ON payment_intents FOR EACH ROW EXECUTE FUNCTION travel_guard_intent();

CREATE FUNCTION travel_guard_plan() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
DECLARE a travel_records%ROWTYPE; expected jsonb;
BEGIN
 SELECT * INTO a FROM travel_records WHERE tenant_id=NEW.tenant_id AND intent_id=NEW.intent_id;
 IF NOT FOUND THEN RETURN NEW; END IF;
 PERFORM travel_lock(a.tenant_id,a.booking_id);
 SELECT jsonb_agg(jsonb_build_object('definition',c,'initial_budget_minor',c#>>'{rule,amount_minor}') ORDER BY (c->>'id')::uuid) INTO expected
 FROM jsonb_array_elements(a.document#>'{settlement_plan,components}') c;
 IF NEW.document->'components' IS DISTINCT FROM expected OR NEW.collection_account_id IS DISTINCT FROM (a.document#>>'{settlement_plan,collection_account_id}')::uuid THEN RAISE EXCEPTION 'travel settlement plan differs' USING ERRCODE='23514'; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER travel_plan_guard BEFORE INSERT ON settlement_plans FOR EACH ROW EXECUTE FUNCTION travel_guard_plan();
CREATE FUNCTION travel_guard_lifecycle() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
DECLARE a travel_records%ROWTYPE;
BEGIN
 SELECT * INTO a FROM travel_records WHERE tenant_id=NEW.tenant_id AND intent_id=NEW.intent_id;
 IF NOT FOUND THEN RETURN NEW; END IF;
 PERFORM travel_lock(a.tenant_id,a.booking_id);
 IF NEW.event_type='command' AND NEW.snapshot#>>'{last_operation,kind}' IN('authorize','capture') THEN
  IF NOT EXISTS(SELECT 1 FROM settlement_plans WHERE tenant_id=NEW.tenant_id AND intent_id=NEW.intent_id)
   OR (NEW.snapshot#>>'{last_operation,kind}'='authorize' AND NOT EXISTS(SELECT 1 FROM travel_installments WHERE tenant_id=a.tenant_id AND booking_id=a.booking_id AND installment_id=(a.document->>'installment_id')::uuid AND due_at>clock_timestamp()))
   THEN RAISE EXCEPTION 'travel plan missing or authorization deadline passed' USING ERRCODE='23514'; END IF;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER travel_lifecycle_guard BEFORE INSERT ON payment_lifecycle_events FOR EACH ROW EXECUTE FUNCTION travel_guard_lifecycle();
CREATE FUNCTION travel_guard_settlement() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
DECLARE a record;
BEGIN
 SELECT * INTO a FROM travel_attempt_state WHERE tenant_id=NEW.tenant_id AND plan_id=NEW.plan_id;
 IF NOT FOUND THEN RETURN NEW; END IF;
 PERFORM travel_lock(a.tenant_id,a.booking_id);
 IF TG_TABLE_NAME='settlement_adjustments' AND EXISTS(SELECT 1 FROM travel_attempt_state WHERE tenant_id=a.tenant_id AND id=a.id AND (NOT travel_terminal(status) OR captured<>funded))
 THEN RAISE EXCEPTION 'travel capture allocation must finish before adjustment' USING ERRCODE='23514'; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER travel_funding_guard BEFORE INSERT ON settlement_funding FOR EACH ROW EXECUTE FUNCTION travel_guard_settlement();
CREATE TRIGGER travel_adjustment_guard BEFORE INSERT ON settlement_adjustments FOR EACH ROW EXECUTE FUNCTION travel_guard_settlement();

ALTER TABLE outbox_events DROP CONSTRAINT outbox_events_event_type_check;
ALTER TABLE outbox_events ADD COLUMN travel_record_id uuid;
ALTER TABLE outbox_events ADD COLUMN intent_resource_id uuid GENERATED ALWAYS AS(CASE WHEN event_type<>'travel.changed.v1' THEN resource_id END) STORED;
ALTER TABLE outbox_events DROP CONSTRAINT outbox_events_tenant_id_resource_id_fkey;
ALTER TABLE outbox_events ADD FOREIGN KEY(tenant_id,intent_resource_id) REFERENCES payment_intents(tenant_id,id);
ALTER TABLE outbox_events ADD FOREIGN KEY(tenant_id,travel_record_id) REFERENCES travel_records(tenant_id,id);
ALTER TABLE outbox_events ADD CONSTRAINT outbox_events_event_type_check CHECK(event_type IN('payment_intent.draft_created.v1','payment.lifecycle.changed.v1','settlement.changed.v1','travel.changed.v1'));
ALTER TABLE outbox_events ADD CONSTRAINT outbox_travel_presence CHECK((event_type='travel.changed.v1')=(travel_record_id IS NOT NULL));
DROP INDEX outbox_draft_once;
CREATE UNIQUE INDEX outbox_draft_once ON outbox_events(tenant_id,event_type,resource_id) WHERE lifecycle_event_id IS NULL AND settlement_record_id IS NULL AND travel_record_id IS NULL;
CREATE UNIQUE INDEX outbox_travel_once ON outbox_events(tenant_id,travel_record_id) WHERE travel_record_id IS NOT NULL;
CREATE FUNCTION travel_notify() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
BEGIN
 INSERT INTO outbox_events(tenant_id,id,correlation_id,event_type,resource_id,payload,travel_record_id)
 VALUES(NEW.tenant_id,gen_random_uuid(),NEW.correlation_id,'travel.changed.v1',NEW.booking_id,jsonb_build_object('kind',NEW.kind,'record_id',NEW.id,'booking_id',NEW.booking_id,'intent_id',NEW.intent_id),NEW.id);
 RETURN NULL;
END $$;
CREATE TRIGGER travel_notify_record AFTER INSERT ON travel_records FOR EACH ROW EXECUTE FUNCTION travel_notify();
REVOKE ALL ON travel_components,travel_installments,travel_attempt_state,travel_positions FROM PUBLIC;
SET LOCAL search_path TO DEFAULT;
