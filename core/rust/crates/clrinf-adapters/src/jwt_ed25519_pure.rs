use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
use clrinf_core::{
    auth::{AuthError, AuthResult, Claims, TypedTokenService},
    clock::{Clock, SystemClock},
};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;

const ED25519_OID_AND_SEED_TAG: [u8; 9] = [0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20];
const SPKI_ED25519_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

fn decode_pem_block(pem: &[u8], expected_label: &str) -> AuthResult<Vec<u8>> {
    let text = std::str::from_utf8(pem)
        .map_err(|_| AuthError::Other(format!("PEM for {expected_label} is not valid UTF-8")))?;
    let begin_marker = format!("-----BEGIN {expected_label}-----");
    let end_marker = format!("-----END {expected_label}-----");
    let start = text
        .find(&begin_marker)
        .ok_or_else(|| AuthError::Other(format!("Missing '{begin_marker}' header")))?;
    let after_begin = start + begin_marker.len();
    let end = text[after_begin..]
        .find(&end_marker)
        .ok_or_else(|| AuthError::Other(format!("Missing '{end_marker}' footer")))?;
    let b64: String = text[after_begin..after_begin + end]
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    STANDARD
        .decode(b64.as_bytes())
        .map_err(|e| AuthError::Other(format!("Invalid PEM base64 payload: {e}")))
}

fn extract_seed_from_pkcs8_der(der: &[u8]) -> AuthResult<[u8; 32]> {
    let pos = der
        .windows(ED25519_OID_AND_SEED_TAG.len())
        .position(|w| w == ED25519_OID_AND_SEED_TAG)
        .ok_or_else(|| AuthError::Other("Invalid Ed25519 PKCS#8 DER key".into()))?;
    let seed_start = pos + ED25519_OID_AND_SEED_TAG.len();
    let slice = der
        .get(seed_start..seed_start + 32)
        .ok_or_else(|| AuthError::Other("Truncated Ed25519 PKCS#8 seed".into()))?;
    let mut seed = [0u8; 32];
    seed.copy_from_slice(slice);
    Ok(seed)
}

fn extract_public_from_spki_der(der: &[u8]) -> AuthResult<[u8; 32]> {
    if der.len() == SPKI_ED25519_PREFIX.len() + 32 && der.starts_with(&SPKI_ED25519_PREFIX) {
        let mut pub_key = [0u8; 32];
        pub_key.copy_from_slice(&der[SPKI_ED25519_PREFIX.len()..]);
        Ok(pub_key)
    } else {
        Err(AuthError::Other(
            "Invalid Ed25519 SPKI DER public key".into(),
        ))
    }
}

/// Pure-Rust Ed25519 (`EdDSA`) JWT issuer and verifier powered by `ed25519-dalek` (zero `ring` or
/// `jsonwebtoken` dependency). Supports [`Clock`] injection and implements [`TypedTokenService<C>`].
#[derive(Clone)]
pub struct PureEd25519TokenService<C = Claims> {
    signing_key: Option<SigningKey>,
    verifying_key: VerifyingKey,
    kid: Option<String>,
    leeway_secs: u64,
    issuer: Option<String>,
    audience: Option<String>,
    clock: Arc<dyn Clock>,
    _claims: PhantomData<fn() -> C>,
}

impl<C> PureEd25519TokenService<C> {
    /// Creates a signing and verifying service from a 32-byte raw Ed25519 seed.
    pub fn from_seed(seed: &[u8; 32]) -> AuthResult<Self> {
        let signing_key = SigningKey::from_bytes(seed);
        let verifying_key = signing_key.verifying_key();
        Ok(Self {
            signing_key: Some(signing_key),
            verifying_key,
            kid: None,
            leeway_secs: 60,
            issuer: None,
            audience: None,
            clock: Arc::new(SystemClock),
            _claims: PhantomData,
        })
    }

    /// Creates a verification-only service from a raw 32-byte Ed25519 public key.
    pub fn from_public_der(raw_public_key_32: &[u8]) -> AuthResult<Self> {
        let bytes: [u8; 32] = raw_public_key_32.try_into().map_err(|_| {
            AuthError::Other(format!(
                "Ed25519 public key must be 32 bytes, got {}",
                raw_public_key_32.len()
            ))
        })?;
        let verifying_key = VerifyingKey::from_bytes(&bytes)
            .map_err(|e| AuthError::Other(format!("Invalid Ed25519 public key: {e}")))?;
        Ok(Self {
            signing_key: None,
            verifying_key,
            kid: None,
            leeway_secs: 60,
            issuer: None,
            audience: None,
            clock: Arc::new(SystemClock),
            _claims: PhantomData,
        })
    }

    /// Creates a signing and verifying service from a PKCS#8 (v1 or v2) Ed25519 DER key.
    pub fn from_pkcs8_der(pkcs8_der: &[u8]) -> AuthResult<Self> {
        let seed = extract_seed_from_pkcs8_der(pkcs8_der)?;
        Self::from_seed(&seed)
    }

    /// Creates a signing and verifying service from PKCS#8 private PEM and SPKI public PEM bytes.
    pub fn from_pem(private_pkcs8_pem: &[u8], public_spki_pem: &[u8]) -> AuthResult<Self> {
        let priv_der = decode_pem_block(private_pkcs8_pem, "PRIVATE KEY")?;
        let pub_der = decode_pem_block(public_spki_pem, "PUBLIC KEY")?;
        let expected_pub = extract_public_from_spki_der(&pub_der)?;
        let service = Self::from_pkcs8_der(&priv_der)?;
        if service.verifying_key.to_bytes() != expected_pub {
            return Err(AuthError::Other(
                "Ed25519 private key does not match provided public PEM".into(),
            ));
        }
        Ok(service)
    }

    /// Creates a verification-only service from SPKI public PEM bytes.
    pub fn from_public_pem(public_spki_pem: &[u8]) -> AuthResult<Self> {
        let pub_der = decode_pem_block(public_spki_pem, "PUBLIC KEY")?;
        let raw_pub = extract_public_from_spki_der(&pub_der)?;
        Self::from_public_der(&raw_pub)
    }

    /// Generates an ephemeral in-memory Ed25519 key pair using OS randomness.
    pub fn generate_ephemeral() -> AuthResult<Self> {
        let mut seed = [0u8; 32];
        getrandom::getrandom(&mut seed)
            .map_err(|e| AuthError::Other(format!("Failed to sample Ed25519 entropy: {e}")))?;
        Self::from_seed(&seed)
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

    /// Returns the raw 32-byte Ed25519 public key.
    pub fn public_key_der(&self) -> &[u8; 32] {
        self.verifying_key.as_bytes()
    }

    pub fn issue_claims(&self, claims: &C) -> AuthResult<String>
    where
        C: Serialize,
    {
        let signing_key = self
            .signing_key
            .as_ref()
            .ok_or_else(|| AuthError::Other("Ed25519 service configured as verify-only".into()))?;
        let header_json = match &self.kid {
            Some(kid) => json!({ "alg": "EdDSA", "typ": "JWT", "kid": kid }),
            None => json!({ "alg": "EdDSA", "typ": "JWT" }),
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
        let signature = signing_key.sign(signing_input.as_bytes());
        Ok(format!(
            "{signing_input}.{}",
            URL_SAFE_NO_PAD.encode(signature.to_bytes())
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
        if header_val.get("alg").and_then(Value::as_str) != Some("EdDSA") {
            return Err(AuthError::InvalidToken(
                "Unsupported JWT algorithm; expected EdDSA".into(),
            ));
        }

        let sig_raw = URL_SAFE_NO_PAD
            .decode(sig_b64.as_bytes())
            .map_err(|e| AuthError::InvalidToken(format!("Invalid JWT signature encoding: {e}")))?;
        let sig_bytes: [u8; 64] = sig_raw
            .try_into()
            .map_err(|_| AuthError::InvalidToken("Invalid Ed25519 signature length".into()))?;
        let signature = Signature::from_bytes(&sig_bytes);

        let signing_input_len = header_b64.len() + 1 + payload_b64.len();
        let signing_input = &token.as_bytes()[..signing_input_len];
        self.verifying_key
            .verify_strict(signing_input, &signature)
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

impl<C> TypedTokenService<C> for PureEd25519TokenService<C>
where
    C: DeserializeOwned + Send + Sync + 'static,
{
    fn verify_claims(
        &self,
        token: &str,
    ) -> Pin<Box<dyn Future<Output = AuthResult<C>> + Send + '_>> {
        let result = self.verify_claims_sync(token);
        Box::pin(async move { result })
    }
}
