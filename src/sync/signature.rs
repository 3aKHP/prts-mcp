//! Algorithm-agile detached release signature verifier and pinned keyring.
//!
//! Implements the consumer verification kernel specified by ADR-0031:
//! - Neutral `.sig` asset naming independent of concrete signature algorithms.
//! - Embedded official keyring (`contracts/trusted-keys.json`) with strong
//!   `keyId` <-> embedded key material binding and explicit `algorithm` dispatch.
//! - Fail-closed verification of prehashed Minisign (`ED`, BLAKE2b-512 + Ed25519)
//!   signatures with strict `trusted comment` `tag` / `file` context binding.

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use blake2::{Blake2b512, Digest};
use ring::signature::{UnparsedPublicKey, ED25519};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::fmt;
use thiserror::Error;

/// Schema version required for JSON keyring contracts (`contracts/trusted-keys.json`).
pub const TRUSTED_KEYS_SCHEMA: &str = "prts-mcp-trusted-keys/v1";

/// Maximum accepted byte length of a detached `.sig` envelope (16 KiB).
pub const MAX_SIGNATURE_BYTES: usize = 16 * 1024;

/// Maximum accepted byte length of an individual comment line inside a `.sig` or `.pub` file.
pub const MAX_COMMENT_BYTES: usize = 8 * 1024;

/// Algorithm-neutral detached signature asset suffix.
pub const SIGNATURE_SUFFIX: &str = ".sig";

const OFFICIAL_TRUSTED_KEYS_JSON: &str = include_str!("../../contracts/trusted-keys.json");

const UNTRUSTED_COMMENT_PREFIX: &str = "untrusted comment: ";
const TRUSTED_COMMENT_PREFIX: &str = "trusted comment: ";
const PUBKEY_COMMENT_PREFIX: &str = "untrusted comment:";

const MINISIGN_PUBKEY_ALG: &[u8; 2] = b"Ed";
const MINISIGN_SIG_ALG_PREHASHED: &[u8; 2] = b"ED";
const MINISIGN_SIG_ALG_LEGACY: &[u8; 2] = b"Ed";

const MINISIGN_PUBKEY_LEN: usize = 2 + 8 + 32;
const MINISIGN_SIG_LEN: usize = 2 + 8 + 64;
const ED25519_SIG_LEN: usize = 64;

/// Return the algorithm-neutral detached signature asset name for a release asset.
pub fn signature_asset_name(asset: &str) -> String {
    format!("{asset}{SIGNATURE_SUFFIX}")
}

/// Supported release signature algorithms.
///
/// Additional post-quantum or hybrid variants (such as `SlhDsa`, `MlDsa65`, or
/// `Hybrid*`) can be added here while keeping the `.sig` asset contract stable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SignatureAlgorithm {
    /// Standard Minisign prehashed Ed25519 (`ED`: BLAKE2b-512 + Ed25519).
    MinisignEd25519,
}

impl SignatureAlgorithm {
    /// Canonical wire/contract identifier for this algorithm.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MinisignEd25519 => "minisign-ed25519",
        }
    }

    /// Parse a canonical algorithm identifier, rejecting unknown values.
    pub fn parse(raw: &str) -> Result<Self, SignatureError> {
        match raw {
            "minisign-ed25519" => Ok(Self::MinisignEd25519),
            other => Err(SignatureError::UnsupportedAlgorithm {
                algorithm: other.to_string(),
            }),
        }
    }
}

impl fmt::Display for SignatureAlgorithm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Operational role of a trusted signing key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyRole {
    /// Automated CI release signing key (`ci-auto`).
    CiAuto,
    /// Maintainer offline cold-backup key (`maintainer-cold`).
    MaintainerCold,
    /// Deployer-configured custom data source key (`custom`).
    Custom,
}

impl KeyRole {
    /// Canonical wire/contract identifier for this role.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CiAuto => "ci-auto",
            Self::MaintainerCold => "maintainer-cold",
            Self::Custom => "custom",
        }
    }

    fn parse(raw: &str) -> Result<Self, SignatureError> {
        match raw {
            "ci-auto" => Ok(Self::CiAuto),
            "maintainer-cold" => Ok(Self::MaintainerCold),
            "custom" => Ok(Self::Custom),
            other => Err(SignatureError::InvalidKeyring(format!(
                "unknown key role: {other:?}"
            ))),
        }
    }
}

impl fmt::Display for KeyRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Lifecycle status of a key entry inside a keyring.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyStatus {
    /// Key is currently accepted for signature verification.
    Active,
    /// Key has been revoked and must be rejected fail-closed.
    Revoked,
}

impl KeyStatus {
    /// Canonical wire/contract identifier for this status.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Revoked => "revoked",
        }
    }

    fn parse(raw: &str) -> Result<Self, SignatureError> {
        match raw {
            "active" => Ok(Self::Active),
            "revoked" => Ok(Self::Revoked),
            other => Err(SignatureError::InvalidKeyring(format!(
                "unknown key status: {other:?}"
            ))),
        }
    }
}

impl fmt::Display for KeyStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum KeyMaterial {
    Ed25519([u8; 32]),
}

/// A single validated signing key entry pinned in a [`Keyring`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedKey {
    pub label: String,
    pub key_id: String,
    pub algorithm: SignatureAlgorithm,
    pub role: KeyRole,
    pub status: KeyStatus,
    material: KeyMaterial,
}

/// Validated collection of trusted (and optionally revoked) release signing keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keyring {
    keys: Vec<TrustedKey>,
}

/// Release signature verification policy for a configured data source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignaturePolicy {
    /// Fail-closed detached signature verification using a pinned keyring.
    Required(Keyring),
    /// Custom source without a configured public key: retains TLS + SHA-256 only.
    DisabledCustomSource,
}

impl SignaturePolicy {
    /// Resolve the signature verification policy for a data source and optional
    /// `PRTS_DATA_SOURCE_PUBKEY` specification.
    ///
    /// - Default source (`is_default_source == true`): always enforces the built-in
    ///   official keyring and rejects any non-empty `custom_pubkey` override.
    /// - Custom source (`is_default_source == false`): enforces `custom_pubkey` when
    ///   configured, or disables signature verification when unset/empty.
    pub fn resolve(is_default_source: bool, custom_pubkey: Option<&str>) -> Result<Self, String> {
        let custom_pubkey = custom_pubkey.map(str::trim).filter(|s| !s.is_empty());
        if is_default_source {
            if custom_pubkey.is_some() {
                return Err(
                    "PRTS_DATA_SOURCE_PUBKEY cannot be set for the default data source; the built-in official keyring is always enforced"
                        .into(),
                );
            }
            let keyring = Keyring::official()
                .map_err(|err| format!("failed to load built-in official keyring: {err}"))?;
            Ok(Self::Required(keyring))
        } else if let Some(spec) = custom_pubkey {
            let keyring = Keyring::from_custom_pubkey(spec)
                .map_err(|err| format!("PRTS_DATA_SOURCE_PUBKEY 无效: {err}"))?;
            Ok(Self::Required(keyring))
        } else {
            Ok(Self::DisabledCustomSource)
        }
    }

    /// Return the embedded official policy for the default data source.
    pub fn official() -> Result<Self, SignatureError> {
        Keyring::official().map(Self::Required)
    }

    /// Return the pinned keyring when signature verification is enforced.
    pub fn keyring(&self) -> Option<&Keyring> {
        match self {
            Self::Required(keyring) => Some(keyring),
            Self::DisabledCustomSource => None,
        }
    }

    /// Whether detached release signature verification is enforced.
    pub fn is_required(&self) -> bool {
        matches!(self, Self::Required(_))
    }
}

/// Expected release context that a signature's `trusted comment` must bind to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifyContext<'a> {
    pub expected_tag: &'a str,
    pub expected_file: &'a str,
}

/// Metadata returned when a detached signature passes full cryptographic and context checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedSignature {
    pub key_id: String,
    pub key_label: String,
    pub algorithm: SignatureAlgorithm,
    pub trusted_comment: String,
}

/// Errors returned by keyring loading and detached signature verification.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SignatureError {
    #[error("signature exceeds maximum size ({actual} bytes > {max} bytes)")]
    SignatureTooLarge { actual: usize, max: usize },

    #[error("signature is not valid UTF-8")]
    InvalidUtf8,

    #[error("invalid signature format: {0}")]
    InvalidFormat(String),

    #[error("unsupported signature algorithm: {algorithm}")]
    UnsupportedAlgorithm { algorithm: String },

    #[error("unknown signing keyId: {key_id}")]
    UnknownKey { key_id: String },

    #[error("signing key {key_id} ({key_label}) has been revoked")]
    RevokedKey { key_id: String, key_label: String },

    #[error(
        "algorithm mismatch for key {key_id}: keyring expects {expected}, signature uses {actual}"
    )]
    AlgorithmMismatch {
        key_id: String,
        expected: SignatureAlgorithm,
        actual: SignatureAlgorithm,
    },

    #[error("invalid trusted comment: {0}")]
    InvalidTrustedComment(String),

    #[error("trusted comment is missing required field: {field}")]
    MissingTrustedCommentField { field: &'static str },

    #[error("trusted comment contains duplicate key: {key}")]
    DuplicateTrustedCommentKey { key: String },

    #[error("trusted comment tag mismatch: expected {expected:?}, got {actual:?}")]
    TagMismatch { expected: String, actual: String },

    #[error("trusted comment file mismatch: expected {expected:?}, got {actual:?}")]
    FileMismatch { expected: String, actual: String },

    #[error("main signature verification failed for key {key_id}")]
    InvalidMainSignature { key_id: String },

    #[error("global signature verification failed for key {key_id}")]
    InvalidGlobalSignature { key_id: String },

    #[error("invalid trusted keyring: {0}")]
    InvalidKeyring(String),

    #[error("invalid public key: {0}")]
    InvalidPublicKey(String),

    #[error("keyId mismatch: declared {declared}, embedded keynum derives {derived}")]
    KeyIdMismatch { declared: String, derived: String },
}

impl SignatureError {
    /// Return a log- and error-safe summary containing only fixed reasons and
    /// validated key IDs (never raw signature bytes, URLs, or untrusted text).
    pub fn redacted_summary(&self) -> String {
        match self {
            Self::SignatureTooLarge { actual, max } => {
                format!("signature exceeds maximum size ({actual} > {max} bytes)")
            }
            Self::InvalidUtf8 => "signature is not valid UTF-8".into(),
            Self::InvalidFormat(_) => "invalid signature format".into(),
            Self::UnsupportedAlgorithm { .. } => "unsupported signature algorithm".into(),
            Self::UnknownKey { key_id } => format!("unknown signing keyId {key_id}"),
            Self::RevokedKey { key_id, .. } => format!("revoked signing keyId {key_id}"),
            Self::AlgorithmMismatch { key_id, .. } => {
                format!("algorithm mismatch for signing keyId {key_id}")
            }
            Self::InvalidTrustedComment(_) => "invalid trusted comment".into(),
            Self::MissingTrustedCommentField { field } => {
                format!("trusted comment missing required field {field}")
            }
            Self::DuplicateTrustedCommentKey { .. } => {
                "trusted comment contains duplicate key".into()
            }
            Self::TagMismatch { .. } => "trusted comment tag mismatch".into(),
            Self::FileMismatch { .. } => "trusted comment file mismatch".into(),
            Self::InvalidMainSignature { key_id } => {
                format!("main signature verification failed for keyId {key_id}")
            }
            Self::InvalidGlobalSignature { key_id } => {
                format!("global signature verification failed for keyId {key_id}")
            }
            Self::InvalidKeyring(_) => "invalid trusted keyring".into(),
            Self::InvalidPublicKey(_) => "invalid public key".into(),
            Self::KeyIdMismatch { .. } => "keyring keyId mismatch".into(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawKeyring {
    schema_version: String,
    keys: Vec<RawKeyEntry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawKeyEntry {
    label: String,
    key_id: String,
    algorithm: String,
    public_key: String,
    role: String,
    status: String,
}

impl Keyring {
    /// Load and validate the embedded official keyring from `contracts/trusted-keys.json`.
    pub fn official() -> Result<Self, SignatureError> {
        Self::parse_json(OFFICIAL_TRUSTED_KEYS_JSON)
    }

    /// Parse and strictly validate a JSON keyring document matching `prts-mcp-trusted-keys/v1`.
    pub fn parse_json(raw: &str) -> Result<Self, SignatureError> {
        let parsed: RawKeyring = serde_json::from_str(raw)
            .map_err(|err| SignatureError::InvalidKeyring(format!("malformed JSON: {err}")))?;
        if parsed.schema_version != TRUSTED_KEYS_SCHEMA {
            return Err(SignatureError::InvalidKeyring(format!(
                "unsupported schemaVersion {:?} (expected {TRUSTED_KEYS_SCHEMA:?})",
                parsed.schema_version
            )));
        }
        if parsed.keys.is_empty() {
            return Err(SignatureError::InvalidKeyring(
                "keyring must contain at least one key".into(),
            ));
        }

        let mut keys = Vec::with_capacity(parsed.keys.len());
        let mut seen_ids = HashSet::with_capacity(parsed.keys.len());

        for entry in parsed.keys {
            let key = parse_keyring_entry(entry)?;
            if !seen_ids.insert(key.key_id.clone()) {
                return Err(SignatureError::InvalidKeyring(format!(
                    "duplicate keyId in keyring: {}",
                    key.key_id
                )));
            }
            keys.push(key);
        }

        if !keys.iter().any(|k| k.status == KeyStatus::Active) {
            return Err(SignatureError::InvalidKeyring(
                "keyring must contain at least one active key".into(),
            ));
        }

        Ok(Self { keys })
    }

    /// Parse a single custom data source public key (`PRTS_DATA_SOURCE_PUBKEY`).
    ///
    /// Accepts:
    /// - bare Minisign base64 public key (`RW...`),
    /// - explicit algorithm prefix (`minisign-ed25519:RW...`),
    /// - standard two-line Minisign `.pub` text (`untrusted comment: ...\nRW...`).
    pub fn from_custom_pubkey(spec: &str) -> Result<Self, SignatureError> {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            return Err(SignatureError::InvalidPublicKey(
                "public key specification is empty".into(),
            ));
        }

        let (algorithm, encoded) = if trimmed.contains('\n') || trimmed.contains('\r') {
            parse_two_line_pubkey(trimmed)?
        } else if let Some((prefix, rest)) = trimmed.split_once(':') {
            let algorithm = SignatureAlgorithm::parse(prefix)?;
            if rest.is_empty() {
                return Err(SignatureError::InvalidPublicKey(
                    "missing encoded key after algorithm prefix".into(),
                ));
            }
            (algorithm, rest)
        } else {
            (SignatureAlgorithm::MinisignEd25519, trimmed)
        };

        let (key_id, material) = decode_public_key(algorithm, encoded)?;
        Ok(Self {
            keys: vec![TrustedKey {
                label: "custom".to_string(),
                key_id,
                algorithm,
                role: KeyRole::Custom,
                status: KeyStatus::Active,
                material,
            }],
        })
    }

    /// Return all keys registered in this keyring (both active and revoked).
    pub fn keys(&self) -> &[TrustedKey] {
        &self.keys
    }

    fn find_by_id(&self, key_id: &str) -> Option<&TrustedKey> {
        self.keys.iter().find(|k| k.key_id == key_id)
    }
}

fn parse_keyring_entry(entry: RawKeyEntry) -> Result<TrustedKey, SignatureError> {
    if entry.label.trim().is_empty() || entry.label.chars().any(char::is_control) {
        return Err(SignatureError::InvalidKeyring(format!(
            "invalid key label: {:?}",
            entry.label
        )));
    }
    let algorithm = SignatureAlgorithm::parse(&entry.algorithm)?;
    let role = KeyRole::parse(&entry.role)?;
    let status = KeyStatus::parse(&entry.status)?;
    let (derived_key_id, material) = decode_public_key(algorithm, &entry.public_key)?;
    if entry.key_id != derived_key_id {
        return Err(SignatureError::KeyIdMismatch {
            declared: entry.key_id,
            derived: derived_key_id,
        });
    }
    Ok(TrustedKey {
        label: entry.label,
        key_id: derived_key_id,
        algorithm,
        role,
        status,
        material,
    })
}

fn parse_two_line_pubkey(trimmed: &str) -> Result<(SignatureAlgorithm, &str), SignatureError> {
    let lines = split_lines_strict(trimmed)
        .map_err(|_| SignatureError::InvalidPublicKey("unexpected carriage return".into()))?;
    if lines.len() != 2 {
        return Err(SignatureError::InvalidPublicKey(format!(
            "expected 2-line minisign .pub text, found {} lines",
            lines.len()
        )));
    }
    let comment_line = lines[0];
    let Some(comment_body) = comment_line.strip_prefix(PUBKEY_COMMENT_PREFIX) else {
        return Err(SignatureError::InvalidPublicKey(
            "first line of .pub text must start with \"untrusted comment:\"".into(),
        ));
    };
    if comment_body.len() > MAX_COMMENT_BYTES || comment_body.chars().any(char::is_control) {
        return Err(SignatureError::InvalidPublicKey(
            "invalid untrusted comment in .pub text".into(),
        ));
    }
    Ok((SignatureAlgorithm::MinisignEd25519, lines[1]))
}

fn decode_public_key(
    algorithm: SignatureAlgorithm,
    encoded: &str,
) -> Result<(String, KeyMaterial), SignatureError> {
    match algorithm {
        SignatureAlgorithm::MinisignEd25519 => {
            let decoded = BASE64_STANDARD.decode(encoded).map_err(|err| {
                SignatureError::InvalidPublicKey(format!("invalid base64: {err}"))
            })?;
            if decoded.len() != MINISIGN_PUBKEY_LEN {
                return Err(SignatureError::InvalidPublicKey(format!(
                    "expected {MINISIGN_PUBKEY_LEN} bytes for minisign public key, got {}",
                    decoded.len()
                )));
            }
            if &decoded[0..2] != MINISIGN_PUBKEY_ALG {
                return Err(SignatureError::InvalidPublicKey(format!(
                    "unexpected minisign public key algorithm header: 0x{:02x}{:02x}",
                    decoded[0], decoded[1]
                )));
            }
            let keynum: [u8; 8] = decoded[2..10]
                .try_into()
                .expect("slice length checked to be 42 bytes");
            let raw_pubkey: [u8; 32] = decoded[10..42]
                .try_into()
                .expect("slice length checked to be 42 bytes");
            Ok((format_key_id(keynum), KeyMaterial::Ed25519(raw_pubkey)))
        }
    }
}

fn format_key_id(keynum: [u8; 8]) -> String {
    format!("{:016X}", u64::from_le_bytes(keynum))
}

struct MinisignEnvelope<'a> {
    key_id: String,
    main_sig: [u8; ED25519_SIG_LEN],
    trusted_comment: &'a str,
    global_sig: [u8; ED25519_SIG_LEN],
}

enum SignatureEnvelope<'a> {
    Minisign(MinisignEnvelope<'a>),
}

impl SignatureEnvelope<'_> {
    fn algorithm(&self) -> SignatureAlgorithm {
        match self {
            Self::Minisign(_) => SignatureAlgorithm::MinisignEd25519,
        }
    }

    fn key_id(&self) -> &str {
        match self {
            Self::Minisign(env) => &env.key_id,
        }
    }
}

/// Verify a detached release signature against `keyring`, `payload`, and `ctx`.
///
/// Enforces envelope bounds, algorithm-to-key strong binding, revocation checks,
/// cryptographic verification (main + global signatures), and strict `trusted comment`
/// `tag` / `file` binding.
pub fn verify_detached(
    keyring: &Keyring,
    payload: &[u8],
    signature_bytes: &[u8],
    ctx: &VerifyContext<'_>,
) -> Result<VerifiedSignature, SignatureError> {
    if signature_bytes.len() > MAX_SIGNATURE_BYTES {
        return Err(SignatureError::SignatureTooLarge {
            actual: signature_bytes.len(),
            max: MAX_SIGNATURE_BYTES,
        });
    }
    if signature_bytes.is_empty() {
        return Err(SignatureError::InvalidFormat("empty signature".into()));
    }
    let text = std::str::from_utf8(signature_bytes).map_err(|_| SignatureError::InvalidUtf8)?;
    let envelope = parse_envelope(text)?;

    let envelope_alg = envelope.algorithm();
    let key_id = envelope.key_id();
    let key = keyring
        .find_by_id(key_id)
        .ok_or_else(|| SignatureError::UnknownKey {
            key_id: key_id.to_string(),
        })?;
    if key.status == KeyStatus::Revoked {
        return Err(SignatureError::RevokedKey {
            key_id: key.key_id.clone(),
            key_label: key.label.clone(),
        });
    }
    if key.algorithm != envelope_alg {
        return Err(SignatureError::AlgorithmMismatch {
            key_id: key.key_id.clone(),
            expected: key.algorithm,
            actual: envelope_alg,
        });
    }

    match (&envelope, &key.material) {
        (SignatureEnvelope::Minisign(env), KeyMaterial::Ed25519(raw_pubkey)) => {
            verify_minisign_ed25519(env, raw_pubkey, payload, key, ctx)
        }
    }
}

fn verify_minisign_ed25519(
    env: &MinisignEnvelope<'_>,
    raw_pubkey: &[u8; 32],
    payload: &[u8],
    key: &TrustedKey,
    ctx: &VerifyContext<'_>,
) -> Result<VerifiedSignature, SignatureError> {
    let digest = Blake2b512::digest(payload);
    let verifier = UnparsedPublicKey::new(&ED25519, raw_pubkey);

    verifier
        .verify(digest.as_slice(), &env.main_sig)
        .map_err(|_| SignatureError::InvalidMainSignature {
            key_id: key.key_id.clone(),
        })?;

    let mut global_msg = Vec::with_capacity(env.main_sig.len() + env.trusted_comment.len());
    global_msg.extend_from_slice(&env.main_sig);
    global_msg.extend_from_slice(env.trusted_comment.as_bytes());
    verifier.verify(&global_msg, &env.global_sig).map_err(|_| {
        SignatureError::InvalidGlobalSignature {
            key_id: key.key_id.clone(),
        }
    })?;

    verify_trusted_comment(env.trusted_comment, ctx)?;

    Ok(VerifiedSignature {
        key_id: key.key_id.clone(),
        key_label: key.label.clone(),
        algorithm: key.algorithm,
        trusted_comment: env.trusted_comment.to_string(),
    })
}

fn parse_envelope(text: &str) -> Result<SignatureEnvelope<'_>, SignatureError> {
    let lines = split_lines_strict(text)?;
    if lines.len() != 4 {
        return Err(SignatureError::InvalidFormat(format!(
            "expected 4-line minisign signature, got {} lines",
            lines.len()
        )));
    }

    let untrusted = lines[0]
        .strip_prefix(UNTRUSTED_COMMENT_PREFIX)
        .ok_or_else(|| {
            SignatureError::InvalidFormat("line 1 must start with \"untrusted comment: \"".into())
        })?;
    validate_comment_line("untrusted comment", untrusted, false)?;

    let (key_id, main_sig) = decode_minisign_sig_line(lines[1])?;

    let trusted_comment = lines[2]
        .strip_prefix(TRUSTED_COMMENT_PREFIX)
        .ok_or_else(|| {
            SignatureError::InvalidFormat("line 3 must start with \"trusted comment: \"".into())
        })?;
    validate_comment_line("trusted comment", trusted_comment, true)?;

    let global_sig = decode_minisign_global_line(lines[3])?;

    Ok(SignatureEnvelope::Minisign(MinisignEnvelope {
        key_id,
        main_sig,
        trusted_comment,
        global_sig,
    }))
}

fn validate_comment_line(label: &str, value: &str, allow_tab: bool) -> Result<(), SignatureError> {
    if value.len() > MAX_COMMENT_BYTES {
        return Err(SignatureError::InvalidFormat(format!(
            "{label} exceeds {MAX_COMMENT_BYTES} bytes"
        )));
    }
    let has_forbidden_control = value
        .chars()
        .any(|c| c.is_control() && !(allow_tab && c == '\t'));
    if has_forbidden_control {
        return Err(SignatureError::InvalidFormat(format!(
            "{label} contains disallowed control characters"
        )));
    }
    Ok(())
}

fn decode_minisign_sig_line(line: &str) -> Result<(String, [u8; ED25519_SIG_LEN]), SignatureError> {
    let sig_blob = BASE64_STANDARD
        .decode(line)
        .map_err(|err| SignatureError::InvalidFormat(format!("invalid line 2 base64: {err}")))?;
    if sig_blob.len() != MINISIGN_SIG_LEN {
        return Err(SignatureError::InvalidFormat(format!(
            "expected {MINISIGN_SIG_LEN} bytes on line 2, got {}",
            sig_blob.len()
        )));
    }
    let alg_header: [u8; 2] = sig_blob[0..2]
        .try_into()
        .expect("slice length checked to be 74 bytes");
    if &alg_header == MINISIGN_SIG_ALG_LEGACY {
        return Err(SignatureError::UnsupportedAlgorithm {
            algorithm: "minisign-ed25519-legacy-Ed".into(),
        });
    }
    if &alg_header != MINISIGN_SIG_ALG_PREHASHED {
        return Err(SignatureError::UnsupportedAlgorithm {
            algorithm: format!("minisign-0x{:02x}{:02x}", alg_header[0], alg_header[1]),
        });
    }
    let keynum: [u8; 8] = sig_blob[2..10]
        .try_into()
        .expect("slice length checked to be 74 bytes");
    let main_sig: [u8; ED25519_SIG_LEN] = sig_blob[10..74]
        .try_into()
        .expect("slice length checked to be 74 bytes");
    Ok((format_key_id(keynum), main_sig))
}

fn decode_minisign_global_line(line: &str) -> Result<[u8; ED25519_SIG_LEN], SignatureError> {
    let global_blob = BASE64_STANDARD
        .decode(line)
        .map_err(|err| SignatureError::InvalidFormat(format!("invalid line 4 base64: {err}")))?;
    if global_blob.len() != ED25519_SIG_LEN {
        return Err(SignatureError::InvalidFormat(format!(
            "expected {ED25519_SIG_LEN} bytes on line 4, got {}",
            global_blob.len()
        )));
    }
    Ok(global_blob
        .try_into()
        .expect("length checked to be 64 bytes"))
}

fn split_lines_strict(text: &str) -> Result<Vec<&str>, SignatureError> {
    let mut lines: Vec<&str> = text.split('\n').collect();
    if matches!(lines.last(), Some(&"")) {
        lines.pop();
    }
    for line in &mut lines {
        if let Some(stripped) = line.strip_suffix('\r') {
            *line = stripped;
        }
        if line.contains('\r') {
            return Err(SignatureError::InvalidFormat(
                "unexpected carriage return inside line".into(),
            ));
        }
    }
    Ok(lines)
}

fn verify_trusted_comment(
    trusted_comment: &str,
    ctx: &VerifyContext<'_>,
) -> Result<(), SignatureError> {
    if trusted_comment.is_empty() {
        return Err(SignatureError::InvalidTrustedComment(
            "trusted comment is empty".into(),
        ));
    }

    let mut fields = HashMap::new();
    for segment in trusted_comment.split('\t') {
        if segment.is_empty() {
            return Err(SignatureError::InvalidTrustedComment(
                "empty tab-separated segment".into(),
            ));
        }
        let Some((key, value)) = segment.split_once('=') else {
            return Err(SignatureError::InvalidTrustedComment(format!(
                "segment missing '=' separator: {segment:?}"
            )));
        };
        if key.is_empty() {
            return Err(SignatureError::InvalidTrustedComment(
                "empty key in trusted comment".into(),
            ));
        }
        if key.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(SignatureError::InvalidTrustedComment(format!(
                "invalid characters in trusted comment key: {key:?}"
            )));
        }
        if value.is_empty() {
            return Err(SignatureError::InvalidTrustedComment(format!(
                "empty value for key {key:?}"
            )));
        }
        if value.chars().any(char::is_control) {
            return Err(SignatureError::InvalidTrustedComment(format!(
                "control characters in value for key {key:?}"
            )));
        }
        if fields.insert(key, value).is_some() {
            return Err(SignatureError::DuplicateTrustedCommentKey {
                key: key.to_string(),
            });
        }
    }

    let actual_tag = fields
        .get("tag")
        .copied()
        .ok_or(SignatureError::MissingTrustedCommentField { field: "tag" })?;
    let actual_file = fields
        .get("file")
        .copied()
        .ok_or(SignatureError::MissingTrustedCommentField { field: "file" })?;

    if actual_tag != ctx.expected_tag {
        return Err(SignatureError::TagMismatch {
            expected: ctx.expected_tag.to_string(),
            actual: actual_tag.to_string(),
        });
    }
    if actual_file != ctx.expected_file {
        return Err(SignatureError::FileMismatch {
            expected: ctx.expected_file.to_string(),
            actual: actual_file.to_string(),
        });
    }

    Ok(())
}
