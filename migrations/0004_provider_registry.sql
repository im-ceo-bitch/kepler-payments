-- Immutable provider identity and capability manifest; disabling never changes the original account binding.
SET LOCAL search_path = kepler_payments, pg_catalog;
CREATE TABLE provider_routes (
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    id uuid NOT NULL CHECK (id <> '00000000-0000-0000-0000-000000000000'),
    account_ref text NOT NULL CHECK (account_ref ~ '^[A-Za-z0-9_.:-]{1,128}$'),
    manifest jsonb NOT NULL CHECK ((jsonb_typeof(manifest)='object' AND manifest->>'protocol_version'='1' AND manifest->>'environment' IN ('sandbox','live') AND jsonb_typeof(manifest->'capabilities')='array') IS TRUE),
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    disabled_at timestamptz,
    PRIMARY KEY (tenant_id,id)
);
CREATE FUNCTION protect_provider_route() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP <> 'UPDATE' THEN RAISE EXCEPTION 'provider routes cannot be removed'; END IF;
    IF OLD.disabled_at IS NOT NULL OR NEW.disabled_at IS NULL OR (to_jsonb(OLD)-'disabled_at') IS DISTINCT FROM (to_jsonb(NEW)-'disabled_at') THEN
        RAISE EXCEPTION 'provider route is immutable except one-way disable';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER provider_route_guard BEFORE UPDATE OR DELETE ON provider_routes FOR EACH ROW EXECUTE FUNCTION protect_provider_route();
CREATE TABLE provider_intent_bindings (
    tenant_id uuid NOT NULL,
    intent_id uuid NOT NULL,
    route_id uuid NOT NULL,
    method text NOT NULL CHECK (method IN ('card','uzcard','humo','apple_pay','google_pay','bank_transfer')),
    actor_id uuid NOT NULL,
    correlation_id uuid NOT NULL,
    request_id uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id,intent_id),
    FOREIGN KEY (tenant_id,intent_id) REFERENCES payment_intents(tenant_id,id),
    FOREIGN KEY (tenant_id,route_id) REFERENCES provider_routes(tenant_id,id),
    FOREIGN KEY (tenant_id,actor_id) REFERENCES service_credentials(tenant_id,id)
);
CREATE FUNCTION protect_provider_binding() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN RAISE EXCEPTION 'provider binding is immutable'; END $$;
CREATE TRIGGER provider_binding_guard BEFORE UPDATE OR DELETE ON provider_intent_bindings FOR EACH ROW EXECUTE FUNCTION protect_provider_binding();
ALTER TABLE provider_routes ENABLE ROW LEVEL SECURITY;
ALTER TABLE provider_intent_bindings ENABLE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON provider_routes USING (tenant_id=NULLIF(current_setting('kepler.tenant_id',true),'')::uuid) WITH CHECK (tenant_id=NULLIF(current_setting('kepler.tenant_id',true),'')::uuid);
CREATE POLICY tenant_isolation ON provider_intent_bindings USING (tenant_id=NULLIF(current_setting('kepler.tenant_id',true),'')::uuid) WITH CHECK (tenant_id=NULLIF(current_setting('kepler.tenant_id',true),'')::uuid);
REVOKE ALL ON provider_routes,provider_intent_bindings FROM PUBLIC;
SET LOCAL search_path TO DEFAULT;
