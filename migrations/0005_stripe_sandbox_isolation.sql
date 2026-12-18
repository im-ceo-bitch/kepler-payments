-- Stripe sandbox merchant identity cannot be reused by another route or organization.
-- Keep the existing registry immutable. If data conflicts, abort migration, never reassign a route.
ALTER TABLE kepler_payments.provider_routes
    ADD CONSTRAINT stripe_sandbox_route_identity CHECK (
        manifest->>'adapter' IS DISTINCT FROM 'stripe-sandbox-v1'
        OR ((manifest->>'environment' = 'sandbox') IS TRUE AND account_ref ~ '^acct_[A-Za-z0-9_]+$')
    );

CREATE UNIQUE INDEX stripe_sandbox_account_unique
    ON kepler_payments.provider_routes (account_ref)
    WHERE manifest->>'adapter' = 'stripe-sandbox-v1';
