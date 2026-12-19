use kepler_payments_domain::Role;
use rand::{rngs::OsRng, RngCore};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use subtle::ConstantTimeEq;
use uuid::Uuid;

#[derive(Clone, Copy)]
pub struct Principal {
    pub actor_id: Uuid,
    pub tenant_id: Uuid,
    pub role: Role,
}
#[derive(Debug)]
pub enum AuthError {
    Invalid,
    Database,
}

pub fn issue_secret(id: Uuid) -> (String, [u8; 32]) {
    let mut secret = [0u8; 32];
    OsRng.fill_bytes(&mut secret);
    let digest: [u8; 32] = Sha256::digest(secret).into();
    (format!("kp_{id}.{}", hex::encode(secret)), digest)
}
fn parse_token(token: &str) -> Option<(Uuid, [u8; 32])> {
    let (id, encoded) = token.strip_prefix("kp_")?.split_once('.')?;
    if id.len() != 36 || encoded.len() != 64 {
        return None;
    }
    let id = Uuid::parse_str(id).ok()?;
    let mut secret = [0u8; 32];
    hex::decode_to_slice(encoded, &mut secret).ok()?;
    Some((id, Sha256::digest(secret).into()))
}
#[derive(sqlx::FromRow)]
struct Credential {
    tenant_id: Uuid,
    role: String,
    secret_digest: Vec<u8>,
}

pub async fn authenticate(pool: &PgPool, token: &str) -> Result<Principal, AuthError> {
    let (actor_id, digest) = parse_token(token).ok_or(AuthError::Invalid)?;
    let row = sqlx::query_as::<_, Credential>(
        "SELECT c.tenant_id, c.role, c.secret_digest FROM kepler_payments.service_credentials c JOIN kepler_payments.tenants t ON t.id=c.tenant_id WHERE c.id=$1 AND c.revoked_at IS NULL AND c.expires_at > clock_timestamp() AND t.enabled"
    ).bind(actor_id).fetch_optional(pool).await.map_err(|_| AuthError::Database)?.ok_or(AuthError::Invalid)?;
    if !bool::from(row.secret_digest.as_slice().ct_eq(digest.as_slice())) {
        return Err(AuthError::Invalid);
    }
    let role = Role::parse(&row.role).ok_or(AuthError::Invalid)?;
    Ok(Principal {
        actor_id,
        tenant_id: row.tenant_id,
        role,
    })
}

/// Authenticated fixed-minute limit. Database clock and row locking make it consistent across replicas.
/// Invalid tokens and unauthenticated health checks must also be protected by edge rate limits.
pub async fn consume_request_budget(pool: &PgPool, p: Principal) -> Result<bool, AuthError> {
    let mut tx = pool.begin().await.map_err(|_| AuthError::Database)?;
    sqlx::query("SET LOCAL statement_timeout='5s'")
        .execute(&mut *tx)
        .await
        .map_err(|_| AuthError::Database)?;
    sqlx::query(
        "SELECT set_config('kepler.tenant_id',$1,true),set_config('kepler.rate_actor_id',$2,true)",
    )
    .bind(p.tenant_id.to_string())
    .bind(p.actor_id.to_string())
    .execute(&mut *tx)
    .await
    .map_err(|_| AuthError::Database)?;
    let affected=sqlx::query("INSERT INTO kepler_payments.request_rate_buckets AS b(tenant_id,actor_id,minute_at,used) VALUES($1,$2,date_trunc('minute',clock_timestamp()),1) ON CONFLICT(tenant_id,actor_id) DO UPDATE SET minute_at=greatest(b.minute_at,excluded.minute_at),used=CASE WHEN excluded.minute_at>b.minute_at THEN 1 ELSE b.used+1 END WHERE excluded.minute_at>b.minute_at OR b.used<600").bind(p.tenant_id).bind(p.actor_id).execute(&mut *tx).await.map_err(|_|AuthError::Database)?.rows_affected();
    tx.commit().await.map_err(|_| AuthError::Database)?;
    Ok(affected == 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn token_roundtrip() {
        let id = Uuid::new_v4();
        let (token, digest) = issue_secret(id);
        assert_eq!(parse_token(&token), Some((id, digest)));
        assert!(parse_token("kp_invalid.abc").is_none());
        assert!(parse_token(&format!("{token}x")).is_none());
    }
}
