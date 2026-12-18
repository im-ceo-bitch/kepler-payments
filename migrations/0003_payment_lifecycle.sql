-- Append-only lifecycle journal. Existing intent rows remain immutable descriptors.
SET LOCAL search_path = kepler_payments, pg_catalog;
ALTER TABLE service_credentials DROP CONSTRAINT service_credentials_role_check;
ALTER TABLE service_credentials ADD CONSTRAINT service_credentials_role_check CHECK (role IN ('intent_reader','intent_writer','ledger_reader','ledger_writer','payment_reader','payment_operator','payment_executor'));
ALTER TABLE payment_intents ADD CONSTRAINT payment_intents_money_identity UNIQUE (tenant_id,id,currency,amount_minor);
CREATE TABLE payment_lifecycle_events (
    tenant_id uuid NOT NULL,
    id uuid NOT NULL,
    intent_id uuid NOT NULL,
    sequence bigint NOT NULL CHECK (sequence > 0),
    operation_id uuid NOT NULL,
    event_type text NOT NULL CHECK (event_type IN ('command','dispatch_claimed','outcome_unknown','provider_evidence')),
    idempotency_key text CHECK (length(idempotency_key) BETWEEN 1 AND 128 AND idempotency_key ~ '^[A-Za-z0-9_.:-]+$'),
    request_hash bytea CHECK (octet_length(request_hash)=32),
    provider_route text CHECK (length(provider_route) BETWEEN 1 AND 128 AND provider_route ~ '^[A-Za-z0-9_.:-]+$'),
    evidence_id text CHECK (length(evidence_id) BETWEEN 1 AND 128 AND evidence_id ~ '^[A-Za-z0-9_.:-]+$'),
    actor_id uuid NOT NULL,
    correlation_id uuid NOT NULL,
    request_id uuid NOT NULL,
    snapshot jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    currency text GENERATED ALWAYS AS (snapshot #>> '{money,currency}') STORED NOT NULL,
    intent_amount bigint GENERATED ALWAYS AS ((snapshot #>> '{money,amount_minor}')::bigint) STORED NOT NULL,
    authorized bigint GENERATED ALWAYS AS ((snapshot->>'authorized_minor')::bigint) STORED NOT NULL,
    captured bigint GENERATED ALWAYS AS ((snapshot->>'captured_minor')::bigint) STORED NOT NULL,
    released bigint GENERATED ALWAYS AS ((snapshot->>'released_minor')::bigint) STORED NOT NULL,
    status text GENERATED ALWAYS AS (snapshot->>'status') STORED NOT NULL,
    PRIMARY KEY (tenant_id,id),
    UNIQUE (tenant_id,intent_id,id),
    UNIQUE (tenant_id,intent_id,sequence),
    UNIQUE (tenant_id,intent_id,idempotency_key),
    UNIQUE (tenant_id,provider_route,evidence_id),
    FOREIGN KEY (tenant_id,intent_id,currency,intent_amount) REFERENCES payment_intents(tenant_id,id,currency,amount_minor),
    FOREIGN KEY (tenant_id,actor_id) REFERENCES service_credentials(tenant_id,id),
    CHECK (authorized IN (0,intent_amount) AND captured>=0 AND released>=0 AND captured::numeric+released::numeric<=authorized),
    CHECK (status IN ('draft','awaiting_authorization','requires_action','authorized','partially_captured','captured','declined','expired','canceled','partially_captured_closed','capture_pending','cancel_pending','unknown')),
    CHECK (status <> 'captured' OR captured=intent_amount),
    CHECK (status NOT IN ('awaiting_authorization','requires_action','declined','expired') OR authorized=0),
    CHECK (status <> 'authorized' OR (authorized=intent_amount AND captured=0 AND released=0)),
    CHECK (status <> 'partially_captured' OR (captured>0 AND captured<authorized AND released=0)),
    CHECK (status <> 'canceled' OR (captured=0 AND released=authorized)),
    CHECK ((snapshot #>> '{last_operation,provider_route}') IS NOT DISTINCT FROM provider_route),
    CHECK (((snapshot #>> '{last_operation,money,currency}')=currency) IS TRUE),
    CHECK (((snapshot #>> '{last_operation,kind}') IN ('authorize','capture','cancel')) IS TRUE),
    CHECK (((snapshot #>> '{last_operation,phase}') IN ('queued','in_flight','requires_action','unknown','succeeded','failed')) IS TRUE),
    CHECK (((snapshot #>> '{last_operation,money,amount_minor}')::bigint BETWEEN 0 AND intent_amount) IS TRUE),
    CHECK ((authorized=0)=(snapshot->>'authorization_provider_id' IS NULL)),
    CHECK ((event_type <> 'dispatch_claimed') OR (snapshot #>> '{last_operation,phase}')='in_flight'),
    CHECK ((event_type <> 'outcome_unknown') OR (snapshot #>> '{last_operation,phase}')='unknown'),
    CHECK ((event_type <> 'provider_evidence') OR (snapshot #>> '{last_operation,phase}') IN ('requires_action','succeeded','failed')),
    CHECK ((event_type <> 'command') OR (snapshot #>> '{last_operation,phase}')='queued' OR ((snapshot #>> '{last_operation,phase}')='succeeded' AND (snapshot #>> '{last_operation,kind}')='cancel' AND status='canceled' AND authorized=0)),
    CHECK (status <> 'partially_captured_closed' OR (captured>0 AND released>0 AND captured::numeric+released::numeric=authorized)),
    CHECK ((snapshot->>'intent_id')::uuid IS NOT DISTINCT FROM intent_id),
    CHECK ((snapshot->>'revision')::bigint IS NOT DISTINCT FROM sequence),
    CHECK ((snapshot #>> '{last_operation,id}')::uuid IS NOT DISTINCT FROM operation_id),
    CHECK ((event_type='command')=(idempotency_key IS NOT NULL)),
    CHECK ((event_type='provider_evidence')=(evidence_id IS NOT NULL)),
    CHECK (evidence_id IS NULL OR provider_route IS NOT NULL),
    CHECK ((event_type IN ('command','provider_evidence'))=(request_hash IS NOT NULL))
);
-- Enforce a contiguous, monotone append even if an application path misses its lock.
CREATE FUNCTION enforce_lifecycle_append() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog,kepler_payments AS $$
DECLARE prior_row payment_lifecycle_events%ROWTYPE;
    old_phase text;
    new_phase text := NEW.snapshot #>> '{last_operation,phase}';
    new_kind text := NEW.snapshot #>> '{last_operation,kind}';
    op_amount bigint := (NEW.snapshot #>> '{last_operation,money,amount_minor}')::bigint;
    da bigint;
    dc bigint;
    dr bigint;
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended(NEW.tenant_id::text || ':' || NEW.intent_id::text,31003));
    SELECT * INTO prior_row FROM payment_lifecycle_events WHERE tenant_id=NEW.tenant_id AND intent_id=NEW.intent_id ORDER BY sequence DESC LIMIT 1;
    -- Generated columns are not available in a BEFORE INSERT trigger; inspect snapshot.
    IF NEW.sequence <> coalesce(prior_row.sequence,0)+1 OR
       (NEW.snapshot->>'authorized_minor')::bigint < coalesce(prior_row.authorized,0) OR
       (NEW.snapshot->>'captured_minor')::bigint < coalesce(prior_row.captured,0) OR
       (NEW.snapshot->>'released_minor')::bigint < coalesce(prior_row.released,0) THEN
        RAISE EXCEPTION 'lifecycle sequence or money invariant violated' USING ERRCODE='23514';
    END IF;
    IF NEW.event_type <> 'command' AND (prior_row.operation_id IS DISTINCT FROM NEW.operation_id OR prior_row.id IS NULL) THEN
        RAISE EXCEPTION 'lifecycle operation mismatch' USING ERRCODE='23514';
    END IF;
    old_phase := prior_row.snapshot #>> '{last_operation,phase}';
    IF (NEW.event_type='command' AND old_phase IN ('queued','in_flight','requires_action','unknown')) OR
       (NEW.event_type='dispatch_claimed' AND old_phase IS DISTINCT FROM 'queued') OR
       (NEW.event_type='outcome_unknown' AND old_phase NOT IN ('in_flight','requires_action')) OR
       (NEW.event_type='provider_evidence' AND old_phase NOT IN ('in_flight','requires_action','unknown')) THEN
        RAISE EXCEPTION 'lifecycle phase transition rejected' USING ERRCODE='23514';
    END IF;
    IF NEW.event_type<>'command' AND (
       (prior_row.snapshot #>> '{last_operation,kind}') IS DISTINCT FROM new_kind OR
       (prior_row.snapshot #>> '{last_operation,money,amount_minor}')::bigint IS DISTINCT FROM op_amount OR
       (prior_row.provider_route IS NOT NULL AND prior_row.provider_route IS DISTINCT FROM NEW.provider_route)) THEN
        RAISE EXCEPTION 'lifecycle operation identity changed' USING ERRCODE='23514';
    END IF;
    da := (NEW.snapshot->>'authorized_minor')::bigint-coalesce(prior_row.authorized,0);
    dc := (NEW.snapshot->>'captured_minor')::bigint-coalesce(prior_row.captured,0);
    dr := (NEW.snapshot->>'released_minor')::bigint-coalesce(prior_row.released,0);
    IF NEW.event_type='provider_evidence' AND new_phase='succeeded' THEN
        IF (da,dc,dr) IS DISTINCT FROM (CASE WHEN new_kind='authorize' THEN op_amount ELSE 0::bigint END,CASE WHEN new_kind='capture' THEN op_amount ELSE 0::bigint END,CASE WHEN new_kind='cancel' THEN op_amount ELSE 0::bigint END) THEN
            RAISE EXCEPTION 'lifecycle success amount mismatch' USING ERRCODE='23514';
        END IF;
    ELSIF (da,dc,dr) IS DISTINCT FROM (0::bigint,0::bigint,0::bigint) THEN
        RAISE EXCEPTION 'money changed without confirmed evidence' USING ERRCODE='23514';
    END IF;
    RETURN NEW;
END; $$;
CREATE TRIGGER lifecycle_append_guard BEFORE INSERT ON payment_lifecycle_events FOR EACH ROW EXECUTE FUNCTION enforce_lifecycle_append();
CREATE UNIQUE INDEX lifecycle_unique_command ON payment_lifecycle_events(tenant_id,operation_id) WHERE event_type='command';
CREATE UNIQUE INDEX lifecycle_unique_claim ON payment_lifecycle_events(tenant_id,operation_id) WHERE event_type='dispatch_claimed';
CREATE UNIQUE INDEX lifecycle_unique_terminal ON payment_lifecycle_events(tenant_id,operation_id) WHERE snapshot #>> '{last_operation,phase}' IN ('succeeded','failed');
ALTER TABLE payment_lifecycle_events ENABLE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON payment_lifecycle_events USING (tenant_id = NULLIF(current_setting('kepler.tenant_id',true),'')::uuid) WITH CHECK (tenant_id = NULLIF(current_setting('kepler.tenant_id',true),'')::uuid);
CREATE FUNCTION reject_lifecycle_mutation() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN RAISE EXCEPTION 'lifecycle history is append-only' USING ERRCODE='55000'; END; $$;
CREATE TRIGGER lifecycle_no_mutation BEFORE UPDATE OR DELETE ON payment_lifecycle_events FOR EACH ROW EXECUTE FUNCTION reject_lifecycle_mutation();
-- One existing draft event per intent; multiple lifecycle events may reference the same intent.
ALTER TABLE outbox_events DROP CONSTRAINT outbox_events_event_type_check;
ALTER TABLE outbox_events DROP CONSTRAINT outbox_events_tenant_id_event_type_resource_id_key;
ALTER TABLE outbox_events ADD COLUMN lifecycle_event_id uuid;
ALTER TABLE outbox_events ADD CONSTRAINT outbox_events_event_type_check CHECK (event_type IN ('payment_intent.draft_created.v1','payment.lifecycle.changed.v1'));
ALTER TABLE outbox_events ADD CONSTRAINT outbox_lifecycle_presence CHECK ((event_type='payment.lifecycle.changed.v1')=(lifecycle_event_id IS NOT NULL));
ALTER TABLE outbox_events ADD FOREIGN KEY (tenant_id,resource_id,lifecycle_event_id) REFERENCES payment_lifecycle_events(tenant_id,intent_id,id);
CREATE UNIQUE INDEX outbox_draft_once ON outbox_events(tenant_id,event_type,resource_id) WHERE lifecycle_event_id IS NULL;
CREATE UNIQUE INDEX outbox_lifecycle_once ON outbox_events(tenant_id,lifecycle_event_id) WHERE lifecycle_event_id IS NOT NULL;
REVOKE ALL ON payment_lifecycle_events FROM PUBLIC;
SET LOCAL search_path TO DEFAULT;
