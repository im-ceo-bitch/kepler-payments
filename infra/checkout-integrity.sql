\set ON_ERROR_STOP on
DO $$
BEGIN
 IF EXISTS(SELECT 1 FROM kepler_payments.checkout_sessions a JOIN kepler_payments.checkout_sessions b
  ON a.tenant_id=b.tenant_id AND a.intent_id=b.intent_id AND a.id<b.id
  WHERE a.created_at<b.expires_at AND b.created_at<a.expires_at) THEN
  RAISE EXCEPTION 'overlapping checkout sessions';
 END IF;
 IF EXISTS(SELECT 1 FROM kepler_payments.checkout_sessions s JOIN kepler_payments.payment_intents p
  ON (s.tenant_id,s.intent_id)=(p.tenant_id,p.id)
  WHERE (s.currency,s.amount_minor) IS DISTINCT FROM (p.currency,p.amount_minor)
  OR s.expires_at<>s.created_at+interval '15 minutes') THEN
  RAISE EXCEPTION 'checkout monetary identity or expiry mismatch';
 END IF;
END $$;
