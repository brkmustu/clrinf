use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use clrinf_core::{
    auth::{AuthError, AuthResult, Claims, TypedTokenService},
    clock::{Clock, SystemClock},
};
use hmac::{Hmac, Mac};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};
use sha2::Sha256;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;
use zeroize_guard::SecretBytes;

type HmacSha256 = Hmac<Sha256>;

mod zeroize_guard {
    #[derive(Clone)]
    pub struct SecretBytes(Vec<u8>);

    impl SecretBytes {
        pub fn new(bytes: Vec<u8>) -> Self {
            Self(bytes)
        }

        pub fn as_slice(&self) -> &[u8] {
            &self.0
        }
    }

    impl Drop for SecretBytes {
        fn drop(&mut self) {
            for b in &mut self.0 {
                // Volatile write prevents dead-store elimination on drop without requiring `zeroize`.
                unsafe { std::ptr::write_volatile(b, 0) };
            }
            std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
        }
    }
}

/// Pure-Rust HMAC-SHA256 (`HS256`) JWT issuer and verifier powered by `hmac` + `sha2` (zero `ring`
/// or `jsonwebtoken` dependency). Supports [`Clock`] injection and implements [`TypedTokenService<C>`].
#[derive(Clone)]
pub struct PureHs256TokenService<C = Claims> {
    secret: SecretBytes,
    kid: Option<String>,
    leeway_secs: u64,
    issuer: Option<String>,
    audience: Option<String>,
    clock: Arc<dyn Clock>,
    _claims: PhantomData<fn() -> C>,
}

impl<C> PureHs256TokenService<C> {
    /// Creates an `HS256` signing and verifying service from a shared secret.
    pub fn from_secret(secret: impl AsRef<[u8]>) -> AuthResult<Self> {
        let raw = secret.as_ref();
        if raw.is_empty() {
            return Err(AuthError::Other("HS256 secret must not be empty".into()));
        }
        Ok(Self {
            secret: SecretBytes::new(raw.to_vec()),
            kid: None,
            leeway_secs: 60,
            issuer: None,
            audience: None,
            clock: Arc::new(SystemClock),
            _claims: PhantomData,
        })
    }

    pub fn with_kid(mut self, kid: impl Into<String>) -> Self {
        self.kid = Some(kid.into());
        self
    }

    pub fn with_leeway(mut self, leeway_secs: u64) -> Self {
        self.leeway_secs = leeway_secs;
        self
    }

    pub fn with_issuer<S: Into<String>>(mut self, issuer: S) -> Self {
        self.issuer = Some(issuer.into());
        self
    }

    pub fn with_audience<S: Into<String>>(mut self, audience: S) -> Self {
        self.audience = Some(audience.into());
        self
    }

    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    pub fn issue_claims(&self, claims: &C) -> AuthResult<String>
    where
        C: Serialize,
    {
        let header_json = match &self.kid {
            Some(kid) => json!({ "alg": "HS256", "typ": "JWT", "kid": kid }),
            None => json!({ "alg": "HS256", "typ": "JWT" }),
        };
        let header_bytes = serde_json::to_vec(&header_json)
            .map_err(|e| AuthError::Other(format!("Failed to encode JWT header: {e}")))?;
        let payload_bytes = serde_json::to_vec(claims)
            .map_err(|e| AuthError::Other(format!("Failed to encode JWT claims: {e}")))?;
        let signing_input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header_bytes),
            URL_SAFE_NO_PAD.encode(payload_bytes)
        );
        let mut mac = HmacSha256::new_from_slice(self.secret.as_slice())
            .map_err(|e| AuthError::Other(format!("Invalid HS256 secret: {e}")))?;
        mac.update(signing_input.as_bytes());
        let signature = mac.finalize().into_bytes();
        Ok(format!(
            "{signing_input}.{}",
            URL_SAFE_NO_PAD.encode(signature)
        ))
    }

    pub fn verify_claims_sync(&self, token: &str) -> AuthResult<C>
    where
        C: DeserializeOwned,
    {
        let mut parts = token.split('.');
        let header_b64 = parts
            .next()
            .ok_or_else(|| AuthError::InvalidToken("Malformed JWT header".into()))?;
        let payload_b64 = parts
            .next()
            .ok_or_else(|| AuthError::InvalidToken("Malformed JWT payload".into()))?;
        let sig_b64 = parts
            .next()
            .ok_or_else(|| AuthError::InvalidToken("Malformed JWT signature".into()))?;
        if parts.next().is_some() {
            return Err(AuthError::InvalidToken(
                "Unexpected extra JWT segments".into(),
            ));
        }

        let header_raw = URL_SAFE_NO_PAD
            .decode(header_b64.as_bytes())
            .map_err(|e| AuthError::InvalidToken(format!("Invalid JWT header encoding: {e}")))?;
        let header_val: Value = serde_json::from_slice(&header_raw)
            .map_err(|e| AuthError::InvalidToken(format!("Invalid JWT header JSON: {e}")))?;
        if header_val.get("alg").and_then(Value::as_str) != Some("HS256") {
            return Err(AuthError::InvalidToken(
                "Unsupported JWT algorithm; expected HS256".into(),
            ));
        }

        let sig_raw = URL_SAFE_NO_PAD
            .decode(sig_b64.as_bytes())
            .map_err(|e| AuthError::InvalidToken(format!("Invalid JWT signature encoding: {e}")))?;
        let signing_input_len = header_b64.len() + 1 + payload_b64.len();
        let signing_input = &token.as_bytes()[..signing_input_len];
        let mut mac = HmacSha256::new_from_slice(self.secret.as_slice())
            .map_err(|e| AuthError::Other(format!("Invalid HS256 secret: {e}")))?;
        mac.update(signing_input);
        mac.verify_slice(&sig_raw)
            .map_err(|e| AuthError::InvalidToken(format!("Invalid JWT signature: {e}")))?;

        let payload_raw = URL_SAFE_NO_PAD
            .decode(payload_b64.as_bytes())
            .map_err(|e| AuthError::InvalidToken(format!("Invalid JWT payload encoding: {e}")))?;
        let payload_val: Value = serde_json::from_slice(&payload_raw)
            .map_err(|e| AuthError::InvalidToken(format!("Invalid JWT claims JSON: {e}")))?;

        let now_secs = self.clock.now_secs();
        let leeway = i64::try_from(self.leeway_secs).unwrap_or(i64::MAX);

        let exp = payload_val
            .get("exp")
            .and_then(Value::as_i64)
            .ok_or_else(|| AuthError::InvalidToken("Missing numeric 'exp' claim".into()))?;
        if now_secs > exp.saturating_add(leeway) {
            return Err(AuthError::TokenExpired);
        }

        if let Some(nbf) = payload_val.get("nbf").and_then(Value::as_i64) {
            if now_secs.saturating_add(leeway) < nbf {
                return Err(AuthError::InvalidToken("Token not yet valid (nbf)".into()));
            }
        }

        if let Some(expected_iss) = &self.issuer {
            let actual_iss = payload_val.get("iss").and_then(Value::as_str);
            if actual_iss != Some(expected_iss.as_str()) {
                return Err(AuthError::InvalidToken("Invalid token issuer".into()));
            }
        }

        if let Some(expected_aud) = &self.audience {
            let matches_aud = match payload_val.get("aud") {
                Some(Value::String(s)) => s == expected_aud,
                Some(Value::Array(arr)) => arr
                    .iter()
                    .any(|v| v.as_str() == Some(expected_aud.as_str())),
                _ => false,
            };
            if !matches_aud {
                return Err(AuthError::InvalidToken("Invalid token audience".into()));
            }
        }

        serde_json::from_slice::<C>(&payload_raw)
            .map_err(|e| AuthError::InvalidToken(format!("Failed to decode typed claims: {e}")))
    }
}

impl<C> TypedTokenService<C> for PureHs256TokenService<C>
where
    C: DeserializeOwned + Send + Sync + 'static,
{
    fn verify_claims(
        &self,
        token: &str,
    ) -> Pin<Box<dyn Future<Output = AuthResult<C>> + Send + '_>> {
        let token = token.to_owned();
        Box::pin(async move { self.verify_claims_sync(&token) })
    }
}
