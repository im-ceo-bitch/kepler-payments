-- Durable at-least-once delivery and read-only recovery. Original financial records remain immutable.
SET LOCAL search_path = kepler_payments, pg_catalog;

ALTER TABLE service_credentials DROP CONSTRAINT service_credentials_role_check;
ALTER TABLE service_credentials ADD CONSTRAINT service_credentials_role_check
 CHECK (role IN ('intent_reader','intent_writer','ledger_reader','ledger_writer','payment_reader','payment_operator','payment_executor','event_consumer'));

CREATE TABLE outbox_delivery (
 tenant_id uuid NOT NULL,
 event_id uuid NOT NULL,
 available_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 attempts bigint NOT NULL DEFAULT 0 CHECK (attempts >= 0),
 lease_id uuid,
 lease_actor uuid,
 lease_until timestamptz,
 delivered_at timestamptz,
 PRIMARY KEY (tenant_id,event_id),
 FOREIGN KEY (tenant_id,event_id) REFERENCES outbox_events(tenant_id,id),
 FOREIGN KEY (tenant_id,lease_actor) REFERENCES service_credentials(tenant_id,id),
 CHECK ((lease_id IS NULL)=(lease_actor IS NULL)),
 CHECK (lease_until IS NULL OR lease_id IS NOT NULL),
 CHECK (delivered_at IS NULL OR (lease_id IS NOT NULL AND lease_until IS NULL))
);
CREATE INDEX outbox_delivery_pending ON outbox_delivery(tenant_id,available_at,event_id) WHERE delivered_at IS NULL;
INSERT INTO outbox_delivery(tenant_id,event_id,available_at)
 SELECT tenant_id,id,created_at FROM outbox_events;
CREATE FUNCTION enqueue_outbox_delivery() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
BEGIN
 INSERT INTO outbox_delivery(tenant_id,event_id,available_at) VALUES(NEW.tenant_id,NEW.id,NEW.created_at);
 RETURN NEW;
END $$;
CREATE TRIGGER outbox_delivery_enqueue AFTER INSERT ON outbox_events FOR EACH ROW EXECUTE FUNCTION enqueue_outbox_delivery();

CREATE TABLE reconciliation_jobs (
 tenant_id uuid NOT NULL,
 operation_id uuid NOT NULL,
 intent_id uuid NOT NULL,
 route_id uuid NOT NULL,
 available_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 attempts bigint NOT NULL DEFAULT 0 CHECK (attempts>=0),
 lease_id uuid,
 lease_until timestamptz,
 completed_at timestamptz,
 PRIMARY KEY (tenant_id,operation_id),
 FOREIGN KEY (tenant_id,intent_id) REFERENCES payment_intents(tenant_id,id),
 FOREIGN KEY (tenant_id,route_id) REFERENCES provider_routes(tenant_id,id),
 CHECK ((lease_id IS NULL)=(lease_until IS NULL)),
 CHECK (completed_at IS NULL OR lease_id IS NULL)
);
CREATE INDEX reconciliation_pending ON reconciliation_jobs(tenant_id,route_id,available_at,operation_id) WHERE completed_at IS NULL;
-- Backfill only durable registered claims that have not reached a terminal state.
INSERT INTO reconciliation_jobs(tenant_id,operation_id,intent_id,route_id)
 SELECT e.tenant_id,e.operation_id,e.intent_id,b.route_id
 FROM payment_lifecycle_events e
 JOIN provider_intent_bindings b ON b.tenant_id=e.tenant_id AND b.intent_id=e.intent_id AND b.route_id::text=e.provider_route
 WHERE e.event_type='dispatch_claimed'
 AND NOT EXISTS (SELECT 1 FROM payment_lifecycle_events t WHERE t.tenant_id=e.tenant_id AND t.operation_id=e.operation_id AND t.snapshot#>>'{last_operation,phase}' IN ('succeeded','failed'));
CREATE FUNCTION enqueue_reconciliation() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
BEGIN
 IF NEW.event_type='dispatch_claimed' THEN
   INSERT INTO reconciliation_jobs(tenant_id,operation_id,intent_id,route_id,available_at)
   SELECT NEW.tenant_id,NEW.operation_id,NEW.intent_id,b.route_id,clock_timestamp()+interval '45 seconds'
   FROM provider_intent_bindings b
   WHERE b.tenant_id=NEW.tenant_id AND b.intent_id=NEW.intent_id AND b.route_id::text=NEW.provider_route;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER reconciliation_enqueue AFTER INSERT ON payment_lifecycle_events FOR EACH ROW EXECUTE FUNCTION enqueue_reconciliation();

CREATE TABLE webhook_events (
 tenant_id uuid NOT NULL,
 route_id uuid NOT NULL,
 provider_event_ref text NOT NULL CHECK(provider_event_ref ~ '^[A-Za-z0-9_.:-]{1,128}$'),
 operation_id uuid NOT NULL,
 intent_id uuid NOT NULL,
 occurred_at timestamptz NOT NULL,
 received_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 correlation_id uuid NOT NULL,
 actor_id uuid NOT NULL,
 event_hash bytea NOT NULL CHECK(octet_length(event_hash)=32),
 matched boolean NOT NULL,
 PRIMARY KEY (tenant_id,route_id,provider_event_ref),
 FOREIGN KEY (tenant_id,route_id) REFERENCES provider_routes(tenant_id,id),
 FOREIGN KEY (tenant_id,actor_id) REFERENCES service_credentials(tenant_id,id)
);
CREATE FUNCTION protect_reliability_record() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN RAISE EXCEPTION 'immutable financial event'; END $$;
CREATE TRIGGER outbox_no_mutation BEFORE UPDATE OR DELETE ON outbox_events FOR EACH ROW EXECUTE FUNCTION protect_reliability_record();
CREATE TRIGGER webhook_no_mutation BEFORE UPDATE OR DELETE ON webhook_events FOR EACH ROW EXECUTE FUNCTION protect_reliability_record();

DO $$ DECLARE t text; BEGIN
 FOREACH t IN ARRAY ARRAY['outbox_delivery','reconciliation_jobs','webhook_events'] LOOP
   EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY',t);
   EXECUTE format('CREATE POLICY tenant_isolation ON %I USING (tenant_id=NULLIF(current_setting(''kepler.tenant_id'',true),'''')::uuid) WITH CHECK (tenant_id=NULLIF(current_setting(''kepler.tenant_id'',true),'''')::uuid)',t);
 END LOOP;
END $$;
REVOKE ALL ON outbox_delivery,reconciliation_jobs,webhook_events FROM PUBLIC;
SET LOCAL search_path TO DEFAULT;
