SET LOCAL search_path=kepler_payments,pg_catalog;
DO $$ BEGIN
 IF EXISTS(SELECT 1 FROM ledger_journals WHERE source_system='kepler.settlement.v1') THEN
   RAISE EXCEPTION 'existing reserved settlement journal namespace; review historic journals';
 END IF;
END $$;
ALTER TABLE service_credentials DROP CONSTRAINT service_credentials_role_check;
ALTER TABLE service_credentials ADD CONSTRAINT service_credentials_role_check CHECK(role IN
 ('intent_reader','intent_writer','ledger_reader','ledger_writer','payment_reader','payment_operator','payment_executor','event_consumer','fx_reader','fx_quoter','fx_poster','settlement_reader','settlement_operator','settlement_approver','settlement_recorder'));

CREATE TABLE settlement_plans(
 tenant_id uuid NOT NULL,id uuid NOT NULL,intent_id uuid NOT NULL,currency text NOT NULL,total_minor bigint NOT NULL CHECK(total_minor>0),
 collection_account_id uuid NOT NULL,document jsonb NOT NULL,
 idempotency_key text NOT NULL CHECK(idempotency_key~'^[A-Za-z0-9_.:-]{1,128}$'),request_hash bytea NOT NULL CHECK(octet_length(request_hash)=32),
 actor_id uuid NOT NULL,correlation_id uuid NOT NULL,request_id uuid NOT NULL,created_at timestamptz NOT NULL,created_xid xid8 NOT NULL DEFAULT pg_current_xact_id(),
 PRIMARY KEY(tenant_id,id),UNIQUE(tenant_id,intent_id),UNIQUE(tenant_id,id,currency),UNIQUE(tenant_id,idempotency_key),
 FOREIGN KEY(tenant_id,intent_id,currency,total_minor) REFERENCES payment_intents(tenant_id,id,currency,amount_minor),
 FOREIGN KEY(tenant_id,collection_account_id,currency) REFERENCES ledger_accounts(tenant_id,id,currency),
 FOREIGN KEY(tenant_id,actor_id) REFERENCES service_credentials(tenant_id,id),
 CHECK((document->>'id')::uuid IS NOT DISTINCT FROM id AND (document->>'intent_id')::uuid IS NOT DISTINCT FROM intent_id
 AND document#>>'{money,currency}' IS NOT DISTINCT FROM currency AND (document#>>'{money,amount_minor}')::bigint IS NOT DISTINCT FROM total_minor
 AND (document->>'collection_account_id')::uuid IS NOT DISTINCT FROM collection_account_id)
);
CREATE TABLE settlement_components(
 tenant_id uuid NOT NULL,plan_id uuid NOT NULL,id uuid NOT NULL,currency text NOT NULL,
 reference_id uuid NOT NULL,kind text NOT NULL CHECK(kind IN('supplier','operator_commission','processor_fee','platform_margin','refund_reserve')),
 partner_id uuid,payable_account_id uuid NOT NULL,due_at timestamptz,initial_budget bigint NOT NULL CHECK(initial_budget>=0),definition jsonb NOT NULL,
 PRIMARY KEY(tenant_id,plan_id,id),UNIQUE(tenant_id,plan_id,payable_account_id),
 UNIQUE(tenant_id,plan_id,id,currency),UNIQUE(tenant_id,plan_id,id,partner_id,currency),
 FOREIGN KEY(tenant_id,plan_id,currency) REFERENCES settlement_plans(tenant_id,id,currency),
 FOREIGN KEY(tenant_id,payable_account_id,currency) REFERENCES ledger_accounts(tenant_id,id,currency),
 CHECK((kind IN('supplier','operator_commission','processor_fee'))=(partner_id IS NOT NULL)),
 CHECK((partner_id IS NOT NULL)=(due_at IS NOT NULL)),
 CHECK((definition->>'id')::uuid IS NOT DISTINCT FROM id AND (definition->>'reference_id')::uuid IS NOT DISTINCT FROM reference_id
 AND definition->>'kind' IS NOT DISTINCT FROM kind AND (definition->>'partner_id')::uuid IS NOT DISTINCT FROM partner_id
 AND (definition->>'payable_account_id')::uuid IS NOT DISTINCT FROM payable_account_id AND (definition->>'due_at')::timestamptz IS NOT DISTINCT FROM due_at)
);
CREATE TABLE settlement_funding(
 tenant_id uuid NOT NULL,id uuid NOT NULL,plan_id uuid NOT NULL,capture_event_id uuid NOT NULL,currency text NOT NULL,amount_minor bigint NOT NULL CHECK(amount_minor>0),
 journal_id uuid NOT NULL,document jsonb NOT NULL,
 idempotency_key text NOT NULL CHECK(idempotency_key~'^[A-Za-z0-9_.:-]{1,128}$'),request_hash bytea NOT NULL CHECK(octet_length(request_hash)=32),
 actor_id uuid NOT NULL,correlation_id uuid NOT NULL,request_id uuid NOT NULL,created_at timestamptz NOT NULL,created_xid xid8 NOT NULL DEFAULT pg_current_xact_id(),
 PRIMARY KEY(tenant_id,id),UNIQUE(tenant_id,id,plan_id),UNIQUE(tenant_id,capture_event_id),UNIQUE(tenant_id,idempotency_key),UNIQUE(tenant_id,journal_id),
 FOREIGN KEY(tenant_id,plan_id,currency) REFERENCES settlement_plans(tenant_id,id,currency),
 FOREIGN KEY(tenant_id,capture_event_id) REFERENCES payment_lifecycle_events(tenant_id,id),
 FOREIGN KEY(tenant_id,journal_id,currency) REFERENCES ledger_journals(tenant_id,id,currency) DEFERRABLE INITIALLY DEFERRED,
 FOREIGN KEY(tenant_id,actor_id) REFERENCES service_credentials(tenant_id,id),
 CHECK((document->>'id')::uuid IS NOT DISTINCT FROM id AND (document->>'plan_id')::uuid IS NOT DISTINCT FROM plan_id
 AND (document->>'capture_event_id')::uuid IS NOT DISTINCT FROM capture_event_id AND (document->>'journal_id')::uuid IS NOT DISTINCT FROM journal_id
 AND document#>>'{money,currency}' IS NOT DISTINCT FROM currency AND (document#>>'{money,amount_minor}')::bigint IS NOT DISTINCT FROM amount_minor)
);
CREATE TABLE settlement_funding_lines(
 tenant_id uuid NOT NULL,funding_id uuid NOT NULL,plan_id uuid NOT NULL,component_id uuid NOT NULL,amount_minor bigint NOT NULL CHECK(amount_minor>0),
 PRIMARY KEY(tenant_id,funding_id,component_id),
 FOREIGN KEY(tenant_id,funding_id,plan_id) REFERENCES settlement_funding(tenant_id,id,plan_id),
 FOREIGN KEY(tenant_id,plan_id,component_id) REFERENCES settlement_components(tenant_id,plan_id,id)
);
CREATE INDEX settlement_funding_component ON settlement_funding_lines(tenant_id,plan_id,component_id);
CREATE TABLE settlement_adjustments(
 tenant_id uuid NOT NULL,id uuid NOT NULL,plan_id uuid NOT NULL,from_component_id uuid NOT NULL,to_component_id uuid NOT NULL,
 amount_minor bigint NOT NULL CHECK(amount_minor>0),moved_accrued bigint NOT NULL CHECK(moved_accrued>=0 AND moved_accrued<=amount_minor),
 evidence_ref text NOT NULL CHECK(evidence_ref~'^[A-Za-z0-9_.:-]{1,128}$'),journal_id uuid,document jsonb NOT NULL,
 idempotency_key text NOT NULL CHECK(idempotency_key~'^[A-Za-z0-9_.:-]{1,128}$'),request_hash bytea NOT NULL CHECK(octet_length(request_hash)=32),
 actor_id uuid NOT NULL,correlation_id uuid NOT NULL,request_id uuid NOT NULL,created_at timestamptz NOT NULL,
 PRIMARY KEY(tenant_id,id),UNIQUE(tenant_id,idempotency_key),UNIQUE(tenant_id,plan_id,evidence_ref),UNIQUE(tenant_id,journal_id),
 FOREIGN KEY(tenant_id,plan_id,from_component_id) REFERENCES settlement_components(tenant_id,plan_id,id),
 FOREIGN KEY(tenant_id,plan_id,to_component_id) REFERENCES settlement_components(tenant_id,plan_id,id),
 FOREIGN KEY(tenant_id,journal_id) REFERENCES ledger_journals(tenant_id,id) DEFERRABLE INITIALLY DEFERRED,
 FOREIGN KEY(tenant_id,actor_id) REFERENCES service_credentials(tenant_id,id),
 CHECK(from_component_id<>to_component_id AND (moved_accrued>0)=(journal_id IS NOT NULL)),
 CHECK((document->>'id')::uuid IS NOT DISTINCT FROM id AND (document->>'plan_id')::uuid IS NOT DISTINCT FROM plan_id
 AND (document#>>'{request,from_component_id}')::uuid IS NOT DISTINCT FROM from_component_id
 AND (document#>>'{request,to_component_id}')::uuid IS NOT DISTINCT FROM to_component_id
 AND (document#>>'{request,amount_minor}')::bigint IS NOT DISTINCT FROM amount_minor
 AND document#>>'{request,evidence_ref}' IS NOT DISTINCT FROM evidence_ref AND (document->>'moved_accrued_minor')::bigint IS NOT DISTINCT FROM moved_accrued
 AND (document->>'journal_id')::uuid IS NOT DISTINCT FROM journal_id)
);
CREATE INDEX settlement_adjustment_from ON settlement_adjustments(tenant_id,plan_id,from_component_id);
CREATE INDEX settlement_adjustment_to ON settlement_adjustments(tenant_id,plan_id,to_component_id);
CREATE TABLE settlement_releases(
 tenant_id uuid NOT NULL,id uuid NOT NULL,plan_id uuid NOT NULL,component_id uuid NOT NULL,revision bigint NOT NULL CHECK(revision>0),eligible boolean NOT NULL,
 evidence_ref text NOT NULL CHECK(evidence_ref~'^[A-Za-z0-9_.:-]{1,128}$'),document jsonb NOT NULL,
 idempotency_key text NOT NULL CHECK(idempotency_key~'^[A-Za-z0-9_.:-]{1,128}$'),request_hash bytea NOT NULL CHECK(octet_length(request_hash)=32),
 actor_id uuid NOT NULL,correlation_id uuid NOT NULL,request_id uuid NOT NULL,created_at timestamptz NOT NULL,
 PRIMARY KEY(tenant_id,id),UNIQUE(tenant_id,idempotency_key),UNIQUE(tenant_id,plan_id,component_id,revision),UNIQUE(tenant_id,plan_id,component_id,evidence_ref),
 FOREIGN KEY(tenant_id,plan_id,component_id) REFERENCES settlement_components(tenant_id,plan_id,id),
 FOREIGN KEY(tenant_id,actor_id) REFERENCES service_credentials(tenant_id,id),
 CHECK((document->>'id')::uuid IS NOT DISTINCT FROM id AND (document->>'plan_id')::uuid IS NOT DISTINCT FROM plan_id
 AND (document#>>'{request,component_id}')::uuid IS NOT DISTINCT FROM component_id AND (document#>>'{request,eligible}')::boolean IS NOT DISTINCT FROM eligible
 AND document#>>'{request,evidence_ref}' IS NOT DISTINCT FROM evidence_ref)
);
CREATE TABLE settlement_batches(
 tenant_id uuid NOT NULL,id uuid NOT NULL,partner_id uuid NOT NULL,currency text NOT NULL,total_minor bigint NOT NULL CHECK(total_minor>0),
 disbursement_account_id uuid NOT NULL,document jsonb NOT NULL,
 idempotency_key text NOT NULL CHECK(idempotency_key~'^[A-Za-z0-9_.:-]{1,128}$'),request_hash bytea NOT NULL CHECK(octet_length(request_hash)=32),
 actor_id uuid NOT NULL,correlation_id uuid NOT NULL,request_id uuid NOT NULL,created_at timestamptz NOT NULL,created_xid xid8 NOT NULL DEFAULT pg_current_xact_id(),
 PRIMARY KEY(tenant_id,id),UNIQUE(tenant_id,idempotency_key),UNIQUE(tenant_id,id,partner_id,currency),
 FOREIGN KEY(tenant_id,disbursement_account_id,currency) REFERENCES ledger_accounts(tenant_id,id,currency),
 FOREIGN KEY(tenant_id,actor_id) REFERENCES service_credentials(tenant_id,id),
 CHECK((document->>'id')::uuid IS NOT DISTINCT FROM id AND (document#>>'{request,partner_id}')::uuid IS NOT DISTINCT FROM partner_id
 AND document#>>'{request,currency}' IS NOT DISTINCT FROM currency AND document#>>'{money,currency}' IS NOT DISTINCT FROM currency
 AND (document#>>'{money,amount_minor}')::bigint IS NOT DISTINCT FROM total_minor AND (document#>>'{request,disbursement_account_id}')::uuid IS NOT DISTINCT FROM disbursement_account_id)
);
CREATE INDEX settlement_batch_partner ON settlement_batches(tenant_id,partner_id,currency,id);
CREATE TABLE settlement_batch_lines(
 tenant_id uuid NOT NULL,batch_id uuid NOT NULL,plan_id uuid NOT NULL,component_id uuid NOT NULL,partner_id uuid NOT NULL,currency text NOT NULL,amount_minor bigint NOT NULL CHECK(amount_minor>0),
 PRIMARY KEY(tenant_id,batch_id,plan_id,component_id),
 FOREIGN KEY(tenant_id,batch_id,partner_id,currency) REFERENCES settlement_batches(tenant_id,id,partner_id,currency),
 FOREIGN KEY(tenant_id,plan_id,component_id,partner_id,currency) REFERENCES settlement_components(tenant_id,plan_id,id,partner_id,currency)
);
CREATE INDEX settlement_batch_component ON settlement_batch_lines(tenant_id,plan_id,component_id);
CREATE TABLE settlement_batch_events(
 tenant_id uuid NOT NULL,id uuid NOT NULL,batch_id uuid NOT NULL,revision bigint NOT NULL CHECK(revision>0),
 status text NOT NULL CHECK(status IN('approved','unknown','settled','canceled')),
 evidence_ref text NOT NULL CHECK(evidence_ref~'^[A-Za-z0-9_.:-]{1,128}$'),
 evidence_source text CHECK(evidence_source~'^[A-Za-z0-9_.:-]{1,64}$'),occurred_at timestamptz,journal_id uuid,document jsonb NOT NULL,
 idempotency_key text NOT NULL CHECK(idempotency_key~'^[A-Za-z0-9_.:-]{1,128}$'),request_hash bytea NOT NULL CHECK(octet_length(request_hash)=32),
 actor_id uuid NOT NULL,correlation_id uuid NOT NULL,request_id uuid NOT NULL,created_at timestamptz NOT NULL,
 PRIMARY KEY(tenant_id,id),UNIQUE(tenant_id,idempotency_key),UNIQUE(tenant_id,batch_id,revision),UNIQUE(tenant_id,evidence_source,evidence_ref),UNIQUE(tenant_id,journal_id),
 FOREIGN KEY(tenant_id,batch_id) REFERENCES settlement_batches(tenant_id,id),
 FOREIGN KEY(tenant_id,journal_id) REFERENCES ledger_journals(tenant_id,id) DEFERRABLE INITIALLY DEFERRED,
 FOREIGN KEY(tenant_id,actor_id) REFERENCES service_credentials(tenant_id,id),
 CHECK((status='settled')=(journal_id IS NOT NULL) AND (status='settled')=(evidence_source IS NOT NULL) AND (status='settled')=(occurred_at IS NOT NULL)),
 CHECK((document->>'id')::uuid IS NOT DISTINCT FROM id AND (document->>'batch_id')::uuid IS NOT DISTINCT FROM batch_id
 AND (document->>'revision')::bigint IS NOT DISTINCT FROM revision AND document->>'status' IS NOT DISTINCT FROM status
 AND document#>>'{command,evidence_ref}' IS NOT DISTINCT FROM evidence_ref AND document#>>'{command,evidence_source}' IS NOT DISTINCT FROM evidence_source
 AND (document#>>'{command,occurred_at}')::timestamptz IS NOT DISTINCT FROM occurred_at AND (document->>'journal_id')::uuid IS NOT DISTINCT FROM journal_id)
);
-- Invoker-security views: RLS applies to every source relation.
CREATE VIEW settlement_batch_status WITH(security_invoker=true) AS
 SELECT b.tenant_id,b.id,coalesce(e.status,'prepared') AS status
 FROM settlement_batches b LEFT JOIN LATERAL(SELECT status FROM settlement_batch_events WHERE tenant_id=b.tenant_id AND batch_id=b.id ORDER BY revision DESC LIMIT 1)e ON true;
CREATE VIEW settlement_positions WITH(security_invoker=true) AS
 SELECT c.tenant_id,c.plan_id,c.id AS component_id,c.partner_id,c.currency,c.due_at,c.payable_account_id,
 c.initial_budget::numeric+coalesce(i.budget,0)-coalesce(o.budget,0) AS budget,
 coalesce(f.accrued,0)+coalesce(i.accrued,0)-coalesce(o.accrued,0) AS accrued,
 coalesce(b.reserved,0) AS reserved,coalesce(b.paid,0) AS paid,coalesce(r.eligible,false) AS eligible
 FROM settlement_components c
 LEFT JOIN LATERAL(SELECT sum(amount_minor) accrued FROM settlement_funding_lines WHERE tenant_id=c.tenant_id AND plan_id=c.plan_id AND component_id=c.id) f ON true
 LEFT JOIN LATERAL(SELECT sum(amount_minor) budget,sum(moved_accrued) accrued FROM settlement_adjustments WHERE tenant_id=c.tenant_id AND plan_id=c.plan_id AND to_component_id=c.id) i ON true
 LEFT JOIN LATERAL(SELECT sum(amount_minor) budget,sum(moved_accrued) accrued FROM settlement_adjustments WHERE tenant_id=c.tenant_id AND plan_id=c.plan_id AND from_component_id=c.id) o ON true
 LEFT JOIN LATERAL(SELECT sum(l.amount_minor) FILTER(WHERE s.status IN('prepared','approved','unknown')) reserved,
 sum(l.amount_minor) FILTER(WHERE s.status='settled') paid FROM settlement_batch_lines l JOIN settlement_batch_status s ON s.tenant_id=l.tenant_id AND s.id=l.batch_id
 WHERE l.tenant_id=c.tenant_id AND l.plan_id=c.plan_id AND l.component_id=c.id) b ON true
 LEFT JOIN LATERAL(SELECT eligible FROM settlement_releases WHERE tenant_id=c.tenant_id AND plan_id=c.plan_id AND component_id=c.id ORDER BY revision DESC LIMIT 1) r ON true;

CREATE FUNCTION settlement_lock(t uuid) RETURNS void LANGUAGE sql SET search_path=pg_catalog AS $$
 SELECT pg_advisory_xact_lock(hashtextextended(t::text,31012))
$$;
CREATE FUNCTION settlement_guard_header() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
DECLARE role_name text; p settlement_plans%ROWTYPE; e payment_lifecycle_events%ROWTYPE;
 pos settlement_positions%ROWTYPE; prior settlement_batch_events%ROWTYPE; b settlement_batches%ROWTYPE;
 latest_rev bigint; approved_at timestamptz; expected_status text;
BEGIN
 PERFORM settlement_lock(NEW.tenant_id);
 SELECT role INTO STRICT role_name FROM service_credentials WHERE tenant_id=NEW.tenant_id AND id=NEW.actor_id;
 IF NEW.created_at>clock_timestamp() OR (NEW.document#>>'{audit,actor_id}')::uuid IS DISTINCT FROM NEW.actor_id OR
 (NEW.document#>>'{audit,correlation_id}')::uuid IS DISTINCT FROM NEW.correlation_id OR (NEW.document#>>'{audit,request_id}')::uuid IS DISTINCT FROM NEW.request_id
 OR (NEW.document#>>'{audit,created_at}')::timestamptz IS DISTINCT FROM NEW.created_at
 THEN RAISE EXCEPTION 'invalid settlement audit stamp' USING ERRCODE='23514'; END IF;
 IF TG_TABLE_NAME='settlement_plans' THEN
  IF role_name<>'settlement_operator' THEN RAISE EXCEPTION 'settlement plan role' USING ERRCODE='23514'; END IF;
  PERFORM pg_advisory_xact_lock(hashtextextended(NEW.tenant_id::text||':'||NEW.intent_id::text,31003));
  IF EXISTS(SELECT 1 FROM payment_lifecycle_events WHERE tenant_id=NEW.tenant_id AND intent_id=NEW.intent_id AND captured>0)
   OR NOT EXISTS(SELECT 1 FROM payment_intents WHERE tenant_id=NEW.tenant_id AND id=NEW.intent_id AND booking_id=(NEW.document->>'booking_id')::uuid)
   OR NOT EXISTS(SELECT 1 FROM ledger_accounts WHERE tenant_id=NEW.tenant_id AND id=NEW.collection_account_id AND class='asset')
  THEN RAISE EXCEPTION 'settlement plan must precede capture and use correct accounts' USING ERRCODE='23514'; END IF;
 ELSIF TG_TABLE_NAME='settlement_funding' THEN
  IF role_name<>'settlement_operator' THEN RAISE EXCEPTION 'funding role' USING ERRCODE='23514'; END IF;
  SELECT * INTO STRICT p FROM settlement_plans WHERE tenant_id=NEW.tenant_id AND id=NEW.plan_id;
  SELECT * INTO STRICT e FROM payment_lifecycle_events WHERE tenant_id=NEW.tenant_id AND id=NEW.capture_event_id;
  IF e.intent_id<>p.intent_id OR e.currency<>NEW.currency OR e.event_type<>'provider_evidence'
   OR e.snapshot#>>'{last_operation,kind}'<>'capture' OR e.snapshot#>>'{last_operation,phase}'<>'succeeded'
   OR (e.snapshot#>>'{last_operation,money,amount_minor}')::bigint<>NEW.amount_minor
   OR NOT EXISTS(SELECT 1 FROM provider_intent_bindings bb JOIN reconciliation_jobs j ON j.tenant_id=bb.tenant_id AND j.intent_id=bb.intent_id AND j.route_id=bb.route_id
    WHERE bb.tenant_id=e.tenant_id AND bb.intent_id=e.intent_id AND bb.route_id::text=e.provider_route AND j.operation_id=e.operation_id)
   OR EXISTS(SELECT 1 FROM payment_lifecycle_events a WHERE a.tenant_id=e.tenant_id AND a.intent_id=e.intent_id AND a.sequence<e.sequence AND a.event_type='provider_evidence'
      AND a.snapshot#>>'{last_operation,kind}'='capture' AND a.snapshot#>>'{last_operation,phase}'='succeeded'
      AND NOT EXISTS(SELECT 1 FROM settlement_funding f WHERE f.tenant_id=a.tenant_id AND f.capture_event_id=a.id))
  THEN RAISE EXCEPTION 'unverified, mismatched or out-of-order capture' USING ERRCODE='23514'; END IF;
 ELSIF TG_TABLE_NAME='settlement_adjustments' THEN
  IF role_name<>'settlement_operator' THEN RAISE EXCEPTION 'adjustment role' USING ERRCODE='23514'; END IF;
  SELECT * INTO STRICT pos FROM settlement_positions WHERE tenant_id=NEW.tenant_id AND plan_id=NEW.plan_id AND component_id=NEW.from_component_id;
  IF NEW.amount_minor>pos.budget OR NEW.moved_accrued<>greatest(0,NEW.amount_minor-(pos.budget-pos.accrued)) OR NEW.moved_accrued>pos.accrued-pos.reserved-pos.paid
  THEN RAISE EXCEPTION 'invalid or encumbered adjustment' USING ERRCODE='23514'; END IF;
 ELSIF TG_TABLE_NAME='settlement_releases' THEN
  IF role_name<>'settlement_approver' OR NOT EXISTS(SELECT 1 FROM settlement_components WHERE tenant_id=NEW.tenant_id AND plan_id=NEW.plan_id AND id=NEW.component_id AND partner_id IS NOT NULL)
  THEN RAISE EXCEPTION 'release role or internal component' USING ERRCODE='23514'; END IF;
  SELECT coalesce(max(revision),0) INTO latest_rev FROM settlement_releases WHERE tenant_id=NEW.tenant_id AND plan_id=NEW.plan_id AND component_id=NEW.component_id;
  IF NEW.revision<>latest_rev+1 THEN RAISE EXCEPTION 'release revision' USING ERRCODE='23514'; END IF;
 ELSIF TG_TABLE_NAME='settlement_batches' THEN
  IF role_name<>'settlement_operator' OR NOT EXISTS(SELECT 1 FROM ledger_accounts WHERE tenant_id=NEW.tenant_id AND id=NEW.disbursement_account_id AND class='asset')
  THEN RAISE EXCEPTION 'batch role or account' USING ERRCODE='23514'; END IF;
 ELSIF TG_TABLE_NAME='settlement_batch_events' THEN
  SELECT * INTO STRICT b FROM settlement_batches WHERE tenant_id=NEW.tenant_id AND id=NEW.batch_id;
  SELECT * INTO prior FROM settlement_batch_events WHERE tenant_id=NEW.tenant_id AND batch_id=NEW.batch_id ORDER BY revision DESC LIMIT 1;
  expected_status:=coalesce(prior.status,'prepared');
  IF NEW.revision<>coalesce(prior.revision,0)+1 OR NEW.created_at<coalesce(prior.created_at,b.created_at)
  THEN RAISE EXCEPTION 'batch revision/time' USING ERRCODE='23514'; END IF;
  IF NEW.status='approved' THEN
   IF expected_status<>'prepared' OR role_name<>'settlement_approver' OR NEW.actor_id=b.actor_id OR NEW.document#>>'{command,kind}'<>'approve'
    OR EXISTS(SELECT 1 FROM settlement_batch_lines l JOIN settlement_positions x ON x.tenant_id=l.tenant_id AND x.plan_id=l.plan_id AND x.component_id=l.component_id WHERE l.tenant_id=NEW.tenant_id AND l.batch_id=NEW.batch_id AND (NOT x.eligible OR x.due_at>clock_timestamp()))
   THEN RAISE EXCEPTION 'batch approval not permitted' USING ERRCODE='23514'; END IF;
  ELSIF NEW.status='unknown' THEN
   IF expected_status<>'approved' OR role_name<>'settlement_recorder' OR NEW.document#>>'{command,kind}'<>'mark_unknown' THEN RAISE EXCEPTION 'batch unknown not permitted' USING ERRCODE='23514'; END IF;
  ELSIF NEW.status='canceled' THEN
   IF expected_status NOT IN('prepared','approved','unknown') OR role_name<>'settlement_approver' OR NEW.document#>>'{command,kind}'<>'cancel_unexecuted'
   THEN RAISE EXCEPTION 'batch cancellation not permitted' USING ERRCODE='23514'; END IF;
  ELSIF NEW.status='settled' THEN
   SELECT created_at INTO STRICT approved_at FROM settlement_batch_events WHERE tenant_id=NEW.tenant_id AND batch_id=NEW.batch_id AND status='approved';
   IF expected_status NOT IN('approved','unknown') OR role_name<>'settlement_recorder' OR NEW.document#>>'{command,kind}'<>'confirm'
   OR NEW.occurred_at<approved_at OR NEW.occurred_at>NEW.created_at OR NEW.document#>>'{command,actual,currency}' IS DISTINCT FROM b.currency OR (NEW.document#>>'{command,actual,amount_minor}')::bigint IS DISTINCT FROM b.total_minor
   THEN RAISE EXCEPTION 'invalid settlement evidence or state' USING ERRCODE='23514'; END IF;
  END IF;
 END IF;
 RETURN NEW;
END $$;

CREATE FUNCTION settlement_guard_child() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
BEGIN
 PERFORM settlement_lock(NEW.tenant_id);
 IF TG_TABLE_NAME='settlement_components' THEN
  IF NOT EXISTS(SELECT 1 FROM settlement_plans WHERE tenant_id=NEW.tenant_id AND id=NEW.plan_id AND created_xid=pg_current_xact_id() AND collection_account_id<>NEW.payable_account_id)
   OR NOT EXISTS(SELECT 1 FROM ledger_accounts WHERE tenant_id=NEW.tenant_id AND id=NEW.payable_account_id AND class='liability' AND counterparty_id IS NOT DISTINCT FROM NEW.partner_id)
  THEN RAISE EXCEPTION 'component account or closed plan' USING ERRCODE='23514'; END IF;
 ELSIF TG_TABLE_NAME='settlement_funding_lines' THEN
  IF NOT EXISTS(SELECT 1 FROM settlement_funding WHERE tenant_id=NEW.tenant_id AND id=NEW.funding_id AND created_xid=pg_current_xact_id())
  THEN RAISE EXCEPTION 'closed funding' USING ERRCODE='23514'; END IF;
 ELSE
  IF NOT EXISTS(SELECT 1 FROM settlement_batches WHERE tenant_id=NEW.tenant_id AND id=NEW.batch_id AND created_xid=pg_current_xact_id())
  THEN RAISE EXCEPTION 'closed batch' USING ERRCODE='23514'; END IF;
 END IF;RETURN NEW;
END $$;
CREATE FUNCTION settlement_assert_positions(t uuid,p uuid) RETURNS void LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
BEGIN
 IF EXISTS(SELECT 1 FROM settlement_positions WHERE tenant_id=t AND plan_id=p AND (budget<0 OR accrued<0 OR accrued>budget OR paid<0 OR reserved<0 OR reserved+paid>accrued))
 OR NOT EXISTS(SELECT 1 FROM settlement_plans s WHERE s.tenant_id=t AND s.id=p AND
   s.total_minor=(SELECT sum(budget) FROM settlement_positions WHERE tenant_id=t AND plan_id=p)
   AND coalesce((SELECT sum(amount_minor) FROM settlement_funding WHERE tenant_id=t AND plan_id=p),0)=(SELECT sum(accrued) FROM settlement_positions WHERE tenant_id=t AND plan_id=p))
 THEN RAISE EXCEPTION 'settlement position invariant' USING ERRCODE='23514'; END IF;
END $$;
CREATE FUNCTION settlement_check_journal(t uuid,j uuid,ref uuid,ccy text,actor uuid,corr uuid,req uuid,expected jsonb) RETURNS void LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
BEGIN
 IF NOT EXISTS(SELECT 1 FROM ledger_journals WHERE tenant_id=t AND id=j AND currency=ccy AND source_system='kepler.settlement.v1' AND source_event_id=ref::text AND reference_id=ref AND reversal_of IS NULL AND created_xid=pg_current_xact_id() AND actor_id=actor AND correlation_id=corr AND request_id=req)
 OR expected IS DISTINCT FROM(SELECT jsonb_agg(jsonb_build_object('account_id',account_id,'side',side,'amount_minor',amount_minor::text) ORDER BY account_id) FROM ledger_lines WHERE tenant_id=t AND journal_id=j)
 THEN RAISE EXCEPTION 'missing or mismatched settlement journal' USING ERRCODE='23514'; END IF;
END $$;
CREATE FUNCTION settlement_guard_commit() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
DECLARE p settlement_plans%ROWTYPE;b settlement_batches%ROWTYPE;expected jsonb; plan uuid; n bigint; tot numeric;
BEGIN
 IF TG_TABLE_NAME='settlement_plans' THEN
  SELECT count(*),sum(initial_budget),jsonb_agg(jsonb_build_object('definition',definition,'initial_budget_minor',initial_budget::text) ORDER BY id)
   INTO n,tot,expected FROM settlement_components WHERE tenant_id=NEW.tenant_id AND plan_id=NEW.id;
  IF n NOT BETWEEN 2 AND 32 OR tot<>NEW.total_minor OR expected IS DISTINCT FROM NEW.document->'components'
  OR EXISTS(SELECT 1 FROM settlement_components c WHERE c.tenant_id=NEW.tenant_id AND c.plan_id=NEW.id AND
      CASE c.definition#>>'{rule,kind}'
      WHEN 'fixed' THEN c.initial_budget IS DISTINCT FROM (c.definition#>>'{rule,amount_minor}')::bigint
      WHEN 'percentage' THEN (c.definition#>>'{rule,bps}')::integer NOT BETWEEN 0 AND 10000
        OR c.initial_budget::numeric IS DISTINCT FROM div(NEW.total_minor::numeric*(c.definition#>>'{rule,bps}')::integer,10000)
      WHEN 'remainder' THEN c.partner_id IS NOT NULL
      ELSE true END)
  OR (SELECT count(*) FROM settlement_components c WHERE c.tenant_id=NEW.tenant_id AND c.plan_id=NEW.id AND c.definition#>>'{rule,kind}'='remainder')>1
  THEN RAISE EXCEPTION 'invalid settlement split' USING ERRCODE='23514'; END IF;
  PERFORM settlement_assert_positions(NEW.tenant_id,NEW.id);
 ELSIF TG_TABLE_NAME='settlement_funding' THEN
  SELECT * INTO STRICT p FROM settlement_plans WHERE tenant_id=NEW.tenant_id AND id=NEW.plan_id;
  SELECT count(*),sum(amount_minor),jsonb_agg(jsonb_build_object('component_id',component_id,'amount_minor',amount_minor::text) ORDER BY component_id)
   INTO n,tot,expected FROM settlement_funding_lines WHERE tenant_id=NEW.tenant_id AND funding_id=NEW.id;
  IF n NOT BETWEEN 1 AND 32 OR tot<>NEW.amount_minor OR expected IS DISTINCT FROM NEW.document->'shares'
  THEN RAISE EXCEPTION 'invalid funding split' USING ERRCODE='23514'; END IF;
  PERFORM settlement_assert_positions(NEW.tenant_id,NEW.plan_id);
  SELECT jsonb_agg(jsonb_build_object('account_id',a,'side',s,'amount_minor',m::text) ORDER BY a) INTO expected FROM (
   SELECT p.collection_account_id a,'debit' s,NEW.amount_minor m UNION ALL
   SELECT c.payable_account_id,'credit',l.amount_minor FROM settlement_funding_lines l JOIN settlement_components c ON c.tenant_id=l.tenant_id AND c.plan_id=l.plan_id AND c.id=l.component_id WHERE l.tenant_id=NEW.tenant_id AND l.funding_id=NEW.id) z;
  PERFORM settlement_check_journal(NEW.tenant_id,NEW.journal_id,NEW.id,NEW.currency,NEW.actor_id,NEW.correlation_id,NEW.request_id,expected);
 ELSIF TG_TABLE_NAME='settlement_adjustments' THEN
  PERFORM settlement_assert_positions(NEW.tenant_id,NEW.plan_id);
  IF NEW.journal_id IS NOT NULL THEN
   SELECT * INTO STRICT p FROM settlement_plans WHERE tenant_id=NEW.tenant_id AND id=NEW.plan_id;
   SELECT jsonb_agg(jsonb_build_object('account_id',payable_account_id,'side',CASE WHEN id=NEW.from_component_id THEN 'debit' ELSE 'credit' END,'amount_minor',NEW.moved_accrued::text) ORDER BY payable_account_id) INTO expected
    FROM settlement_components WHERE tenant_id=NEW.tenant_id AND plan_id=NEW.plan_id AND id IN(NEW.from_component_id,NEW.to_component_id);
   PERFORM settlement_check_journal(NEW.tenant_id,NEW.journal_id,NEW.id,p.currency,NEW.actor_id,NEW.correlation_id,NEW.request_id,expected);
  END IF;
 ELSIF TG_TABLE_NAME='settlement_batches' THEN
  SELECT count(*),sum(amount_minor),jsonb_agg(jsonb_build_object('plan_id',plan_id,'component_id',component_id,'amount_minor',amount_minor::text) ORDER BY plan_id,component_id)
   INTO n,tot,expected FROM settlement_batch_lines WHERE tenant_id=NEW.tenant_id AND batch_id=NEW.id;
  IF n NOT BETWEEN 1 AND 32 OR tot<>NEW.total_minor OR expected IS DISTINCT FROM NEW.document#>'{request,lines}'
  OR EXISTS(SELECT 1 FROM settlement_batch_lines l JOIN settlement_positions x ON x.tenant_id=l.tenant_id AND x.plan_id=l.plan_id AND x.component_id=l.component_id WHERE l.tenant_id=NEW.tenant_id AND l.batch_id=NEW.id AND (NOT x.eligible OR x.due_at>NEW.created_at))
  THEN RAISE EXCEPTION 'invalid settlement batch or unreleased component' USING ERRCODE='23514'; END IF;
  FOR plan IN SELECT DISTINCT plan_id FROM settlement_batch_lines WHERE tenant_id=NEW.tenant_id AND batch_id=NEW.id LOOP PERFORM settlement_assert_positions(NEW.tenant_id,plan); END LOOP;
 ELSIF TG_TABLE_NAME='settlement_batch_events' THEN
  FOR plan IN SELECT DISTINCT plan_id FROM settlement_batch_lines WHERE tenant_id=NEW.tenant_id AND batch_id=NEW.batch_id LOOP PERFORM settlement_assert_positions(NEW.tenant_id,plan); END LOOP;
  IF NEW.status='settled' THEN
   SELECT * INTO STRICT b FROM settlement_batches WHERE tenant_id=NEW.tenant_id AND id=NEW.batch_id;
   SELECT jsonb_agg(jsonb_build_object('account_id',a,'side',s,'amount_minor',m::text) ORDER BY a) INTO expected FROM (
     SELECT b.disbursement_account_id a,'credit' s,b.total_minor::numeric m UNION ALL
     SELECT c.payable_account_id,'debit',sum(l.amount_minor) FROM settlement_batch_lines l JOIN settlement_components c ON c.tenant_id=l.tenant_id AND c.plan_id=l.plan_id AND c.id=l.component_id
     WHERE l.tenant_id=NEW.tenant_id AND l.batch_id=NEW.batch_id GROUP BY c.payable_account_id) z;
   PERFORM settlement_check_journal(NEW.tenant_id,NEW.journal_id,NEW.id,b.currency,NEW.actor_id,NEW.correlation_id,NEW.request_id,expected);
  END IF;
 END IF;RETURN NULL;
END $$;
CREATE FUNCTION settlement_guard_ledger() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
BEGIN
 IF NEW.reversal_of IS NOT NULL AND (EXISTS(SELECT 1 FROM settlement_funding WHERE tenant_id=NEW.tenant_id AND journal_id=NEW.reversal_of)
 OR EXISTS(SELECT 1 FROM settlement_adjustments WHERE tenant_id=NEW.tenant_id AND journal_id=NEW.reversal_of)
 OR EXISTS(SELECT 1 FROM settlement_batch_events WHERE tenant_id=NEW.tenant_id AND journal_id=NEW.reversal_of)) THEN
 RAISE EXCEPTION 'settlement journal correction requires settlement engine' USING ERRCODE='23514'; END IF;
 IF NEW.source_system='kepler.settlement.v1' AND NOT (EXISTS(SELECT 1 FROM settlement_funding WHERE tenant_id=NEW.tenant_id AND journal_id=NEW.id)
 OR EXISTS(SELECT 1 FROM settlement_adjustments WHERE tenant_id=NEW.tenant_id AND journal_id=NEW.id)
 OR EXISTS(SELECT 1 FROM settlement_batch_events WHERE tenant_id=NEW.tenant_id AND journal_id=NEW.id)) THEN
 RAISE EXCEPTION 'unlinked settlement journal' USING ERRCODE='23514'; END IF;
 RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER settlement_ledger_guard AFTER INSERT ON ledger_journals DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION settlement_guard_ledger();
DO $$ DECLARE t text; BEGIN
 FOREACH t IN ARRAY ARRAY['settlement_plans','settlement_components','settlement_funding','settlement_funding_lines','settlement_adjustments','settlement_releases','settlement_batches','settlement_batch_lines','settlement_batch_events'] LOOP
  EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY',t);
  EXECUTE format('CREATE POLICY tenant_isolation ON %I USING (tenant_id=NULLIF(current_setting(''kepler.tenant_id'',true),'''')::uuid) WITH CHECK (tenant_id=NULLIF(current_setting(''kepler.tenant_id'',true),'''')::uuid)',t);
  EXECUTE format('CREATE TRIGGER settlement_no_mutation BEFORE UPDATE OR DELETE ON %I FOR EACH ROW EXECUTE FUNCTION ledger_immutable()',t);
  EXECUTE format('CREATE TRIGGER settlement_no_truncate BEFORE TRUNCATE ON %I FOR EACH STATEMENT EXECUTE FUNCTION ledger_immutable()',t);
 END LOOP;
 FOREACH t IN ARRAY ARRAY['settlement_plans','settlement_funding','settlement_adjustments','settlement_releases','settlement_batches','settlement_batch_events'] LOOP
  EXECUTE format('CREATE TRIGGER settlement_header_guard BEFORE INSERT ON %I FOR EACH ROW EXECUTE FUNCTION settlement_guard_header()',t);
 END LOOP;
 FOREACH t IN ARRAY ARRAY['settlement_plans','settlement_funding','settlement_batches'] LOOP
  EXECUTE format('CREATE TRIGGER settlement_xid_stamp BEFORE INSERT ON %I FOR EACH ROW EXECUTE FUNCTION ledger_stamp_journal()',t);
 END LOOP;
 FOREACH t IN ARRAY ARRAY['settlement_components','settlement_funding_lines','settlement_batch_lines'] LOOP
  EXECUTE format('CREATE TRIGGER settlement_child_guard BEFORE INSERT ON %I FOR EACH ROW EXECUTE FUNCTION settlement_guard_child()',t);
 END LOOP;
 FOREACH t IN ARRAY ARRAY['settlement_plans','settlement_funding','settlement_adjustments','settlement_batches','settlement_batch_events'] LOOP
  EXECUTE format('CREATE CONSTRAINT TRIGGER settlement_commit_guard AFTER INSERT ON %I DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION settlement_guard_commit()',t);
 END LOOP;
END $$;
REVOKE ALL ON settlement_plans,settlement_components,settlement_funding,settlement_funding_lines,settlement_adjustments,settlement_releases,settlement_batches,settlement_batch_lines,settlement_batch_events,settlement_positions,settlement_batch_status FROM PUBLIC;

-- Settlement records map back to one or more existing intents; same delivery
-- contract and tenant fencing, no new broker. Event ID for dedupe is outbox.id.
ALTER TABLE outbox_events DROP CONSTRAINT outbox_events_event_type_check;
ALTER TABLE outbox_events ADD COLUMN settlement_record_id uuid;
ALTER TABLE outbox_events ADD CONSTRAINT outbox_events_event_type_check CHECK(event_type IN('payment_intent.draft_created.v1','payment.lifecycle.changed.v1','settlement.changed.v1'));
ALTER TABLE outbox_events ADD CONSTRAINT outbox_settlement_presence CHECK((event_type='settlement.changed.v1')=(settlement_record_id IS NOT NULL));
DROP INDEX outbox_draft_once;
CREATE UNIQUE INDEX outbox_draft_once ON outbox_events(tenant_id,event_type,resource_id) WHERE lifecycle_event_id IS NULL AND settlement_record_id IS NULL;
CREATE UNIQUE INDEX outbox_settlement_once ON outbox_events(tenant_id,resource_id,settlement_record_id) WHERE settlement_record_id IS NOT NULL;
CREATE FUNCTION settlement_notify() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
DECLARE plan_ref uuid; batch_ref uuid; intent_ref uuid; kind text;
BEGIN
 CASE TG_TABLE_NAME
 WHEN 'settlement_plans' THEN plan_ref:=NEW.id;kind:='plan_created';
 WHEN 'settlement_funding' THEN plan_ref:=NEW.plan_id;kind:='capture_allocated';
 WHEN 'settlement_adjustments' THEN plan_ref:=NEW.plan_id;kind:='obligation_adjusted';
 WHEN 'settlement_releases' THEN plan_ref:=NEW.plan_id;kind:='eligibility_changed';
 WHEN 'settlement_batches' THEN batch_ref:=NEW.id;kind:='batch_prepared';
 WHEN 'settlement_batch_events' THEN batch_ref:=NEW.batch_id;kind:='batch_'||NEW.status;
 END CASE;
 FOR intent_ref IN
  SELECT s.intent_id FROM settlement_plans s WHERE s.tenant_id=NEW.tenant_id AND s.id=plan_ref
  UNION
  SELECT s.intent_id FROM settlement_batch_lines l JOIN settlement_plans s ON s.tenant_id=l.tenant_id AND s.id=l.plan_id WHERE l.tenant_id=NEW.tenant_id AND l.batch_id=batch_ref
 LOOP
  INSERT INTO outbox_events(tenant_id,id,correlation_id,event_type,resource_id,payload,settlement_record_id)
  VALUES(NEW.tenant_id,gen_random_uuid(),NEW.correlation_id,'settlement.changed.v1',intent_ref,
    jsonb_build_object('kind',kind,'record_id',NEW.id,'intent_id',intent_ref,'plan_id',plan_ref,'batch_id',batch_ref),NEW.id);
 END LOOP;
 RETURN NULL;
END $$;
DO $$ DECLARE t text; BEGIN
 FOREACH t IN ARRAY ARRAY['settlement_plans','settlement_funding','settlement_adjustments','settlement_releases','settlement_batches','settlement_batch_events'] LOOP
  EXECUTE format('CREATE CONSTRAINT TRIGGER settlement_notify_commit AFTER INSERT ON %I DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION settlement_notify()',t);
 END LOOP;
END $$;

SET LOCAL search_path TO DEFAULT;
