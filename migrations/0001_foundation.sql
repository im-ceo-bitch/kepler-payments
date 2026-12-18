-- Run as a dedicated migration owner, never as the API runtime role.
CREATE SCHEMA kepler_payments;
REVOKE ALL ON SCHEMA kepler_payments FROM PUBLIC;
SET LOCAL search_path = kepler_payments, pg_catalog;

CREATE TABLE tenants (
    id uuid PRIMARY KEY CHECK (id <> '00000000-0000-0000-0000-000000000000'),
    enabled boolean NOT NULL DEFAULT true,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE TABLE service_credentials (
    id uuid PRIMARY KEY,
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    role text NOT NULL CHECK (role IN ('intent_reader','intent_writer')),
    secret_digest bytea NOT NULL CHECK (octet_length(secret_digest) = 32),
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    expires_at timestamptz NOT NULL,
    revoked_at timestamptz,
    UNIQUE (tenant_id,id),
    CHECK (expires_at > created_at)
);
CREATE INDEX service_credentials_tenant ON service_credentials(tenant_id);

CREATE TABLE payment_intents (
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    id uuid NOT NULL,
    booking_id uuid NOT NULL CHECK (booking_id <> '00000000-0000-0000-0000-000000000000'),
    amount_minor bigint NOT NULL CHECK (amount_minor > 0),
    currency text NOT NULL CHECK (currency IN ('USD','UZS','SAR','EUR','GBP','AED','KZT','TRY','IDR','MYR','BDT','JPY','KWD')),
    status text NOT NULL DEFAULT 'draft' CHECK (status = 'draft'),
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id,id)
);
CREATE INDEX payment_intents_booking ON payment_intents(tenant_id,booking_id);
CREATE TABLE idempotency_records (
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    operation text NOT NULL CHECK (operation = 'payment_intents.create.v1'),
    key text NOT NULL CHECK (length(key) BETWEEN 1 AND 128 AND key ~ '^[A-Za-z0-9_.:-]+$'),
    request_hash bytea NOT NULL CHECK (octet_length(request_hash) = 32),
    intent_id uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id,operation,key),
    FOREIGN KEY (tenant_id,intent_id) REFERENCES payment_intents(tenant_id,id) DEFERRABLE INITIALLY DEFERRED
);
CREATE TABLE audit_events (
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    id uuid NOT NULL,
    actor_id uuid NOT NULL,
    correlation_id uuid NOT NULL,
    request_id uuid NOT NULL,
    event_type text NOT NULL CHECK (event_type = 'payment_intent.draft_created.v1'),
    resource_id uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id,id),
    UNIQUE (tenant_id,event_type,resource_id),
    FOREIGN KEY (tenant_id,actor_id) REFERENCES service_credentials(tenant_id,id),
    FOREIGN KEY (tenant_id,resource_id) REFERENCES payment_intents(tenant_id,id)
);
CREATE TABLE outbox_events (
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    id uuid NOT NULL,
    correlation_id uuid NOT NULL,
    event_type text NOT NULL CHECK (event_type = 'payment_intent.draft_created.v1'),
    resource_id uuid NOT NULL,
    payload jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id,id),
    UNIQUE (tenant_id,event_type,resource_id),
    FOREIGN KEY (tenant_id,resource_id) REFERENCES payment_intents(tenant_id,id)
);
CREATE INDEX outbox_events_created ON outbox_events(created_at,id);

-- Defense-in-depth: authenticated tenant is set transaction-locally by the API.
-- The API role must NOT own these tables or have BYPASSRLS.
DO $$
DECLARE t text;
BEGIN
    FOREACH t IN ARRAY ARRAY['payment_intents','idempotency_records','audit_events','outbox_events'] LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY',t);
        EXECUTE format('CREATE POLICY tenant_isolation ON %I USING (tenant_id = NULLIF(current_setting(''kepler.tenant_id'',true),'''')::uuid) WITH CHECK (tenant_id = NULLIF(current_setting(''kepler.tenant_id'',true),'''')::uuid)',t);
    END LOOP;
END $$;
REVOKE ALL ON ALL TABLES IN SCHEMA kepler_payments FROM PUBLIC;

-- SQLx records migration metadata after this script in the same transaction.
SET LOCAL search_path TO DEFAULT;
