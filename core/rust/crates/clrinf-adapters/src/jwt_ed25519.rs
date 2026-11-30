use clrinf_core::auth::{AuthError, AuthResult, Claims, TypedTokenService};
use jsonwebtoken::{
    Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode, errors::ErrorKind,
};
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde::{Serialize, de::DeserializeOwned};
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;

const PKCS8_V1_ED25519_PREFIX: [u8; 16] = [
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
];

/// EdDSA (`Ed25519`) JWT issuer and verifier implementing [`TypedTokenService<C>`] (compatible
/// with both [`crate::auth_middleware`] for [`Claims`] and [`crate::typed_auth_middleware`] for
/// custom claims).
#[derive(Clone)]
pub struct Ed25519TokenService<C = Claims> {
    encoding_key: Option<EncodingKey>,
    decoding_key: DecodingKey,
    public_key_der: Option<Vec<u8>>,
    validation: Validation,
    kid: Option<String>,
    _claims: PhantomData<fn() -> C>,
}

impl<C> Ed25519TokenService<C> {
    fn base_validation() -> Validation {
        Validation::new(Algorithm::EdDSA)
    }

    /// Creates a signing and verifying service from PKCS#8 private PEM and SPKI public PEM bytes.
    pub fn from_pem(private_pkcs8_pem: &[u8], public_spki_pem: &[u8]) -> AuthResult<Self> {
        let encoding_key = EncodingKey::from_ed_pem(private_pkcs8_pem)
            .map_err(|e| AuthError::Other(format!("Invalid Ed25519 private PEM: {e}")))?;
        let decoding_key = DecodingKey::from_ed_pem(public_spki_pem)
            .map_err(|e| AuthError::Other(format!("Invalid Ed25519 public PEM: {e}")))?;
        Ok(Self {
            encoding_key: Some(encoding_key),
            decoding_key,
            public_key_der: None,
            validation: Self::base_validation(),
            kid: None,
            _claims: PhantomData,
        })
    }

    /// Creates a verification-only service from SPKI public PEM bytes.
    pub fn from_public_pem(public_spki_pem: &[u8]) -> AuthResult<Self> {
        let decoding_key = DecodingKey::from_ed_pem(public_spki_pem)
            .map_err(|e| AuthError::Other(format!("Invalid Ed25519 public PEM: {e}")))?;
        Ok(Self {
            encoding_key: None,
            decoding_key,
            public_key_der: None,
            validation: Self::base_validation(),
            kid: None,
            _claims: PhantomData,
        })
    }

    /// Creates a signing and verifying service from a PKCS#8 (v1 or v2) Ed25519 DER private key.
    pub fn from_pkcs8_der(pkcs8_der: &[u8]) -> AuthResult<Self> {
        let key_pair = Ed25519KeyPair::from_pkcs8_maybe_unchecked(pkcs8_der)
            .map_err(|e| AuthError::Other(format!("Invalid Ed25519 PKCS#8 DER key: {e}")))?;
        let public_bytes = key_pair.public_key().as_ref().to_vec();
        let encoding_key = EncodingKey::from_ed_der(pkcs8_der);
        let decoding_key = DecodingKey::from_ed_der(&public_bytes);
        Ok(Self {
            encoding_key: Some(encoding_key),
            decoding_key,
            public_key_der: Some(public_bytes),
            validation: Self::base_validation(),
            kid: None,
            _claims: PhantomData,
        })
    }

    /// Creates a verification-only service from a raw 32-byte Ed25519 public key.
    pub fn from_public_der(raw_public_key_32: &[u8]) -> AuthResult<Self> {
        if raw_public_key_32.len() != 32 {
            return Err(AuthError::Other(format!(
                "Ed25519 public key must be 32 bytes, got {}",
                raw_public_key_32.len()
            )));
        }
        let decoding_key = DecodingKey::from_ed_der(raw_public_key_32);
        Ok(Self {
            encoding_key: None,
            decoding_key,
            public_key_der: Some(raw_public_key_32.to_vec()),
            validation: Self::base_validation(),
            kid: None,
            _claims: PhantomData,
        })
    }

    /// Creates a signing and verifying service from a 32-byte raw Ed25519 seed.
    pub fn from_seed(seed: &[u8; 32]) -> AuthResult<Self> {
        let mut pkcs8 = Vec::with_capacity(PKCS8_V1_ED25519_PREFIX.len() + seed.len());
        pkcs8.extend_from_slice(&PKCS8_V1_ED25519_PREFIX);
        pkcs8.extend_from_slice(seed);
        Self::from_pkcs8_der(&pkcs8)
    }

    /// Generates a fresh in-memory Ed25519 key pair (useful for tests or ephemeral issuers).
    pub fn generate_ephemeral() -> AuthResult<Self> {
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng)
            .map_err(|_| AuthError::Other("Failed to generate Ed25519 key pair".into()))?;
        Self::from_pkcs8_der(pkcs8.as_ref())
    }

    pub fn with_kid(mut self, kid: impl Into<String>) -> Self {
        self.kid = Some(kid.into());
        self
    }

    pub fn with_leeway(mut self, leeway_secs: u64) -> Self {
        self.validation.leeway = leeway_secs;
        self
    }

    pub fn with_issuer<S: ToString>(mut self, issuer: S) -> Self {
        self.validation.set_issuer(&[issuer]);
        self
    }

    pub fn with_audience<S: ToString>(mut self, audience: S) -> Self {
        self.validation.set_audience(&[audience]);
        self
    }

    /// Returns the raw 32-byte Ed25519 public key when initialized from DER/seed/ephemeral keys.
    pub fn public_key_der(&self) -> Option<&[u8]> {
        self.public_key_der.as_deref()
    }

    pub fn issue_claims(&self, claims: &C) -> AuthResult<String>
    where
        C: Serialize,
    {
        let encoding = self
            .encoding_key
            .as_ref()
            .ok_or_else(|| AuthError::Other("Ed25519 service configured as verify-only".into()))?;
        let mut header = Header::new(Algorithm::EdDSA);
        header.kid = self.kid.clone();
        encode(&header, claims, encoding)
            .map_err(|e| AuthError::Other(format!("Failed to sign Ed25519 JWT: {e}")))
    }

    pub fn verify_claims_sync(&self, token: &str) -> AuthResult<C>
    where
        C: DeserializeOwned,
    {
        decode::<C>(token, &self.decoding_key, &self.validation)
            .map(|data| data.claims)
            .map_err(|err| match err.kind() {
                ErrorKind::ExpiredSignature => AuthError::TokenExpired,
                _ => AuthError::InvalidToken(err.to_string()),
            })
    }
}

impl<C> TypedTokenService<C> for Ed25519TokenService<C>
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
