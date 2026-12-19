SET LOCAL search_path=kepler_payments,pg_catalog;
DO $$ BEGIN
 IF EXISTS(SELECT 1 FROM ledger_journals WHERE source_system='kepler.returns.v1') THEN
  RAISE EXCEPTION 'existing reserved returns journal namespace; reconcile first';
 END IF;
END $$;
ALTER TABLE service_credentials DROP CONSTRAINT service_credentials_role_check;
ALTER TABLE service_credentials ADD CONSTRAINT service_credentials_role_check CHECK(role IN
 ('intent_reader','intent_writer','ledger_reader','ledger_writer','payment_reader','payment_operator','payment_executor','event_consumer','fx_reader','fx_quoter','fx_poster','settlement_reader','settlement_operator','settlement_approver','settlement_recorder','travel_reader','travel_operator','refund_reader','refund_operator','refund_approver','refund_recorder'));
CREATE TABLE refund_cases(
 tenant_id uuid NOT NULL,id uuid NOT NULL,kind text NOT NULL CHECK(kind IN('refund','dispute')),intent_id uuid NOT NULL,plan_id uuid NOT NULL,route_id uuid NOT NULL,
 currency text NOT NULL,amount_minor bigint NOT NULL CHECK(amount_minor>0),document jsonb NOT NULL,
 idempotency_key text NOT NULL CHECK(idempotency_key~'^[A-Za-z0-9_.:-]{1,128}$'),request_hash bytea NOT NULL CHECK(octet_length(request_hash)=32),
 actor_id uuid NOT NULL,correlation_id uuid NOT NULL,request_id uuid NOT NULL,created_at timestamptz NOT NULL,
 PRIMARY KEY(tenant_id,id),UNIQUE(tenant_id,kind,idempotency_key),UNIQUE(tenant_id,id,route_id),
 FOREIGN KEY(tenant_id,intent_id) REFERENCES payment_intents(tenant_id,id),
 FOREIGN KEY(tenant_id,plan_id,currency) REFERENCES settlement_plans(tenant_id,id,currency),
 FOREIGN KEY(tenant_id,route_id) REFERENCES provider_routes(tenant_id,id),
 FOREIGN KEY(tenant_id,actor_id) REFERENCES service_credentials(tenant_id,id),
 CHECK((document->>'id')::uuid IS NOT DISTINCT FROM id AND document->>'kind' IS NOT DISTINCT FROM kind
 AND (document#>>'{request,intent_id}')::uuid IS NOT DISTINCT FROM intent_id AND (document->>'plan_id')::uuid IS NOT DISTINCT FROM plan_id
 AND (document->>'route_id')::uuid IS NOT DISTINCT FROM route_id AND document#>>'{request,money,currency}' IS NOT DISTINCT FROM currency
 AND (document#>>'{request,money,amount_minor}')::bigint IS NOT DISTINCT FROM amount_minor
 AND (document#>>'{audit,actor_id}')::uuid IS NOT DISTINCT FROM actor_id AND (document#>>'{audit,correlation_id}')::uuid IS NOT DISTINCT FROM correlation_id
 AND (document#>>'{audit,request_id}')::uuid IS NOT DISTINCT FROM request_id AND (document#>>'{audit,created_at}')::timestamptz IS NOT DISTINCT FROM created_at)
);
CREATE INDEX refund_cases_intent ON refund_cases(tenant_id,intent_id,id);
CREATE INDEX refund_cases_plan ON refund_cases(tenant_id,plan_id);
CREATE UNIQUE INDEX refund_dispute_external ON refund_cases(tenant_id,route_id,(document#>>'{request,opening_evidence,external_ref}')) WHERE kind='dispute';
CREATE UNIQUE INDEX refund_dispute_evidence ON refund_cases(tenant_id,route_id,(document#>>'{request,opening_evidence,evidence_ref}')) WHERE kind='dispute';
CREATE TABLE refund_events(
 tenant_id uuid NOT NULL,id uuid NOT NULL,case_id uuid NOT NULL,route_id uuid NOT NULL,revision bigint NOT NULL CHECK(revision>0),
 status text NOT NULL CHECK(status IN('approved','claimed','unknown','pending','succeeded','failed','canceled','debited','lost','won','recovered')),
 journal_id uuid,document jsonb NOT NULL,
 idempotency_key text NOT NULL CHECK(idempotency_key~'^[A-Za-z0-9_.:-]{1,128}$'),request_hash bytea NOT NULL CHECK(octet_length(request_hash)=32),
 actor_id uuid NOT NULL,correlation_id uuid NOT NULL,request_id uuid NOT NULL,created_at timestamptz NOT NULL,
 PRIMARY KEY(tenant_id,id),UNIQUE(tenant_id,case_id,revision),UNIQUE(tenant_id,idempotency_key),UNIQUE(tenant_id,journal_id),
 FOREIGN KEY(tenant_id,case_id,route_id) REFERENCES refund_cases(tenant_id,id,route_id),
 FOREIGN KEY(tenant_id,actor_id) REFERENCES service_credentials(tenant_id,id),
 FOREIGN KEY(tenant_id,journal_id) REFERENCES ledger_journals(tenant_id,id) DEFERRABLE INITIALLY DEFERRED,
 CHECK((document->>'id')::uuid IS NOT DISTINCT FROM id AND (document->>'case_id')::uuid IS NOT DISTINCT FROM case_id
 AND (document->>'revision')::bigint IS NOT DISTINCT FROM revision AND document->>'status' IS NOT DISTINCT FROM status
 AND (document->>'journal_id')::uuid IS NOT DISTINCT FROM journal_id AND (document#>>'{audit,actor_id}')::uuid IS NOT DISTINCT FROM actor_id
 AND (document#>>'{audit,correlation_id}')::uuid IS NOT DISTINCT FROM correlation_id
 AND (document#>>'{audit,request_id}')::uuid IS NOT DISTINCT FROM request_id AND (document#>>'{audit,created_at}')::timestamptz IS NOT DISTINCT FROM created_at)
);
CREATE UNIQUE INDEX refund_event_evidence ON refund_events(tenant_id,route_id,(document#>>'{command,evidence,evidence_ref}')) WHERE document#>>'{command,evidence,evidence_ref}' IS NOT NULL;
CREATE INDEX refund_external_lookup ON refund_events(tenant_id,route_id,(document#>>'{command,evidence,external_ref}'));
DO $$ DECLARE t text; BEGIN
 FOREACH t IN ARRAY ARRAY['refund_cases','refund_events'] LOOP
  EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY',t);
  EXECUTE format('CREATE POLICY tenant_scope ON %I USING(tenant_id=nullif(current_setting(''kepler.tenant_id'',true),'''')::uuid) WITH CHECK(tenant_id=nullif(current_setting(''kepler.tenant_id'',true),'''')::uuid)',t);
  EXECUTE format('CREATE TRIGGER refund_no_mutation BEFORE UPDATE OR DELETE ON %I FOR EACH ROW EXECUTE FUNCTION ledger_immutable()',t);
  EXECUTE format('CREATE TRIGGER refund_no_truncate BEFORE TRUNCATE ON %I FOR EACH STATEMENT EXECUTE FUNCTION ledger_immutable()',t);
 END LOOP;
END $$;
CREATE VIEW refund_case_state WITH(security_invoker=true) AS
 SELECT c.*,coalesce(e.status,CASE c.kind WHEN 'refund' THEN 'requested' ELSE 'opened' END) state,coalesce(e.revision,0) revision,
 coalesce(x.external_ref,c.document#>>'{request,opening_evidence,external_ref}') external_ref
 FROM refund_cases c
 LEFT JOIN LATERAL(SELECT status,revision FROM refund_events WHERE tenant_id=c.tenant_id AND case_id=c.id ORDER BY revision DESC LIMIT 1)e ON true
 LEFT JOIN LATERAL(SELECT document#>>'{command,evidence,external_ref}' external_ref FROM refund_events WHERE tenant_id=c.tenant_id AND case_id=c.id AND document#>>'{command,evidence,external_ref}' IS NOT NULL ORDER BY revision DESC LIMIT 1)x ON true;
CREATE VIEW refund_allocations WITH(security_invoker=true) AS
 SELECT c.tenant_id,c.id case_id,c.plan_id,c.intent_id,c.kind,c.state,(a->>'component_id')::uuid component_id,
 (a->>'amount_minor')::bigint amount_minor,(a->>'liability_minor')::bigint liability_minor,(a->>'loss_minor')::bigint loss_minor
 FROM refund_case_state c CROSS JOIN LATERAL jsonb_array_elements(c.document->'allocations') a;
CREATE VIEW refund_capacity WITH(security_invoker=true) AS
 SELECT p.tenant_id,p.plan_id,p.component_id,p.currency,coalesce(f.captured,0) captured,
 coalesce(a.held,0) held,coalesce(a.returned,0) returned,coalesce(a.liability_held,0) liability_held,coalesce(a.liability_returned,0) liability_returned,
 coalesce(f.captured,0)-coalesce(a.held,0)-coalesce(a.returned,0) available,
 p.accrued-p.paid-p.reserved-coalesce(a.liability_held,0)-coalesce(a.liability_returned,0) liability_available
 FROM settlement_positions p
 LEFT JOIN LATERAL(SELECT sum(amount_minor) captured FROM settlement_funding_lines WHERE tenant_id=p.tenant_id AND plan_id=p.plan_id AND component_id=p.component_id) f ON true
 LEFT JOIN LATERAL(SELECT sum(amount_minor) FILTER(WHERE state IN('requested','approved','claimed','unknown','pending','opened')) held,
 sum(amount_minor) FILTER(WHERE state IN('succeeded','debited','lost')) returned,
 sum(liability_minor) FILTER(WHERE state IN('requested','approved','claimed','unknown','pending','opened')) liability_held,
 sum(liability_minor) FILTER(WHERE state IN('succeeded','debited','lost')) liability_returned
 FROM refund_allocations WHERE tenant_id=p.tenant_id AND plan_id=p.plan_id AND component_id=p.component_id) a ON true;
-- Booking-level credit reflects only successful voluntary refunds, not disputes.
CREATE VIEW travel_refund_amounts WITH(security_invoker=true) AS
 SELECT t.tenant_id,t.booking_id,t.installment_id,a.component_id,
 coalesce(sum(a.amount_minor) FILTER(WHERE a.state='succeeded'),0) refunded,
 coalesce(sum(a.amount_minor) FILTER(WHERE a.state IN('requested','approved','claimed','unknown','pending')),0) held
 FROM travel_attempt_state t JOIN refund_allocations a ON a.tenant_id=t.tenant_id AND a.intent_id=t.intent_id AND a.kind='refund'
 GROUP BY t.tenant_id,t.booking_id,t.installment_id,a.component_id;
CREATE OR REPLACE VIEW travel_positions WITH(security_invoker=true) AS
 SELECT x.tenant_id,x.booking_id,x.installment_id,x.component_id,x.original,x.reduced,x.allocated,
 greatest(x.original-x.reduced-x.allocated+coalesce(a.refunded,0),0) due,
 greatest(x.allocated-coalesce(a.refunded,0)-x.original+x.reduced,0) credit,
 coalesce(a.refunded,0) refunded
 FROM(
 SELECT i.tenant_id,i.booking_id,i.installment_id,c.component_id,
 coalesce((s.share->>'amount_minor')::numeric,0) AS original,coalesce(d.amount,0) AS reduced,coalesce(f.amount,0) AS allocated
 FROM travel_installments i JOIN travel_components c USING(tenant_id,booking_id)
 LEFT JOIN LATERAL(SELECT share FROM jsonb_array_elements(i.installment->'shares') share WHERE (share->>'component_id')::uuid=c.component_id) s ON true
 LEFT JOIN LATERAL(SELECT sum((document#>>'{request,amount_minor}')::numeric) amount FROM travel_records r
 WHERE r.tenant_id=i.tenant_id AND r.booking_id=i.booking_id AND kind='reduction'
 AND (document#>>'{request,installment_id}')::uuid=i.installment_id AND (document#>>'{request,component_id}')::uuid=c.component_id) d ON true
 LEFT JOIN LATERAL(SELECT sum(l.amount_minor) amount FROM travel_attempt_state t JOIN settlement_funding_lines l ON l.tenant_id=t.tenant_id AND l.plan_id=t.plan_id
 WHERE t.tenant_id=i.tenant_id AND t.booking_id=i.booking_id AND t.installment_id=i.installment_id AND l.component_id=c.component_id) f ON true
 ) x LEFT JOIN travel_refund_amounts a USING(tenant_id,booking_id,installment_id,component_id);

CREATE FUNCTION refund_assert_capacity(t uuid,p uuid) RETURNS void LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
BEGIN
 IF EXISTS(SELECT 1 FROM refund_capacity WHERE tenant_id=t AND plan_id=p AND (available<0 OR liability_available<0 OR held<0 OR returned<0))
 THEN RAISE EXCEPTION 'refund/settlement capacity exceeded' USING ERRCODE='23514'; END IF;
END $$;
-- Replace the previous assertion body, preserving all gross settlement invariants.
CREATE OR REPLACE FUNCTION settlement_assert_positions(t uuid,p uuid) RETURNS void LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
BEGIN
 IF EXISTS(SELECT 1 FROM settlement_positions WHERE tenant_id=t AND plan_id=p AND (budget<0 OR accrued<0 OR accrued>budget OR paid<0 OR reserved<0 OR reserved+paid>accrued))
 OR NOT EXISTS(SELECT 1 FROM settlement_plans s WHERE s.tenant_id=t AND s.id=p AND
   s.total_minor=(SELECT sum(budget) FROM settlement_positions WHERE tenant_id=t AND plan_id=p)
   AND coalesce((SELECT sum(amount_minor) FROM settlement_funding WHERE tenant_id=t AND plan_id=p),0)=(SELECT sum(accrued) FROM settlement_positions WHERE tenant_id=t AND plan_id=p))
 THEN RAISE EXCEPTION 'settlement position invariant' USING ERRCODE='23514'; END IF;
 PERFORM refund_assert_capacity(t,p);
END $$;
CREATE FUNCTION refund_check_evidence(t uuid,c uuid,r uuid,pay text,ccy text,m bigint,e jsonb,previous_ref text) RETURNS void LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
BEGIN
 IF NOT coalesce((e->>'route_id')::uuid=r AND e->>'payment_ref'=pay AND e#>>'{money,currency}'=ccy AND (e#>>'{money,amount_minor}')::bigint=m
 AND e->>'external_ref'~'^[A-Za-z0-9_.:-]{1,128}$' AND e->>'evidence_ref'~'^[A-Za-z0-9_.:-]{1,128}$'
 AND (e->>'observed_at')::timestamptz<=clock_timestamp()+interval '5 minutes'
 AND (previous_ref IS NULL OR e->>'external_ref'=previous_ref),false)
 OR EXISTS(SELECT 1 FROM refund_cases a WHERE a.tenant_id=t AND a.route_id=r AND (a.document#>>'{request,opening_evidence,evidence_ref}'=e->>'evidence_ref' OR (a.id<>c AND a.document#>>'{request,opening_evidence,external_ref}'=e->>'external_ref')))
 OR EXISTS(SELECT 1 FROM refund_events a WHERE a.tenant_id=t AND a.route_id=r AND (a.document#>>'{command,evidence,evidence_ref}'=e->>'evidence_ref' OR (a.case_id<>c AND a.document#>>'{command,evidence,external_ref}'=e->>'external_ref')))
 THEN RAISE EXCEPTION 'mismatched or duplicate external evidence' USING ERRCODE='23514'; END IF;
END $$;
CREATE FUNCTION refund_guard_case() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
DECLARE req jsonb:=NEW.document->'request'; i payment_intents%ROWTYPE; p settlement_plans%ROWTYPE; l payment_lifecycle_events%ROWTYPE; a record; s jsonb; expected jsonb:='[]'; liability numeric; loss numeric; v numeric; total numeric:=0; needs_loss boolean:=false; last_id uuid; cid uuid; role_name text; tr record;
BEGIN
 PERFORM settlement_lock(NEW.tenant_id);
 SELECT * INTO STRICT i FROM payment_intents WHERE tenant_id=NEW.tenant_id AND id=NEW.intent_id;
 PERFORM travel_lock(NEW.tenant_id,i.booking_id);
 SELECT role INTO role_name FROM service_credentials WHERE tenant_id=NEW.tenant_id AND id=NEW.actor_id AND revoked_at IS NULL AND expires_at>clock_timestamp();
 IF role_name IS DISTINCT FROM (CASE NEW.kind WHEN 'refund' THEN 'refund_operator' ELSE 'refund_recorder' END) THEN RAISE EXCEPTION 'refund case role' USING ERRCODE='23514'; END IF;
 SELECT * INTO STRICT p FROM settlement_plans WHERE tenant_id=NEW.tenant_id AND id=NEW.plan_id;
 SELECT * INTO l FROM payment_lifecycle_events WHERE tenant_id=NEW.tenant_id AND intent_id=NEW.intent_id ORDER BY sequence DESC LIMIT 1;
 IF p.intent_id<>NEW.intent_id OR NOT coalesce(travel_terminal(l.status) AND l.captured>0 AND l.captured>=NEW.amount_minor,false)
 OR l.captured<>coalesce((SELECT sum(amount_minor) FROM settlement_funding WHERE tenant_id=NEW.tenant_id AND plan_id=NEW.plan_id),0)
 OR NOT EXISTS(SELECT 1 FROM provider_intent_bindings WHERE tenant_id=NEW.tenant_id AND intent_id=NEW.intent_id AND route_id=NEW.route_id)
 OR NEW.document->>'payment_ref' IS DISTINCT FROM l.snapshot->>'authorization_provider_id'
 OR NOT coalesce(NEW.document->>'payment_ref'~'^[A-Za-z0-9_.:-]{1,128}$' AND req->>'reason_ref'~'^[A-Za-z0-9_.:-]{1,128}$' AND jsonb_array_length(req->'shares') BETWEEN 1 AND 32,false)
 THEN RAISE EXCEPTION 'case requires terminal fully allocated capture' USING ERRCODE='23514'; END IF;
 IF NEW.kind='dispute' THEN
  PERFORM refund_check_evidence(NEW.tenant_id,NEW.id,NEW.route_id,NEW.document->>'payment_ref',NEW.currency,NEW.amount_minor,req->'opening_evidence',NULL);
 ELSIF req->'opening_evidence' IS DISTINCT FROM 'null'::jsonb THEN RAISE EXCEPTION 'refund cannot start with provider success' USING ERRCODE='23514';
 END IF;
 SELECT * INTO tr FROM travel_attempt_state WHERE tenant_id=NEW.tenant_id AND intent_id=NEW.intent_id;
 IF NEW.kind='refund' AND tr.id IS NOT NULL AND EXISTS(SELECT 1 FROM travel_attempt_state WHERE tenant_id=NEW.tenant_id AND booking_id=i.booking_id AND (NOT travel_terminal(status) OR captured<>funded))
 THEN RAISE EXCEPTION 'travel operations still active' USING ERRCODE='23514'; END IF;
 FOR s IN SELECT value FROM jsonb_array_elements(req->'shares') ORDER BY (value->>'component_id')::uuid LOOP
  cid:=(s->>'component_id')::uuid; v:=(s->>'amount_minor')::bigint;
  SELECT * INTO a FROM refund_capacity WHERE tenant_id=NEW.tenant_id AND plan_id=NEW.plan_id AND component_id=cid;
  IF NOT FOUND OR NOT coalesce(v>0 AND v<=a.available AND a.liability_available>=0 AND (last_id IS NULL OR cid>last_id),false)
  THEN RAISE EXCEPTION 'refund exceeds capture allocation' USING ERRCODE='23514'; END IF;
  IF NEW.kind='refund' AND tr.id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM travel_positions x LEFT JOIN travel_refund_amounts y USING(tenant_id,booking_id,installment_id,component_id)
    WHERE x.tenant_id=NEW.tenant_id AND x.booking_id=i.booking_id AND x.installment_id=tr.installment_id AND x.component_id=cid AND v<=x.credit-coalesce(y.held,0))
  THEN RAISE EXCEPTION 'travel refund exceeds documented credit' USING ERRCODE='23514'; END IF;
  liability:=least(v,a.liability_available); loss:=v-liability; needs_loss:=needs_loss OR loss>0;
  expected:=expected||jsonb_build_array(jsonb_build_object('component_id',cid,'amount_minor',v::text,'liability_minor',liability::text,'loss_minor',loss::text));
  total:=total+v; last_id:=cid;
 END LOOP;
 IF total<>NEW.amount_minor OR expected IS DISTINCT FROM NEW.document->'allocations'
 OR ((needs_loss OR req->>'loss_account_id' IS NOT NULL) AND NOT EXISTS(SELECT 1 FROM ledger_accounts WHERE tenant_id=NEW.tenant_id AND id=(req->>'loss_account_id')::uuid AND currency=NEW.currency AND class='expense' AND counterparty_id IS NULL))
 THEN RAISE EXCEPTION 'invalid case allocations or loss account' USING ERRCODE='23514'; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER refund_case_guard BEFORE INSERT ON refund_cases FOR EACH ROW EXECUTE FUNCTION refund_guard_case();
CREATE FUNCTION refund_guard_event() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
DECLARE c refund_case_state%ROWTYPE; cmd text:=NEW.document#>>'{command,kind}'; ev jsonb:=NEW.document#>'{command,evidence}'; expected text; actor_role text; booking uuid; journal_required boolean; prior_observed timestamptz;
BEGIN
 PERFORM settlement_lock(NEW.tenant_id);
 SELECT * INTO STRICT c FROM refund_case_state WHERE tenant_id=NEW.tenant_id AND id=NEW.case_id;
 SELECT booking_id INTO STRICT booking FROM payment_intents WHERE tenant_id=NEW.tenant_id AND id=c.intent_id;
 PERFORM travel_lock(NEW.tenant_id,booking);
 SELECT role INTO actor_role FROM service_credentials WHERE tenant_id=NEW.tenant_id AND id=NEW.actor_id AND revoked_at IS NULL AND expires_at>clock_timestamp();
 IF actor_role IS DISTINCT FROM (CASE WHEN cmd IN('approve','cancel') THEN 'refund_approver' WHEN cmd='claim' THEN 'refund_operator' ELSE 'refund_recorder' END)
 OR (cmd='approve' AND NEW.actor_id=c.actor_id) OR NEW.revision<>c.revision+1 OR NEW.route_id<>c.route_id THEN RAISE EXCEPTION 'case role or revision' USING ERRCODE='23514'; END IF;
 expected:=CASE
 WHEN c.kind='refund' AND c.state='requested' AND cmd='approve' THEN 'approved'
 WHEN c.kind='refund' AND c.state IN('requested','approved') AND cmd='cancel' THEN 'canceled'
 WHEN c.kind='refund' AND c.state='approved' AND cmd='claim' THEN 'claimed'
 WHEN c.kind='refund' AND c.state IN('claimed','pending') AND cmd='mark_unknown' THEN 'unknown'
 WHEN c.kind='refund' AND c.state IN('claimed','unknown','pending') AND cmd='pending' THEN 'pending'
 WHEN c.kind='refund' AND c.state IN('claimed','unknown','pending') AND cmd='succeed' THEN 'succeeded'
 WHEN c.kind='refund' AND c.state IN('claimed','unknown','pending') AND cmd='fail' THEN 'failed'
 WHEN c.kind='dispute' AND c.state='opened' AND cmd='dispute_debit' THEN 'debited'
 WHEN c.kind='dispute' AND c.state IN('opened','debited') AND cmd='dispute_lose' THEN 'lost'
 WHEN c.kind='dispute' AND c.state IN('opened','debited') AND cmd='dispute_win' THEN 'won'
 WHEN c.kind='dispute' AND c.state='lost' AND cmd='dispute_recover' THEN 'recovered' END;
 IF expected IS NULL OR expected<>NEW.status THEN RAISE EXCEPTION 'invalid return lifecycle transition' USING ERRCODE='23514'; END IF;
 IF cmd IN('pending','succeed','fail','dispute_debit','dispute_lose','dispute_win','dispute_recover') THEN
  PERFORM refund_check_evidence(c.tenant_id,c.id,c.route_id,c.document->>'payment_ref',c.currency,c.amount_minor,ev,c.external_ref);
  SELECT max((document#>>'{command,evidence,observed_at}')::timestamptz) INTO prior_observed FROM refund_events WHERE tenant_id=c.tenant_id AND case_id=c.id;
  IF (ev->>'observed_at')::timestamptz<greatest(prior_observed,(c.document#>>'{request,opening_evidence,observed_at}')::timestamptz) THEN RAISE EXCEPTION 'stale return evidence' USING ERRCODE='23514'; END IF;
 ELSIF ev IS NOT NULL THEN RAISE EXCEPTION 'unexpected external evidence' USING ERRCODE='23514'; END IF;
 journal_required:=(NEW.status IN('succeeded','debited','lost') AND c.state NOT IN('debited','lost')) OR (NEW.status IN('won','recovered') AND c.state IN('debited','lost'));
 IF journal_required<>(NEW.journal_id IS NOT NULL) THEN RAISE EXCEPTION 'refund journal presence' USING ERRCODE='23514'; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER refund_event_guard BEFORE INSERT ON refund_events FOR EACH ROW EXECUTE FUNCTION refund_guard_event();

CREATE FUNCTION refund_guard_commit() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
DECLARE c refund_cases%ROWTYPE; p settlement_plans%ROWTYPE; expected jsonb; restore boolean;
BEGIN
 IF TG_TABLE_NAME='refund_cases' THEN PERFORM refund_assert_capacity(NEW.tenant_id,NEW.plan_id); RETURN NULL; END IF;
 SELECT * INTO STRICT c FROM refund_cases WHERE tenant_id=NEW.tenant_id AND id=NEW.case_id;
 PERFORM refund_assert_capacity(c.tenant_id,c.plan_id);
 IF NEW.journal_id IS NULL THEN RETURN NULL; END IF;
 SELECT * INTO STRICT p FROM settlement_plans WHERE tenant_id=c.tenant_id AND id=c.plan_id;
 restore:=NEW.status IN('won','recovered');
 SELECT jsonb_agg(jsonb_build_object('account_id',a,'side',s,'amount_minor',m::text) ORDER BY a) INTO expected FROM(
  SELECT p.collection_account_id a,CASE WHEN restore THEN 'debit' ELSE 'credit' END s,c.amount_minor::numeric m
  UNION ALL
  SELECT x.payable_account_id,CASE WHEN restore THEN 'credit' ELSE 'debit' END,(v->>'liability_minor')::numeric
   FROM jsonb_array_elements(c.document->'allocations') v JOIN settlement_components x ON x.tenant_id=c.tenant_id AND x.plan_id=c.plan_id AND x.id=(v->>'component_id')::uuid WHERE (v->>'liability_minor')::bigint>0
  UNION ALL
  SELECT (c.document#>>'{request,loss_account_id}')::uuid,CASE WHEN restore THEN 'credit' ELSE 'debit' END,sum((v->>'loss_minor')::numeric)
   FROM jsonb_array_elements(c.document->'allocations') v HAVING sum((v->>'loss_minor')::numeric)>0
 )z;
 IF NOT EXISTS(SELECT 1 FROM ledger_journals WHERE tenant_id=c.tenant_id AND id=NEW.journal_id AND currency=c.currency AND source_system='kepler.returns.v1'
  AND source_event_id=NEW.id::text AND reference_id=NEW.id AND reversal_of IS NULL AND created_xid=pg_current_xact_id()
  AND actor_id=NEW.actor_id AND correlation_id=NEW.correlation_id AND request_id=NEW.request_id)
 OR expected IS DISTINCT FROM (SELECT jsonb_agg(jsonb_build_object('account_id',account_id,'side',side,'amount_minor',amount_minor::text) ORDER BY account_id) FROM ledger_lines WHERE tenant_id=c.tenant_id AND journal_id=NEW.journal_id)
 THEN RAISE EXCEPTION 'missing or incorrect return journal' USING ERRCODE='23514'; END IF;
 RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER refund_case_commit AFTER INSERT ON refund_cases DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION refund_guard_commit();
CREATE CONSTRAINT TRIGGER refund_event_commit AFTER INSERT ON refund_events DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION refund_guard_commit();
CREATE FUNCTION refund_guard_ledger() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
BEGIN
 IF NEW.reversal_of IS NOT NULL AND EXISTS(SELECT 1 FROM refund_events WHERE tenant_id=NEW.tenant_id AND journal_id=NEW.reversal_of)
 OR NEW.source_system='kepler.returns.v1' AND NOT EXISTS(SELECT 1 FROM refund_events WHERE tenant_id=NEW.tenant_id AND journal_id=NEW.id)
 THEN RAISE EXCEPTION 'reserved refund accounting namespace' USING ERRCODE='23514'; END IF;RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER refund_ledger_guard AFTER INSERT ON ledger_journals DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION refund_guard_ledger();

-- A dispute is not a voluntary travel reduction; do not re-charge unresolved/lost disputes.
CREATE FUNCTION refund_travel_blocked(t uuid,b uuid) RETURNS boolean LANGUAGE sql SET search_path=kepler_payments,pg_catalog AS $$
 SELECT EXISTS(SELECT 1 FROM refund_case_state c JOIN payment_intents i ON i.tenant_id=c.tenant_id AND i.id=c.intent_id
 WHERE i.tenant_id=t AND i.booking_id=b AND (c.kind='dispute' AND c.state IN('opened','debited','lost') OR c.kind='refund' AND c.state IN('requested','approved','claimed','unknown','pending')))
$$;
CREATE FUNCTION refund_travel_guard() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
BEGIN
 IF NEW.kind IN('attempt','reduction') THEN
  PERFORM travel_lock(NEW.tenant_id,NEW.booking_id);
  IF refund_travel_blocked(NEW.tenant_id,NEW.booking_id) THEN RAISE EXCEPTION 'travel return or dispute unresolved' USING ERRCODE='23514'; END IF;
 END IF;RETURN NEW;
END $$;
CREATE TRIGGER refund_travel_guard BEFORE INSERT ON travel_records FOR EACH ROW EXECUTE FUNCTION refund_travel_guard();
CREATE FUNCTION refund_travel_lifecycle() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
DECLARE b uuid;
BEGIN
 IF NEW.event_type='command' AND NEW.snapshot#>>'{last_operation,kind}' IN('authorize','capture') THEN
  SELECT booking_id INTO b FROM travel_records WHERE tenant_id=NEW.tenant_id AND intent_id=NEW.intent_id AND kind='attempt';
  IF b IS NOT NULL THEN PERFORM travel_lock(NEW.tenant_id,b);
   IF refund_travel_blocked(NEW.tenant_id,b) THEN RAISE EXCEPTION 'unresolved travel return/dispute' USING ERRCODE='23514'; END IF;
  END IF;
 END IF; RETURN NEW;
END $$;
CREATE TRIGGER refund_travel_lifecycle BEFORE INSERT ON payment_lifecycle_events FOR EACH ROW EXECUTE FUNCTION refund_travel_lifecycle();

-- Existing resource_id remains payment intent. Store new notification references separately.
ALTER TABLE outbox_events DROP CONSTRAINT outbox_events_event_type_check;
ALTER TABLE outbox_events ADD COLUMN refund_case_id uuid;
ALTER TABLE outbox_events ADD COLUMN refund_event_id uuid;
ALTER TABLE outbox_events ADD CONSTRAINT outbox_events_event_type_check CHECK(event_type IN('payment_intent.draft_created.v1','payment.lifecycle.changed.v1','settlement.changed.v1','travel.changed.v1','refund.changed.v1','dispute.changed.v1'));
ALTER TABLE outbox_events ADD CONSTRAINT outbox_return_presence CHECK((event_type IN('refund.changed.v1','dispute.changed.v1'))=(refund_case_id IS NOT NULL) AND (refund_event_id IS NULL OR refund_case_id IS NOT NULL));
ALTER TABLE outbox_events ADD FOREIGN KEY(tenant_id,refund_case_id) REFERENCES refund_cases(tenant_id,id);
ALTER TABLE outbox_events ADD FOREIGN KEY(tenant_id,refund_event_id) REFERENCES refund_events(tenant_id,id);
DROP INDEX outbox_draft_once;
CREATE UNIQUE INDEX outbox_draft_once ON outbox_events(tenant_id,event_type,resource_id) WHERE lifecycle_event_id IS NULL AND settlement_record_id IS NULL AND travel_record_id IS NULL AND refund_case_id IS NULL;
CREATE UNIQUE INDEX outbox_return_case_once ON outbox_events(tenant_id,refund_case_id) WHERE refund_case_id IS NOT NULL AND refund_event_id IS NULL;
CREATE UNIQUE INDEX outbox_return_event_once ON outbox_events(tenant_id,refund_event_id) WHERE refund_event_id IS NOT NULL;
CREATE FUNCTION refund_notify() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
DECLARE c refund_cases%ROWTYPE; e uuid; state text; revision bigint;
BEGIN
 IF TG_TABLE_NAME='refund_cases' THEN c:=NEW;state:=CASE c.kind WHEN 'refund' THEN 'requested' ELSE 'opened' END;revision:=0;
 ELSE SELECT * INTO STRICT c FROM refund_cases WHERE tenant_id=NEW.tenant_id AND id=NEW.case_id; e:=NEW.id;state:=NEW.status;revision:=NEW.revision;END IF;
 INSERT INTO outbox_events(tenant_id,id,correlation_id,event_type,resource_id,payload,refund_case_id,refund_event_id)
 VALUES(c.tenant_id,gen_random_uuid(),NEW.correlation_id,c.kind||'.changed.v1',c.intent_id,jsonb_build_object('case_id',c.id,'intent_id',c.intent_id,'event_id',e,'status',state,'revision',revision),c.id,e);
 RETURN NULL;
END $$;
CREATE TRIGGER refund_case_notify AFTER INSERT ON refund_cases FOR EACH ROW EXECUTE FUNCTION refund_notify();
CREATE TRIGGER refund_event_notify AFTER INSERT ON refund_events FOR EACH ROW EXECUTE FUNCTION refund_notify();
REVOKE ALL ON refund_cases,refund_events,refund_case_state,refund_allocations,refund_capacity,travel_refund_amounts FROM PUBLIC;
SET LOCAL search_path TO DEFAULT;
