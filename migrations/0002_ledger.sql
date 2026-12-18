-- Additive migration; original Foundation migration is unchanged.
SET LOCAL search_path = kepler_payments, pg_catalog;
ALTER TABLE service_credentials DROP CONSTRAINT service_credentials_role_check;
ALTER TABLE service_credentials ADD CONSTRAINT service_credentials_role_check CHECK (role IN ('intent_reader','intent_writer','ledger_reader','ledger_writer'));
CREATE TABLE ledger_accounts (
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    id uuid NOT NULL CHECK (id <> '00000000-0000-0000-0000-000000000000'),
    code text NOT NULL CHECK (length(code) BETWEEN 1 AND 64 AND code ~ '^[A-Za-z0-9_.:-]+$'),
    class text NOT NULL CHECK (class IN ('asset','liability','equity','revenue','expense')),
    currency text NOT NULL CHECK (currency IN ('USD','UZS','SAR','EUR','GBP','AED','KZT','TRY','IDR','MYR','BDT','JPY','KWD')),
    counterparty_id uuid CHECK (counterparty_id <> '00000000-0000-0000-0000-000000000000'),
    idempotency_key text NOT NULL CHECK (length(idempotency_key) BETWEEN 1 AND 128 AND idempotency_key ~ '^[A-Za-z0-9_.:-]+$'),
    request_hash bytea NOT NULL CHECK (octet_length(request_hash)=32),
    actor_id uuid NOT NULL,
    correlation_id uuid NOT NULL,
    request_id uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id,id),
    UNIQUE (tenant_id,id,currency),
    UNIQUE (tenant_id,code,currency),
    UNIQUE (tenant_id,idempotency_key),
    FOREIGN KEY (tenant_id,actor_id) REFERENCES service_credentials(tenant_id,id)
);
CREATE TABLE ledger_journals (
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    id uuid NOT NULL CHECK (id <> '00000000-0000-0000-0000-000000000000'),
    currency text NOT NULL CHECK (currency IN ('USD','UZS','SAR','EUR','GBP','AED','KZT','TRY','IDR','MYR','BDT','JPY','KWD')),
    source_system text NOT NULL CHECK (length(source_system) BETWEEN 1 AND 64 AND source_system ~ '^[A-Za-z0-9_.:-]+$'),
    source_event_id text NOT NULL CHECK (length(source_event_id) BETWEEN 1 AND 128 AND source_event_id ~ '^[A-Za-z0-9_.:-]+$'),
    reference_id uuid CHECK (reference_id <> '00000000-0000-0000-0000-000000000000'),
    reversal_of uuid CHECK (reversal_of <> id),
    idempotency_key text NOT NULL CHECK (length(idempotency_key) BETWEEN 1 AND 128 AND idempotency_key ~ '^[A-Za-z0-9_.:-]+$'),
    request_hash bytea NOT NULL CHECK (octet_length(request_hash)=32),
    actor_id uuid NOT NULL,
    correlation_id uuid NOT NULL,
    request_id uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    created_xid xid8 NOT NULL DEFAULT pg_current_xact_id(),
    PRIMARY KEY (tenant_id,id),
    UNIQUE (tenant_id,id,currency),
    UNIQUE (tenant_id,idempotency_key),
    UNIQUE (tenant_id,source_system,source_event_id),
    UNIQUE (tenant_id,reversal_of),
    FOREIGN KEY (tenant_id,actor_id) REFERENCES service_credentials(tenant_id,id),
    FOREIGN KEY (tenant_id,reversal_of,currency) REFERENCES ledger_journals(tenant_id,id,currency)
);
CREATE INDEX ledger_journals_reference ON ledger_journals(tenant_id,reference_id);
CREATE TABLE ledger_lines (
    tenant_id uuid NOT NULL,
    journal_id uuid NOT NULL,
    account_id uuid NOT NULL,
    currency text NOT NULL,
    side text NOT NULL CHECK (side IN ('debit','credit')),
    amount_minor bigint NOT NULL CHECK (amount_minor > 0),
    PRIMARY KEY (tenant_id,journal_id,account_id),
    FOREIGN KEY (tenant_id,journal_id,currency) REFERENCES ledger_journals(tenant_id,id,currency),
    FOREIGN KEY (tenant_id,account_id,currency) REFERENCES ledger_accounts(tenant_id,id,currency)
);
CREATE INDEX ledger_lines_account ON ledger_lines(tenant_id,account_id,currency);
CREATE INDEX ledger_lines_currency ON ledger_lines(tenant_id,currency);
-- Journal and account headers are the append-only audit records. No mutable balance cache.
CREATE FUNCTION ledger_immutable() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN RAISE EXCEPTION 'ledger records are immutable' USING ERRCODE='23514'; END $$;
CREATE FUNCTION ledger_stamp_journal() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN NEW.created_xid := pg_current_xact_id(); RETURN NEW; END $$;
CREATE TRIGGER ledger_journal_stamp BEFORE INSERT ON ledger_journals FOR EACH ROW EXECUTE FUNCTION ledger_stamp_journal();
CREATE FUNCTION ledger_guard_line() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM kepler_payments.ledger_journals j WHERE j.tenant_id=NEW.tenant_id AND j.id=NEW.journal_id AND j.created_xid=pg_current_xact_id()) THEN
        RAISE EXCEPTION 'journal already closed or missing' USING ERRCODE='23514';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER ledger_line_insert_guard BEFORE INSERT ON ledger_lines FOR EACH ROW EXECUTE FUNCTION ledger_guard_line();
-- Deferred checks execute at commit, and also on any later line insert in the same transaction.
-- BIGINT sums are NUMERIC in PostgreSQL, so aggregate totals cannot overflow i64.
CREATE FUNCTION ledger_validate_journal() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
DECLARE jid uuid; n bigint; net numeric; original uuid; orig_reversal uuid;
BEGIN
    IF TG_TABLE_NAME='ledger_journals' THEN jid:=NEW.id; ELSE jid:=NEW.journal_id; END IF;
    SELECT count(*), coalesce(sum(CASE WHEN side='debit' THEN amount_minor::numeric ELSE -amount_minor::numeric END),0)
    INTO n,net FROM kepler_payments.ledger_lines WHERE tenant_id=NEW.tenant_id AND journal_id=jid;
    IF n<2 OR n>64 OR net<>0 THEN RAISE EXCEPTION 'unbalanced or invalid journal' USING ERRCODE='23514'; END IF;
    SELECT reversal_of INTO STRICT original FROM kepler_payments.ledger_journals WHERE tenant_id=NEW.tenant_id AND id=jid;
    IF original IS NOT NULL THEN
        SELECT reversal_of INTO STRICT orig_reversal FROM kepler_payments.ledger_journals WHERE tenant_id=NEW.tenant_id AND id=original;
        IF orig_reversal IS NOT NULL OR EXISTS (
            SELECT 1 FROM
              (SELECT account_id,side,amount_minor FROM kepler_payments.ledger_lines WHERE tenant_id=NEW.tenant_id AND journal_id=jid) a
              FULL JOIN
              (SELECT account_id,side,amount_minor FROM kepler_payments.ledger_lines WHERE tenant_id=NEW.tenant_id AND journal_id=original) b USING(account_id)
            WHERE a.account_id IS NULL OR b.account_id IS NULL OR a.side=b.side OR a.amount_minor<>b.amount_minor
        ) THEN RAISE EXCEPTION 'invalid reversal' USING ERRCODE='23514'; END IF;
    END IF;
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER ledger_journal_balanced AFTER INSERT ON ledger_journals DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION ledger_validate_journal();
CREATE CONSTRAINT TRIGGER ledger_line_balanced AFTER INSERT ON ledger_lines DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION ledger_validate_journal();
DO $$
DECLARE t text;
BEGIN
    FOREACH t IN ARRAY ARRAY['ledger_accounts','ledger_journals','ledger_lines'] LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY',t);
        EXECUTE format('CREATE POLICY tenant_isolation ON %I USING (tenant_id = NULLIF(current_setting(''kepler.tenant_id'',true),'''')::uuid) WITH CHECK (tenant_id = NULLIF(current_setting(''kepler.tenant_id'',true),'''')::uuid)',t);
        EXECUTE format('CREATE TRIGGER ledger_no_mutation BEFORE UPDATE OR DELETE ON %I FOR EACH ROW EXECUTE FUNCTION ledger_immutable()',t);
        EXECUTE format('CREATE TRIGGER ledger_no_truncate BEFORE TRUNCATE ON %I FOR EACH STATEMENT EXECUTE FUNCTION ledger_immutable()',t);
    END LOOP;
END $$;
REVOKE ALL ON ledger_accounts,ledger_journals,ledger_lines FROM PUBLIC;
SET LOCAL search_path TO DEFAULT;
