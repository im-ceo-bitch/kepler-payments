SET LOCAL search_path=kepler_payments,pg_catalog;
-- Operator-published immutable revisions. Explicit country/method/currency allow-list.
CREATE TABLE routing_policies (
 tenant_id uuid NOT NULL,
 id uuid NOT NULL,
 route_id uuid NOT NULL,
 country text NOT NULL CHECK(country ~ '^[A-Z]{2}$'),
 method text NOT NULL CHECK(method IN ('card','uzcard','humo','apple_pay','google_pay','bank_transfer')),
 currency text NOT NULL CHECK(currency IN ('USD','UZS','SAR','EUR','GBP','AED','KZT','TRY','IDR','MYR','BDT','JPY','KWD')),
 revision bigint NOT NULL CHECK(revision>0),
 policy jsonb NOT NULL CHECK(jsonb_typeof(policy)='object'),
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 PRIMARY KEY(tenant_id,id),
 UNIQUE(tenant_id,route_id,country,method,currency,revision),
 FOREIGN KEY(tenant_id,route_id) REFERENCES provider_routes(tenant_id,id),
 CHECK((policy->>'country'=country AND policy->>'method'=method AND policy->>'currency'=currency) IS TRUE)
);
CREATE TABLE routing_health (
 tenant_id uuid NOT NULL,
 id uuid NOT NULL,
 route_id uuid NOT NULL,
 revision bigint NOT NULL CHECK(revision>0),
 health jsonb NOT NULL CHECK(jsonb_typeof(health)='object'),
 observed_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 expires_at timestamptz NOT NULL,
 PRIMARY KEY(tenant_id,id),
 UNIQUE(tenant_id,route_id,revision),
 FOREIGN KEY(tenant_id,route_id) REFERENCES provider_routes(tenant_id,id),
 CHECK(expires_at>observed_at AND expires_at<=observed_at+interval '15 minutes')
);
CREATE TABLE routing_decisions (
 tenant_id uuid NOT NULL,
 id uuid NOT NULL,
 intent_id uuid NOT NULL,
 operation_id uuid NOT NULL,
 revision bigint NOT NULL CHECK(revision>0),
 idempotency_key text NOT NULL CHECK(idempotency_key ~ '^[A-Za-z0-9_.:-]{1,128}$'),
 request_hash bytea NOT NULL CHECK(octet_length(request_hash)=32),
 request jsonb NOT NULL CHECK(jsonb_typeof(request)='object'),
 decision jsonb NOT NULL CHECK(jsonb_typeof(decision)='object'),
 selected_route_id uuid,
 actor_id uuid NOT NULL,
 correlation_id uuid NOT NULL,
 request_id uuid NOT NULL,
 created_at timestamptz NOT NULL,
 PRIMARY KEY(tenant_id,id),
 UNIQUE(tenant_id,intent_id,operation_id,revision),
 UNIQUE(tenant_id,intent_id,operation_id,idempotency_key),
 UNIQUE(tenant_id,intent_id,selected_route_id,id),
 FOREIGN KEY(tenant_id,intent_id) REFERENCES payment_intents(tenant_id,id),
 FOREIGN KEY(tenant_id,selected_route_id) REFERENCES provider_routes(tenant_id,id),
 FOREIGN KEY(tenant_id,actor_id) REFERENCES service_credentials(tenant_id,id),
 CHECK((decision->>'id')::uuid IS NOT DISTINCT FROM id),
 CHECK((decision->>'intent_id')::uuid IS NOT DISTINCT FROM intent_id),
 CHECK((decision->>'operation_id')::uuid IS NOT DISTINCT FROM operation_id),
 CHECK((decision->>'selected_route_id')::uuid IS NOT DISTINCT FROM selected_route_id),
 CHECK((decision->>'revision')::bigint IS NOT DISTINCT FROM revision)
);
CREATE INDEX routing_decisions_history ON routing_decisions(tenant_id,intent_id,created_at,id);
-- No invented reliability metrics. Only one immutable measurement per durable registered dispatch.
CREATE TABLE routing_attempt_measurements (
 tenant_id uuid NOT NULL,
 operation_id uuid NOT NULL,
 route_id uuid NOT NULL,
 latency_ms bigint NOT NULL CHECK(latency_ms BETWEEN 0 AND 120000),
 fault boolean NOT NULL,
 observed_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 PRIMARY KEY(tenant_id,operation_id),
 FOREIGN KEY(tenant_id,operation_id) REFERENCES reconciliation_jobs(tenant_id,operation_id),
 FOREIGN KEY(tenant_id,route_id) REFERENCES provider_routes(tenant_id,id)
);
CREATE INDEX routing_recent_measurements ON routing_attempt_measurements(tenant_id,route_id,observed_at DESC,operation_id);
CREATE INDEX routing_claim_stats ON payment_lifecycle_events(tenant_id,provider_route,created_at DESC) WHERE event_type='dispatch_claimed';

-- Pre-Block-07 bindings are grandfathered; new bindings require a selected decision.
ALTER TABLE provider_intent_bindings ADD COLUMN routing_decision_id uuid;
ALTER TABLE provider_intent_bindings ADD CONSTRAINT binding_routing_decision_fk
 FOREIGN KEY(tenant_id,intent_id,route_id,routing_decision_id)
 REFERENCES routing_decisions(tenant_id,intent_id,selected_route_id,id);
CREATE FUNCTION enforce_binding_routing() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
DECLARE d routing_decisions%ROWTYPE;
BEGIN
 IF NEW.routing_decision_id IS NULL THEN RAISE EXCEPTION 'routing decision required'; END IF;
 -- Same intent lock as lifecycle claim and routing plan, including direct SQL writers.
 PERFORM pg_advisory_xact_lock(hashtextextended(NEW.tenant_id::text||':'||NEW.intent_id::text,31003));
 SELECT * INTO d FROM routing_decisions WHERE tenant_id=NEW.tenant_id AND intent_id=NEW.intent_id ORDER BY revision DESC LIMIT 1;
 IF d.id IS DISTINCT FROM NEW.routing_decision_id OR d.selected_route_id IS DISTINCT FROM NEW.route_id
 OR d.request->>'method' IS DISTINCT FROM NEW.method 
 OR NOT EXISTS(SELECT 1 FROM payment_lifecycle_events e WHERE e.tenant_id=NEW.tenant_id AND e.intent_id=NEW.intent_id
 AND e.operation_id=d.operation_id AND e.event_type='command' AND e.snapshot#>>'{last_operation,kind}'='authorize'
 AND e.sequence=(SELECT max(sequence) FROM payment_lifecycle_events WHERE tenant_id=NEW.tenant_id AND intent_id=NEW.intent_id))
 THEN RAISE EXCEPTION 'stale or mismatched routing decision'; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER binding_requires_routing BEFORE INSERT ON provider_intent_bindings FOR EACH ROW EXECUTE FUNCTION enforce_binding_routing();
CREATE FUNCTION routing_immutable() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'routing audit record is immutable'; END $$;
DO $$ DECLARE t text; BEGIN
 FOREACH t IN ARRAY ARRAY['routing_policies','routing_health','routing_decisions','routing_attempt_measurements'] LOOP
  EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY',t);
  EXECUTE format('CREATE POLICY tenant_isolation ON %I USING (tenant_id=NULLIF(current_setting(''kepler.tenant_id'',true),'''')::uuid) WITH CHECK (tenant_id=NULLIF(current_setting(''kepler.tenant_id'',true),'''')::uuid)',t);
  EXECUTE format('CREATE TRIGGER routing_no_mutation BEFORE UPDATE OR DELETE ON %I FOR EACH ROW EXECUTE FUNCTION routing_immutable()',t);
 END LOOP;
END $$;
REVOKE ALL ON routing_policies,routing_health,routing_decisions,routing_attempt_measurements FROM PUBLIC;
SET LOCAL search_path TO DEFAULT;
