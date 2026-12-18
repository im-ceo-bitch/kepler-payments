SET LOCAL search_path=kepler_payments,pg_catalog;
-- Do not silently reinterpret a historical journal as an FX-generated journal.
DO $$ BEGIN
 IF EXISTS(SELECT 1 FROM ledger_journals WHERE source_system='kepler.fx.v1') THEN
  RAISE EXCEPTION 'existing reserved FX journal namespace; review historical source IDs before migration';
 END IF;
END $$;

ALTER TABLE service_credentials DROP CONSTRAINT service_credentials_role_check;
ALTER TABLE service_credentials ADD CONSTRAINT service_credentials_role_check CHECK(role IN
 ('intent_reader','intent_writer','ledger_reader','ledger_writer','payment_reader','payment_operator','payment_executor','event_consumer','fx_reader','fx_quoter','fx_poster'));

-- ISO accounting scales used by the existing Currency domain, not vendor-specific wire units.
CREATE FUNCTION fx_exponent(c text) RETURNS integer LANGUAGE sql IMMUTABLE STRICT SET search_path=pg_catalog AS $$
 SELECT CASE c WHEN 'JPY' THEN 0 WHEN 'KWD' THEN 3
 WHEN 'USD' THEN 2 WHEN 'UZS' THEN 2 WHEN 'SAR' THEN 2 WHEN 'EUR' THEN 2 WHEN 'GBP' THEN 2
 WHEN 'AED' THEN 2 WHEN 'KZT' THEN 2 WHEN 'TRY' THEN 2 WHEN 'IDR' THEN 2 WHEN 'MYR' THEN 2 WHEN 'BDT' THEN 2
 ELSE NULL END
$$;
CREATE TABLE fx_rates (
 tenant_id uuid NOT NULL REFERENCES tenants(id),
 id uuid NOT NULL CHECK(id<>'00000000-0000-0000-0000-000000000000'),
 source_currency text NOT NULL CHECK(fx_exponent(source_currency) IS NOT NULL),
 target_currency text NOT NULL CHECK(fx_exponent(target_currency) IS NOT NULL AND target_currency<>source_currency),
 revision bigint NOT NULL CHECK(revision>0),
 numerator bigint NOT NULL CHECK(numerator BETWEEN 1 AND 1000000000000),
 denominator bigint NOT NULL CHECK(denominator BETWEEN 1 AND 1000000000000),
 source_system text NOT NULL CHECK(source_system ~ '^[A-Za-z0-9_.:-]{1,64}$'),
 source_ref text NOT NULL CHECK(source_ref ~ '^[A-Za-z0-9_.:-]{1,128}$'),
 observed_at timestamptz NOT NULL,
 ttl_seconds integer NOT NULL CHECK(ttl_seconds BETWEEN 30 AND 86400),
 published_at timestamptz NOT NULL,
 expires_at timestamptz NOT NULL,
 PRIMARY KEY(tenant_id,id),
 UNIQUE(tenant_id,id,source_currency,target_currency),
 UNIQUE(tenant_id,source_currency,target_currency,revision),
 UNIQUE(tenant_id,source_currency,target_currency,source_system,source_ref),
 CHECK(gcd(numerator,denominator)=1),
 CHECK(observed_at<=published_at AND published_at<expires_at AND expires_at=observed_at+make_interval(secs=>ttl_seconds))
);
CREATE FUNCTION fx_guard_rate() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
DECLARE prior fx_rates%ROWTYPE;
BEGIN
 PERFORM pg_advisory_xact_lock(hashtextextended(NEW.tenant_id::text||':'||NEW.source_currency||':'||NEW.target_currency,31008));
 SELECT * INTO prior FROM fx_rates WHERE tenant_id=NEW.tenant_id AND source_currency=NEW.source_currency AND target_currency=NEW.target_currency ORDER BY revision DESC LIMIT 1;
 IF NEW.revision<>coalesce(prior.revision,0)+1 OR NEW.observed_at<=prior.observed_at
 OR NEW.published_at<prior.published_at OR NEW.published_at>clock_timestamp() OR NEW.expires_at<=clock_timestamp()
 THEN RAISE EXCEPTION 'invalid FX publication revision or time' USING ERRCODE='23514'; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER fx_rate_guard BEFORE INSERT ON fx_rates FOR EACH ROW EXECUTE FUNCTION fx_guard_rate();

CREATE TABLE fx_quotes (
 tenant_id uuid NOT NULL,
 id uuid NOT NULL CHECK(id<>'00000000-0000-0000-0000-000000000000'),
 rate_id uuid NOT NULL,
 source_currency text NOT NULL,
 target_currency text NOT NULL,
 source_minor bigint NOT NULL CHECK(source_minor>0),
 target_minor bigint NOT NULL CHECK(target_minor>0),
 rounding text NOT NULL CHECK(rounding IN ('half_even','down','up')),
 residual_numerator bigint NOT NULL,
 residual_denominator bigint NOT NULL CHECK(residual_denominator>0),
 ttl_seconds integer NOT NULL CHECK(ttl_seconds BETWEEN 1 AND 300),
 reference_id uuid NOT NULL CHECK(reference_id<>'00000000-0000-0000-0000-000000000000'),
 idempotency_key text NOT NULL CHECK(idempotency_key ~ '^[A-Za-z0-9_.:-]{1,128}$'),
 request_hash bytea NOT NULL CHECK(octet_length(request_hash)=32),
 actor_id uuid NOT NULL,
 correlation_id uuid NOT NULL,
 request_id uuid NOT NULL,
 created_at timestamptz NOT NULL,
 expires_at timestamptz NOT NULL CHECK(expires_at>created_at AND expires_at<=created_at+make_interval(secs=>ttl_seconds)),
 PRIMARY KEY(tenant_id,id),UNIQUE(tenant_id,idempotency_key),
 UNIQUE(tenant_id,id,source_currency,target_currency,source_minor,target_minor),
 FOREIGN KEY(tenant_id,rate_id,source_currency,target_currency) REFERENCES fx_rates(tenant_id,id,source_currency,target_currency),
 FOREIGN KEY(tenant_id,actor_id) REFERENCES service_credentials(tenant_id,id)
);
CREATE INDEX fx_quote_reference ON fx_quotes(tenant_id,reference_id);
-- Owner registers dedicated internal asset clearing accounts once per currency.
CREATE TABLE fx_clearing_accounts (
 tenant_id uuid NOT NULL,
 currency text NOT NULL,
 account_id uuid NOT NULL,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 PRIMARY KEY(tenant_id,currency), UNIQUE(tenant_id,currency,account_id),
 FOREIGN KEY(tenant_id,account_id,currency) REFERENCES ledger_accounts(tenant_id,id,currency)
);
CREATE TABLE fx_conversions (
 tenant_id uuid NOT NULL,
 id uuid NOT NULL CHECK(id<>'00000000-0000-0000-0000-000000000000'),
 quote_id uuid NOT NULL,
 source_currency text NOT NULL,
 target_currency text NOT NULL,
 source_minor bigint NOT NULL,
 target_minor bigint NOT NULL,
 source_account_id uuid NOT NULL,
 target_account_id uuid NOT NULL,
 source_clearing_id uuid NOT NULL,
 target_clearing_id uuid NOT NULL,
 evidence_source text NOT NULL CHECK(evidence_source ~ '^[A-Za-z0-9_.:-]{1,64}$'),
 evidence_ref text NOT NULL CHECK(evidence_ref ~ '^[A-Za-z0-9_.:-]{1,128}$'),
 occurred_at timestamptz NOT NULL,
 source_journal_id uuid NOT NULL,
 target_journal_id uuid NOT NULL,
 idempotency_key text NOT NULL CHECK(idempotency_key ~ '^[A-Za-z0-9_.:-]{1,128}$'),
 request_hash bytea NOT NULL CHECK(octet_length(request_hash)=32),
 actor_id uuid NOT NULL,
 correlation_id uuid NOT NULL,
 request_id uuid NOT NULL,
 created_at timestamptz NOT NULL,
 PRIMARY KEY(tenant_id,id), UNIQUE(tenant_id,idempotency_key),UNIQUE(tenant_id,quote_id),
 UNIQUE(tenant_id,evidence_source,evidence_ref), UNIQUE(tenant_id,source_journal_id),UNIQUE(tenant_id,target_journal_id),
 CHECK(source_account_id<>source_clearing_id AND target_account_id<>target_clearing_id AND source_journal_id<>target_journal_id),
 FOREIGN KEY(tenant_id,quote_id,source_currency,target_currency,source_minor,target_minor)
  REFERENCES fx_quotes(tenant_id,id,source_currency,target_currency,source_minor,target_minor),
 FOREIGN KEY(tenant_id,source_account_id,source_currency) REFERENCES ledger_accounts(tenant_id,id,currency),
 FOREIGN KEY(tenant_id,target_account_id,target_currency) REFERENCES ledger_accounts(tenant_id,id,currency),
 FOREIGN KEY(tenant_id,source_currency,source_clearing_id) REFERENCES fx_clearing_accounts(tenant_id,currency,account_id),
 FOREIGN KEY(tenant_id,target_currency,target_clearing_id) REFERENCES fx_clearing_accounts(tenant_id,currency,account_id),
 FOREIGN KEY(tenant_id,source_journal_id,source_currency) REFERENCES ledger_journals(tenant_id,id,currency) DEFERRABLE INITIALLY DEFERRED,
 FOREIGN KEY(tenant_id,target_journal_id,target_currency) REFERENCES ledger_journals(tenant_id,id,currency) DEFERRABLE INITIALLY DEFERRED,
 FOREIGN KEY(tenant_id,actor_id) REFERENCES service_credentials(tenant_id,id)
);
CREATE TABLE fx_reversals (
 tenant_id uuid NOT NULL,
 id uuid NOT NULL CHECK(id<>'00000000-0000-0000-0000-000000000000'),
 conversion_id uuid NOT NULL,
 reason_ref text NOT NULL CHECK(reason_ref ~ '^[A-Za-z0-9_.:-]{1,128}$'),
 source_journal_id uuid NOT NULL,
 target_journal_id uuid NOT NULL,
 idempotency_key text NOT NULL CHECK(idempotency_key ~ '^[A-Za-z0-9_.:-]{1,128}$'),
 request_hash bytea NOT NULL CHECK(octet_length(request_hash)=32),
 actor_id uuid NOT NULL,
 correlation_id uuid NOT NULL,
 request_id uuid NOT NULL,
 created_at timestamptz NOT NULL,
 PRIMARY KEY(tenant_id,id), UNIQUE(tenant_id,idempotency_key),UNIQUE(tenant_id,conversion_id),
 UNIQUE(tenant_id,source_journal_id), UNIQUE(tenant_id,target_journal_id),
 CHECK(source_journal_id<>target_journal_id),
 FOREIGN KEY(tenant_id,conversion_id) REFERENCES fx_conversions(tenant_id,id),
 FOREIGN KEY(tenant_id,source_journal_id) REFERENCES ledger_journals(tenant_id,id) DEFERRABLE INITIALLY DEFERRED,
 FOREIGN KEY(tenant_id,target_journal_id) REFERENCES ledger_journals(tenant_id,id) DEFERRABLE INITIALLY DEFERRED,
 FOREIGN KEY(tenant_id,actor_id) REFERENCES service_credentials(tenant_id,id)
);

-- Independent database computation; all operations NUMERIC/integer and exact.
CREATE FUNCTION fx_guard_quote() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
DECLARE r fx_rates%ROWTYPE; n numeric; d numeric; q numeric; remn numeric;
BEGIN
 PERFORM pg_advisory_xact_lock(hashtextextended(NEW.tenant_id::text||':'||NEW.source_currency||':'||NEW.target_currency,31008));
 SELECT * INTO STRICT r FROM fx_rates WHERE tenant_id=NEW.tenant_id AND source_currency=NEW.source_currency AND target_currency=NEW.target_currency ORDER BY revision DESC LIMIT 1;
 IF r.id<>NEW.rate_id OR NEW.created_at<r.published_at OR NEW.created_at>clock_timestamp()
   OR NEW.expires_at<>least(r.expires_at,NEW.created_at+make_interval(secs=>NEW.ttl_seconds)) OR NEW.expires_at<=clock_timestamp()
   OR NOT EXISTS(SELECT 1 FROM service_credentials WHERE tenant_id=NEW.tenant_id AND id=NEW.actor_id AND role='fx_quoter')
 THEN RAISE EXCEPTION 'invalid fx quote time, rate or actor' USING ERRCODE='23514'; END IF;
 n:=NEW.source_minor::numeric*r.numerator*CASE fx_exponent(NEW.target_currency) WHEN 0 THEN 1 WHEN 2 THEN 100 ELSE 1000 END;
 d:=r.denominator::numeric*CASE fx_exponent(NEW.source_currency) WHEN 0 THEN 1 WHEN 2 THEN 100 ELSE 1000 END;
 q:=div(n,d); remn:=mod(n,d);
 IF (NEW.rounding='up' AND remn>0) OR (NEW.rounding='half_even' AND (remn*2>d OR (remn*2=d AND mod(q,2)=1))) THEN q:=q+1; END IF;
 IF q<>NEW.target_minor OR n-q*d<>NEW.residual_numerator OR d<>NEW.residual_denominator
 THEN RAISE EXCEPTION 'fx calculation mismatch' USING ERRCODE='23514'; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER fx_quote_guard BEFORE INSERT ON fx_quotes FOR EACH ROW EXECUTE FUNCTION fx_guard_quote();

CREATE FUNCTION fx_guard_clearing() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
BEGIN
 IF NOT EXISTS(SELECT 1 FROM ledger_accounts WHERE tenant_id=NEW.tenant_id AND id=NEW.account_id AND currency=NEW.currency AND class='asset' AND counterparty_id IS NULL)
 THEN RAISE EXCEPTION 'fx clearing account must be internal asset' USING ERRCODE='23514'; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER fx_clearing_guard BEFORE INSERT ON fx_clearing_accounts FOR EACH ROW EXECUTE FUNCTION fx_guard_clearing();

CREATE FUNCTION fx_guard_conversion() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
DECLARE q fx_quotes%ROWTYPE;
BEGIN
 SELECT * INTO STRICT q FROM fx_quotes WHERE tenant_id=NEW.tenant_id AND id=NEW.quote_id;
 IF NEW.occurred_at<q.created_at OR NEW.occurred_at>=q.expires_at OR NEW.occurred_at>NEW.created_at OR NEW.created_at>clock_timestamp()
 OR NOT EXISTS(SELECT 1 FROM service_credentials WHERE tenant_id=NEW.tenant_id AND id=NEW.actor_id AND role='fx_poster')
 OR (SELECT count(*) FROM ledger_accounts WHERE tenant_id=NEW.tenant_id AND id IN(NEW.source_account_id,NEW.target_account_id) AND class='asset')<>2
 THEN RAISE EXCEPTION 'invalid fx evidence time, account or actor' USING ERRCODE='23514'; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER fx_conversion_guard BEFORE INSERT ON fx_conversions FOR EACH ROW EXECUTE FUNCTION fx_guard_conversion();

-- Each conversion or compensation must contain the exact two journals in this transaction.
CREATE FUNCTION fx_check_journal(tenant uuid,jid uuid,ref uuid,leg text,ccy text,debit uuid,credit uuid,amount bigint,original uuid,actor uuid,corr uuid,request uuid)
RETURNS void LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
BEGIN
 IF NOT EXISTS(SELECT 1 FROM ledger_journals j WHERE j.tenant_id=tenant AND j.id=jid
   AND j.currency=ccy AND j.source_system='kepler.fx.v1' AND j.source_event_id=ref::text||':'||leg
   AND j.reference_id=ref AND j.reversal_of IS NOT DISTINCT FROM original AND j.created_xid=pg_current_xact_id()
   AND j.actor_id=actor AND j.correlation_id=corr AND j.request_id=request)
 OR (SELECT count(*) FROM ledger_lines l WHERE l.tenant_id=tenant AND l.journal_id=jid)<>2
 OR (SELECT count(*) FROM ledger_lines l WHERE l.tenant_id=tenant AND l.journal_id=jid AND l.amount_minor=amount
     AND ((l.account_id=debit AND l.side='debit') OR (l.account_id=credit AND l.side='credit')))<>2
 THEN RAISE EXCEPTION 'missing or invalid paired fx journal' USING ERRCODE='23514'; END IF;
END $$;
CREATE FUNCTION fx_guard_pair() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
DECLARE c fx_conversions%ROWTYPE;
BEGIN
 IF TG_TABLE_NAME='fx_conversions' THEN
  c:=NEW;
  PERFORM fx_check_journal(c.tenant_id,c.source_journal_id,c.id,'source',c.source_currency,c.source_clearing_id,c.source_account_id,c.source_minor,NULL,c.actor_id,c.correlation_id,c.request_id);
  PERFORM fx_check_journal(c.tenant_id,c.target_journal_id,c.id,'target',c.target_currency,c.target_account_id,c.target_clearing_id,c.target_minor,NULL,c.actor_id,c.correlation_id,c.request_id);
 ELSE
  SELECT * INTO STRICT c FROM fx_conversions WHERE tenant_id=NEW.tenant_id AND id=NEW.conversion_id;
  IF NEW.created_at<c.created_at OR NEW.created_at>clock_timestamp()
   OR NOT EXISTS(SELECT 1 FROM service_credentials WHERE tenant_id=NEW.tenant_id AND id=NEW.actor_id AND role='fx_poster')
  THEN RAISE EXCEPTION 'invalid fx reversal actor or time' USING ERRCODE='23514'; END IF;
  PERFORM fx_check_journal(c.tenant_id,NEW.source_journal_id,NEW.id,'source',c.source_currency,c.source_account_id,c.source_clearing_id,c.source_minor,c.source_journal_id,NEW.actor_id,NEW.correlation_id,NEW.request_id);
  PERFORM fx_check_journal(c.tenant_id,NEW.target_journal_id,NEW.id,'target',c.target_currency,c.target_clearing_id,c.target_account_id,c.target_minor,c.target_journal_id,NEW.actor_id,NEW.correlation_id,NEW.request_id);
 END IF;
 RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER fx_conversion_pair AFTER INSERT ON fx_conversions DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION fx_guard_pair();
CREATE CONSTRAINT TRIGGER fx_reversal_pair AFTER INSERT ON fx_reversals DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION fx_guard_pair();

-- Protect the reserved namespace and disallow a generic single-leg reversal.
CREATE FUNCTION fx_guard_linked_journal() RETURNS trigger LANGUAGE plpgsql SET search_path=kepler_payments,pg_catalog AS $$
BEGIN
 IF NEW.source_system='kepler.fx.v1' OR EXISTS(SELECT 1 FROM fx_conversions c WHERE c.tenant_id=NEW.tenant_id AND NEW.reversal_of IN(c.source_journal_id,c.target_journal_id)) THEN
  IF NOT EXISTS(SELECT 1 FROM fx_conversions c WHERE c.tenant_id=NEW.tenant_id AND NEW.id IN(c.source_journal_id,c.target_journal_id))
   AND NOT EXISTS(SELECT 1 FROM fx_reversals r WHERE r.tenant_id=NEW.tenant_id AND NEW.id IN(r.source_journal_id,r.target_journal_id))
  THEN RAISE EXCEPTION 'unlinked or single-leg fx journal' USING ERRCODE='23514'; END IF;
 END IF;
 RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER fx_journal_link AFTER INSERT ON ledger_journals DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION fx_guard_linked_journal();

DO $$ DECLARE t text; BEGIN
 FOREACH t IN ARRAY ARRAY['fx_rates','fx_quotes','fx_clearing_accounts','fx_conversions','fx_reversals'] LOOP
  EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY',t);
  EXECUTE format('CREATE POLICY tenant_isolation ON %I USING (tenant_id=NULLIF(current_setting(''kepler.tenant_id'',true),'''')::uuid) WITH CHECK (tenant_id=NULLIF(current_setting(''kepler.tenant_id'',true),'''')::uuid)',t);
  EXECUTE format('CREATE TRIGGER fx_no_mutation BEFORE UPDATE OR DELETE ON %I FOR EACH ROW EXECUTE FUNCTION ledger_immutable()',t);
  EXECUTE format('CREATE TRIGGER fx_no_truncate BEFORE TRUNCATE ON %I FOR EACH STATEMENT EXECUTE FUNCTION ledger_immutable()',t);
 END LOOP;
END $$;
REVOKE ALL ON fx_rates,fx_quotes,fx_clearing_accounts,fx_conversions,fx_reversals FROM PUBLIC;
SET LOCAL search_path TO DEFAULT;
