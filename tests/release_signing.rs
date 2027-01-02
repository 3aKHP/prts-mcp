//! Security regression tests for ADR-0031 release signature verification and keyring pinning.
//!
//! All signing tests generate ephemeral Ed25519 test keypairs in memory using `ring`
//! and never touch production private keys.

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use blake2::{Blake2b512, Digest};
use prts_mcp_rust::sync::signature::{
    signature_asset_name, verify_detached, KeyRole, KeyStatus, Keyring, SignatureAlgorithm,
    SignatureError, VerifyContext, MAX_COMMENT_BYTES, MAX_SIGNATURE_BYTES, SIGNATURE_SUFFIX,
    TRUSTED_KEYS_SCHEMA,
};
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde_json::json;

struct EphemeralSigner {
    keypair: Ed25519KeyPair,
    keynum: [u8; 8],
    key_id: String,
    minisign_pubkey: String,
}

impl EphemeralSigner {
    fn generate(keynum_u64: u64) -> Self {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("generate ephemeral ed25519");
        let keypair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).expect("parse pkcs8");
        let keynum = keynum_u64.to_le_bytes();
        let key_id = format!("{keynum_u64:016X}");

        let mut pub_blob = Vec::with_capacity(42);
        pub_blob.extend_from_slice(b"Ed");
        pub_blob.extend_from_slice(&keynum);
        pub_blob.extend_from_slice(keypair.public_key().as_ref());
        let minisign_pubkey = BASE64_STANDARD.encode(&pub_blob);

        Self {
            keypair,
            keynum,
            key_id,
            minisign_pubkey,
        }
    }

    fn sign_prehashed(&self, payload: &[u8], trusted_comment: &str, eol: &str) -> Vec<u8> {
        let digest = Blake2b512::digest(payload);
        let main_sig = self.keypair.sign(digest.as_slice());

        let mut sig_blob = Vec::with_capacity(74);
        sig_blob.extend_from_slice(b"ED");
        sig_blob.extend_from_slice(&self.keynum);
        sig_blob.extend_from_slice(main_sig.as_ref());

        let mut global_msg = Vec::with_capacity(64 + trusted_comment.len());
        global_msg.extend_from_slice(main_sig.as_ref());
        global_msg.extend_from_slice(trusted_comment.as_bytes());
        let global_sig = self.keypair.sign(&global_msg);

        format!(
            "untrusted comment: signature from ephemeral test key{eol}{}{eol}trusted comment: {trusted_comment}{eol}{}{eol}",
            BASE64_STANDARD.encode(&sig_blob),
            BASE64_STANDARD.encode(global_sig.as_ref()),
        )
        .into_bytes()
    }

    fn sign_legacy_non_prehashed(&self, payload: &[u8], trusted_comment: &str) -> Vec<u8> {
        let main_sig = self.keypair.sign(payload);

        let mut sig_blob = Vec::with_capacity(74);
        sig_blob.extend_from_slice(b"Ed");
        sig_blob.extend_from_slice(&self.keynum);
        sig_blob.extend_from_slice(main_sig.as_ref());

        let mut global_msg = Vec::with_capacity(64 + trusted_comment.len());
        global_msg.extend_from_slice(main_sig.as_ref());
        global_msg.extend_from_slice(trusted_comment.as_bytes());
        let global_sig = self.keypair.sign(&global_msg);

        format!(
            "untrusted comment: legacy non-prehashed signature\n{}\ntrusted comment: {trusted_comment}\n{}\n",
            BASE64_STANDARD.encode(&sig_blob),
            BASE64_STANDARD.encode(global_sig.as_ref()),
        )
        .into_bytes()
    }

    fn keyring_json_single(&self, label: &str, role: &str, status: &str) -> String {
        json!({
            "schemaVersion": TRUSTED_KEYS_SCHEMA,
            "keys": [{
                "label": label,
                "keyId": self.key_id,
                "algorithm": "minisign-ed25519",
                "publicKey": self.minisign_pubkey,
                "role": role,
                "status": status
            }]
        })
        .to_string()
    }
}

// ---------------------------------------------------------------------------
// 1. Official embedded keyring pins ci-auto-1 and maintainer-cold-1
// ---------------------------------------------------------------------------

#[test]
fn official_keyring_pins_dual_active_keys_and_asset_naming() {
    assert_eq!(SIGNATURE_SUFFIX, ".sig");
    assert_eq!(signature_asset_name("manifest.json"), "manifest.json.sig");
    assert_eq!(signature_asset_name("index.json"), "index.json.sig");

    let keyring = Keyring::official().expect("embedded official keyring must parse cleanly");
    let keys = keyring.keys();
    assert_eq!(keys.len(), 2, "official keyring must pin exactly 2 keys");

    let ci = keys
        .iter()
        .find(|k| k.label == "ci-auto-1")
        .expect("missing ci-auto-1");
    assert_eq!(ci.key_id, "7C905642A49B87FC");
    assert_eq!(ci.algorithm, SignatureAlgorithm::MinisignEd25519);
    assert_eq!(ci.role, KeyRole::CiAuto);
    assert_eq!(ci.status, KeyStatus::Active);

    let cold = keys
        .iter()
        .find(|k| k.label == "maintainer-cold-1")
        .expect("missing maintainer-cold-1");
    assert_eq!(cold.key_id, "877ADD77570E638F");
    assert_eq!(cold.algorithm, SignatureAlgorithm::MinisignEd25519);
    assert_eq!(cold.role, KeyRole::MaintainerCold);
    assert_eq!(cold.status, KeyStatus::Active);
}

// ---------------------------------------------------------------------------
// 2. Valid detached signature verification (LF and CRLF line endings)
// ---------------------------------------------------------------------------

#[test]
fn valid_signature_passes_with_lf_and_crlf() {
    let signer = EphemeralSigner::generate(0x1122_3344_5566_7788);
    let keyring = Keyring::parse_json(&signer.keyring_json_single("ci-test", "ci-auto", "active"))
        .expect("valid keyring");
    let payload = br#"{"schemaVersion":"prts-mcp-data/v1","assets":[]}"#;
    let tc = "tag=data-2027-01-02\tfile=manifest.json";
    let ctx = VerifyContext {
        expected_tag: "data-2027-01-02",
        expected_file: "manifest.json",
    };

    for eol in ["\n", "\r\n"] {
        let sig = signer.sign_prehashed(payload, tc, eol);
        let verified =
            verify_detached(&keyring, payload, &sig, &ctx).expect("valid signature must verify");
        assert_eq!(verified.key_id, signer.key_id);
        assert_eq!(verified.key_label, "ci-test");
        assert_eq!(verified.algorithm, SignatureAlgorithm::MinisignEd25519);
        assert_eq!(verified.trusted_comment, tc);
    }

    // Signature without final trailing newline must also be accepted.
    let sig_no_trailing = signer.sign_prehashed(payload, tc, "\n");
    let trimmed_sig = &sig_no_trailing[..sig_no_trailing.len() - 1];
    assert!(verify_detached(&keyring, payload, trimmed_sig, &ctx).is_ok());
}

// ---------------------------------------------------------------------------
// 3. Single-bit payload tampering fails main signature check
// ---------------------------------------------------------------------------

#[test]
fn single_bit_payload_tamper_is_rejected() {
    let signer = EphemeralSigner::generate(0x0102_0304_0506_0708);
    let keyring = Keyring::parse_json(&signer.keyring_json_single("ci-test", "ci-auto", "active"))
        .expect("valid keyring");
    let mut payload = br#"{"schemaVersion":"prts-mcp-data/v1","sha256":"deadbeef"}"#.to_vec();
    let tc = "tag=data-2027-01-02\tfile=manifest.json";
    let sig = signer.sign_prehashed(&payload, tc, "\n");

    payload[10] ^= 0x01;
    let ctx = VerifyContext {
        expected_tag: "data-2027-01-02",
        expected_file: "manifest.json",
    };
    let err = verify_detached(&keyring, &payload, &sig, &ctx).unwrap_err();
    assert_eq!(
        err,
        SignatureError::InvalidMainSignature {
            key_id: signer.key_id
        }
    );
}

// ---------------------------------------------------------------------------
// 4. Tampered trusted comment or global signature fails global signature check
// ---------------------------------------------------------------------------

#[test]
fn tampered_trusted_comment_or_global_sig_is_rejected() {
    let signer = EphemeralSigner::generate(0xAABB_CCDD_EEFF_0011);
    let keyring = Keyring::parse_json(&signer.keyring_json_single("ci-test", "ci-auto", "active"))
        .expect("valid keyring");
    let payload = b"manifest bytes";
    let tc = "tag=data-2027-01-02\tfile=manifest.json";
    let sig = signer.sign_prehashed(payload, tc, "\n");
    let sig_str = String::from_utf8(sig).unwrap();

    // 4a. Modify trusted comment without re-signing global signature.
    let tampered_tc = sig_str.replace("data-2027-01-02", "data-2027-01-03");
    let ctx_new = VerifyContext {
        expected_tag: "data-2027-01-03",
        expected_file: "manifest.json",
    };
    let err = verify_detached(&keyring, payload, tampered_tc.as_bytes(), &ctx_new).unwrap_err();
    assert_eq!(
        err,
        SignatureError::InvalidGlobalSignature {
            key_id: signer.key_id.clone()
        }
    );

    // 4b. Flip a bit inside the base64-encoded global signature on line 4.
    let mut lines: Vec<String> = sig_str.lines().map(str::to_string).collect();
    let mut global_bytes = BASE64_STANDARD.decode(&lines[3]).unwrap();
    global_bytes[0] ^= 0x80;
    lines[3] = BASE64_STANDARD.encode(&global_bytes);
    let tampered_global = format!("{}\n", lines.join("\n"));

    let ctx_orig = VerifyContext {
        expected_tag: "data-2027-01-02",
        expected_file: "manifest.json",
    };
    let err =
        verify_detached(&keyring, payload, tampered_global.as_bytes(), &ctx_orig).unwrap_err();
    assert_eq!(
        err,
        SignatureError::InvalidGlobalSignature {
            key_id: signer.key_id
        }
    );
}

// ---------------------------------------------------------------------------
// 5 & 6. Cross-release (tag) and cross-file (file) replay/transplant attacks
// ---------------------------------------------------------------------------

#[test]
fn tag_and_file_transplant_attacks_are_rejected() {
    let signer = EphemeralSigner::generate(0xCAFE_BABE_1234_5678);
    let keyring = Keyring::parse_json(&signer.keyring_json_single("ci-test", "ci-auto", "active"))
        .expect("valid keyring");
    let payload = b"{\"assets\":[]}";
    let sig = signer.sign_prehashed(payload, "tag=data-2027-01-01\tfile=manifest.json", "\n");

    // 5. Cross-release transplant: tag mismatch.
    let wrong_tag = VerifyContext {
        expected_tag: "data-2027-01-02",
        expected_file: "manifest.json",
    };
    let err = verify_detached(&keyring, payload, &sig, &wrong_tag).unwrap_err();
    assert_eq!(
        err,
        SignatureError::TagMismatch {
            expected: "data-2027-01-02".into(),
            actual: "data-2027-01-01".into(),
        }
    );

    // 6. Cross-file transplant: file mismatch.
    let wrong_file = VerifyContext {
        expected_tag: "data-2027-01-01",
        expected_file: "index.json",
    };
    let err = verify_detached(&keyring, payload, &sig, &wrong_file).unwrap_err();
    assert_eq!(
        err,
        SignatureError::FileMismatch {
            expected: "index.json".into(),
            actual: "manifest.json".into(),
        }
    );
}

// ---------------------------------------------------------------------------
// 7. Malformed, duplicate-key, or missing-field trusted comment
// ---------------------------------------------------------------------------

#[test]
fn malformed_duplicate_or_incomplete_trusted_comment_is_rejected() {
    let signer = EphemeralSigner::generate(0x0908_0706_0504_0302);
    let keyring = Keyring::parse_json(&signer.keyring_json_single("ci-test", "ci-auto", "active"))
        .expect("valid keyring");
    let payload = b"payload";
    let ctx = VerifyContext {
        expected_tag: "data-1",
        expected_file: "manifest.json",
    };

    // Duplicate tag= key.
    let dup_sig =
        signer.sign_prehashed(payload, "tag=data-1\ttag=data-1\tfile=manifest.json", "\n");
    assert_eq!(
        verify_detached(&keyring, payload, &dup_sig, &ctx).unwrap_err(),
        SignatureError::DuplicateTrustedCommentKey { key: "tag".into() }
    );

    // Missing file= field.
    let missing_file = signer.sign_prehashed(payload, "tag=data-1", "\n");
    assert_eq!(
        verify_detached(&keyring, payload, &missing_file, &ctx).unwrap_err(),
        SignatureError::MissingTrustedCommentField { field: "file" }
    );

    // Missing tag= field.
    let missing_tag = signer.sign_prehashed(payload, "file=manifest.json", "\n");
    assert_eq!(
        verify_detached(&keyring, payload, &missing_tag, &ctx).unwrap_err(),
        SignatureError::MissingTrustedCommentField { field: "tag" }
    );

    // Empty key (`=val`) and malformed segment without `=`.
    let empty_key = signer.sign_prehashed(payload, "=data-1\tfile=manifest.json", "\n");
    assert!(matches!(
        verify_detached(&keyring, payload, &empty_key, &ctx),
        Err(SignatureError::InvalidTrustedComment(_))
    ));

    let no_eq = signer.sign_prehashed(payload, "tag:data-1\tfile:manifest.json", "\n");
    assert!(matches!(
        verify_detached(&keyring, payload, &no_eq, &ctx),
        Err(SignatureError::InvalidTrustedComment(_))
    ));
}

// ---------------------------------------------------------------------------
// 8. Revoked key fails closed with RevokedKey
// ---------------------------------------------------------------------------

#[test]
fn revoked_key_is_rejected_and_all_revoked_keyring_is_rejected() {
    let revoked_signer = EphemeralSigner::generate(0xDEAD_BEEF_0000_0001);
    let active_signer = EphemeralSigner::generate(0xDEAD_BEEF_0000_0002);

    let dual_json = json!({
        "schemaVersion": TRUSTED_KEYS_SCHEMA,
        "keys": [
            {
                "label": "ci-old",
                "keyId": revoked_signer.key_id,
                "algorithm": "minisign-ed25519",
                "publicKey": revoked_signer.minisign_pubkey,
                "role": "ci-auto",
                "status": "revoked"
            },
            {
                "label": "cold-backup",
                "keyId": active_signer.key_id,
                "algorithm": "minisign-ed25519",
                "publicKey": active_signer.minisign_pubkey,
                "role": "maintainer-cold",
                "status": "active"
            }
        ]
    })
    .to_string();

    let keyring = Keyring::parse_json(&dual_json).expect("keyring with active backup parses");
    let payload = b"emergency payload";
    let tc = "tag=data-2027-02-01\tfile=manifest.json";
    let ctx = VerifyContext {
        expected_tag: "data-2027-02-01",
        expected_file: "manifest.json",
    };

    let revoked_sig = revoked_signer.sign_prehashed(payload, tc, "\n");
    assert_eq!(
        verify_detached(&keyring, payload, &revoked_sig, &ctx).unwrap_err(),
        SignatureError::RevokedKey {
            key_id: revoked_signer.key_id.clone(),
            key_label: "ci-old".into(),
        }
    );

    // Active backup key still verifies cleanly in the same keyring.
    let active_sig = active_signer.sign_prehashed(payload, tc, "\n");
    assert!(verify_detached(&keyring, payload, &active_sig, &ctx).is_ok());

    // A keyring with zero active keys must be rejected at load time.
    let all_revoked = revoked_signer.keyring_json_single("ci-only", "ci-auto", "revoked");
    assert!(matches!(
        Keyring::parse_json(&all_revoked),
        Err(SignatureError::InvalidKeyring(_))
    ));
}

// ---------------------------------------------------------------------------
// 9. Unknown keyId fails closed with UnknownKey
// ---------------------------------------------------------------------------

#[test]
fn unknown_key_id_is_rejected() {
    let trusted = EphemeralSigner::generate(0x1000_0000_0000_0001);
    let rogue = EphemeralSigner::generate(0x9999_9999_9999_9999);
    let keyring = Keyring::parse_json(&trusted.keyring_json_single("trusted", "ci-auto", "active"))
        .expect("valid keyring");

    let payload = b"payload";
    let tc = "tag=data-1\tfile=manifest.json";
    let rogue_sig = rogue.sign_prehashed(payload, tc, "\n");
    let ctx = VerifyContext {
        expected_tag: "data-1",
        expected_file: "manifest.json",
    };

    assert_eq!(
        verify_detached(&keyring, payload, &rogue_sig, &ctx).unwrap_err(),
        SignatureError::UnknownKey {
            key_id: rogue.key_id
        }
    );
}

// ---------------------------------------------------------------------------
// 10. Legacy non-prehashed Minisign `Ed` header is rejected (anti-downgrade)
// ---------------------------------------------------------------------------

#[test]
fn legacy_non_prehashed_ed_header_is_rejected() {
    let signer = EphemeralSigner::generate(0x5555_6666_7777_8888);
    let keyring = Keyring::parse_json(&signer.keyring_json_single("ci-test", "ci-auto", "active"))
        .expect("valid keyring");

    let payload = b"legacy payload";
    let tc = "tag=data-1\tfile=manifest.json";
    let legacy_sig = signer.sign_legacy_non_prehashed(payload, tc);
    let ctx = VerifyContext {
        expected_tag: "data-1",
        expected_file: "manifest.json",
    };

    assert!(matches!(
        verify_detached(&keyring, payload, &legacy_sig, &ctx),
        Err(SignatureError::UnsupportedAlgorithm { .. })
    ));
}

// ---------------------------------------------------------------------------
// 11. Unknown algorithm in keyring JSON is rejected
// ---------------------------------------------------------------------------

#[test]
fn unknown_algorithm_in_keyring_json_is_rejected() {
    let signer = EphemeralSigner::generate(0x1234_5678_9ABC_DEF0);
    let bad_alg_json = json!({
        "schemaVersion": TRUSTED_KEYS_SCHEMA,
        "keys": [{
            "label": "future-pq",
            "keyId": signer.key_id,
            "algorithm": "slh-dsa-sha2-128s",
            "publicKey": signer.minisign_pubkey,
            "role": "ci-auto",
            "status": "active"
        }]
    })
    .to_string();

    assert_eq!(
        Keyring::parse_json(&bad_alg_json).unwrap_err(),
        SignatureError::UnsupportedAlgorithm {
            algorithm: "slh-dsa-sha2-128s".into()
        }
    );
}

// ---------------------------------------------------------------------------
// 12. keyId mismatch with embedded keynum & structural keyring invariants
// ---------------------------------------------------------------------------

#[test]
fn keyring_rejects_key_id_mismatch_and_structural_violations() {
    let signer = EphemeralSigner::generate(0x0011_2233_4455_6677);

    // Declared keyId disagrees with embedded keynum.
    let mismatch_json = json!({
        "schemaVersion": TRUSTED_KEYS_SCHEMA,
        "keys": [{
            "label": "tampered",
            "keyId": "FFFFFFFFFFFFFFFF",
            "algorithm": "minisign-ed25519",
            "publicKey": signer.minisign_pubkey,
            "role": "ci-auto",
            "status": "active"
        }]
    })
    .to_string();
    assert_eq!(
        Keyring::parse_json(&mismatch_json).unwrap_err(),
        SignatureError::KeyIdMismatch {
            declared: "FFFFFFFFFFFFFFFF".into(),
            derived: signer.key_id.clone(),
        }
    );

    // Duplicate keyId rejected.
    let duplicate_json = json!({
        "schemaVersion": TRUSTED_KEYS_SCHEMA,
        "keys": [
            {
                "label": "dup-1",
                "keyId": signer.key_id,
                "algorithm": "minisign-ed25519",
                "publicKey": signer.minisign_pubkey,
                "role": "ci-auto",
                "status": "active"
            },
            {
                "label": "dup-2",
                "keyId": signer.key_id,
                "algorithm": "minisign-ed25519",
                "publicKey": signer.minisign_pubkey,
                "role": "maintainer-cold",
                "status": "active"
            }
        ]
    })
    .to_string();
    assert!(matches!(
        Keyring::parse_json(&duplicate_json),
        Err(SignatureError::InvalidKeyring(_))
    ));

    // Wrong schemaVersion rejected.
    let wrong_schema = json!({
        "schemaVersion": "prts-mcp-trusted-keys/v99",
        "keys": [{
            "label": "ci",
            "keyId": signer.key_id,
            "algorithm": "minisign-ed25519",
            "publicKey": signer.minisign_pubkey,
            "role": "ci-auto",
            "status": "active"
        }]
    })
    .to_string();
    assert!(matches!(
        Keyring::parse_json(&wrong_schema),
        Err(SignatureError::InvalidKeyring(_))
    ));

    // Empty keys array rejected.
    let empty_keys = json!({
        "schemaVersion": TRUSTED_KEYS_SCHEMA,
        "keys": []
    })
    .to_string();
    assert!(matches!(
        Keyring::parse_json(&empty_keys),
        Err(SignatureError::InvalidKeyring(_))
    ));
}

// ---------------------------------------------------------------------------
// 13. Oversized .sig (> 16 KiB), extra lines, broken base64, invalid UTF-8, comments
// ---------------------------------------------------------------------------

#[test]
fn oversized_extra_lines_broken_base64_and_bad_comments_are_rejected() {
    let signer = EphemeralSigner::generate(0x4242_4242_4242_4242);
    let keyring = Keyring::parse_json(&signer.keyring_json_single("ci-test", "ci-auto", "active"))
        .expect("valid keyring");
    let payload = b"payload";
    let tc = "tag=data-1\tfile=manifest.json";
    let valid_sig = signer.sign_prehashed(payload, tc, "\n");
    let ctx = VerifyContext {
        expected_tag: "data-1",
        expected_file: "manifest.json",
    };

    // Oversized (> 16 KiB).
    let oversized = vec![b'A'; MAX_SIGNATURE_BYTES + 1];
    assert_eq!(
        verify_detached(&keyring, payload, &oversized, &ctx).unwrap_err(),
        SignatureError::SignatureTooLarge {
            actual: MAX_SIGNATURE_BYTES + 1,
            max: MAX_SIGNATURE_BYTES,
        }
    );

    // Non-UTF-8 bytes.
    let non_utf8 = [0xff, 0xfe, 0xfd];
    assert_eq!(
        verify_detached(&keyring, payload, &non_utf8, &ctx).unwrap_err(),
        SignatureError::InvalidUtf8
    );

    // Extra trailing non-empty line.
    let mut extra_line = valid_sig.clone();
    extra_line.extend_from_slice(b"extra-injected-line\n");
    assert!(matches!(
        verify_detached(&keyring, payload, &extra_line, &ctx),
        Err(SignatureError::InvalidFormat(_))
    ));

    // Broken base64 on line 2.
    let sig_str = String::from_utf8(valid_sig.clone()).unwrap();
    let mut lines: Vec<String> = sig_str.lines().map(str::to_string).collect();
    lines[1] = "!!!not-valid-base64!!!".into();
    let broken_b64 = format!("{}\n", lines.join("\n"));
    assert!(matches!(
        verify_detached(&keyring, payload, broken_b64.as_bytes(), &ctx),
        Err(SignatureError::InvalidFormat(_))
    ));

    // Broken base64 on line 4.
    let mut lines4: Vec<String> = sig_str.lines().map(str::to_string).collect();
    lines4[3] = "@@@not-base64@@@".into();
    let broken_b64_line4 = format!("{}\n", lines4.join("\n"));
    assert!(matches!(
        verify_detached(&keyring, payload, broken_b64_line4.as_bytes(), &ctx),
        Err(SignatureError::InvalidFormat(_))
    ));

    // Comment exceeding 8192 bytes (while total file stays under 16 KiB).
    let long_untrusted = "x".repeat(MAX_COMMENT_BYTES + 1);
    let mut lines_long: Vec<String> = sig_str.lines().map(str::to_string).collect();
    lines_long[0] = format!("untrusted comment: {long_untrusted}");
    let too_long_comment = format!("{}\n", lines_long.join("\n"));
    assert!(too_long_comment.len() <= MAX_SIGNATURE_BYTES);
    assert!(matches!(
        verify_detached(&keyring, payload, too_long_comment.as_bytes(), &ctx),
        Err(SignatureError::InvalidFormat(_))
    ));

    // Control character in trusted comment (other than \t).
    let ctrl_tc = signer.sign_prehashed(payload, "tag=data-1\x07\tfile=manifest.json", "\n");
    assert!(matches!(
        verify_detached(&keyring, payload, &ctrl_tc, &ctx),
        Err(SignatureError::InvalidFormat(_))
    ));
}

// ---------------------------------------------------------------------------
// 14. Keyring::from_custom_pubkey formats and rejection cases
// ---------------------------------------------------------------------------

#[test]
fn custom_pubkey_parser_accepts_supported_formats_and_rejects_invalid() {
    let signer = EphemeralSigner::generate(0xFEED_FACE_DEAD_C0DE);
    let payload = b"custom source manifest";
    let tc = "tag=data-custom-1\tfile=manifest.json";
    let sig = signer.sign_prehashed(payload, tc, "\n");
    let ctx = VerifyContext {
        expected_tag: "data-custom-1",
        expected_file: "manifest.json",
    };

    // 14a. Bare Minisign base64 key (`RW...`).
    let bare = Keyring::from_custom_pubkey(&signer.minisign_pubkey).expect("bare RW key");
    assert_eq!(bare.keys().len(), 1);
    assert_eq!(bare.keys()[0].key_id, signer.key_id);
    assert_eq!(bare.keys()[0].role, KeyRole::Custom);
    assert_eq!(bare.keys()[0].status, KeyStatus::Active);
    assert!(verify_detached(&bare, payload, &sig, &ctx).is_ok());

    // 14b. Explicit algorithm prefix (`minisign-ed25519:RW...`).
    let prefixed_spec = format!("minisign-ed25519:{}", signer.minisign_pubkey);
    let prefixed = Keyring::from_custom_pubkey(&prefixed_spec).expect("prefixed key");
    assert_eq!(prefixed.keys()[0].key_id, signer.key_id);
    assert!(verify_detached(&prefixed, payload, &sig, &ctx).is_ok());

    // 14c. Two-line `.pub` text (LF and CRLF).
    let two_line_lf = format!(
        "untrusted comment: minisign public key {}\n{}\n",
        signer.key_id, signer.minisign_pubkey
    );
    let parsed_lf = Keyring::from_custom_pubkey(&two_line_lf).expect("2-line LF .pub");
    assert_eq!(parsed_lf.keys()[0].key_id, signer.key_id);
    assert!(verify_detached(&parsed_lf, payload, &sig, &ctx).is_ok());

    let two_line_crlf = format!(
        "untrusted comment: custom pub\r\n{}\r\n",
        signer.minisign_pubkey
    );
    let parsed_crlf = Keyring::from_custom_pubkey(&two_line_crlf).expect("2-line CRLF .pub");
    assert_eq!(parsed_crlf.keys()[0].key_id, signer.key_id);

    // 14d. Reject unknown algorithm prefix.
    let bad_prefix = format!("ed25519-raw:{}", signer.minisign_pubkey);
    assert_eq!(
        Keyring::from_custom_pubkey(&bad_prefix).unwrap_err(),
        SignatureError::UnsupportedAlgorithm {
            algorithm: "ed25519-raw".into()
        }
    );

    // 14e. Reject wrong decoded length (e.g. 32 bytes instead of 42 bytes).
    let short_key = BASE64_STANDARD.encode([0u8; 32]);
    assert!(matches!(
        Keyring::from_custom_pubkey(&short_key),
        Err(SignatureError::InvalidPublicKey(_))
    ));

    // 14f. Reject wrong 2-byte algorithm header (b"ED" instead of b"Ed").
    let mut wrong_header = vec![b'E', b'D'];
    wrong_header.extend_from_slice(&[0u8; 40]);
    let wrong_header_b64 = BASE64_STANDARD.encode(&wrong_header);
    assert!(matches!(
        Keyring::from_custom_pubkey(&wrong_header_b64),
        Err(SignatureError::InvalidPublicKey(_))
    ));

    // 14g. Reject empty spec and 3-line .pub text.
    assert!(matches!(
        Keyring::from_custom_pubkey("   "),
        Err(SignatureError::InvalidPublicKey(_))
    ));
    let three_lines = format!("untrusted comment: ok\n{}\nextra\n", signer.minisign_pubkey);
    assert!(matches!(
        Keyring::from_custom_pubkey(&three_lines),
        Err(SignatureError::InvalidPublicKey(_))
    ));
}

// ---------------------------------------------------------------------------
// 15. End-to-end sync integration: paired source fetch, mirror fallback,
//     closed 404 backdoor, custom source policy matrix, and ADR-0032 v1-only
// ---------------------------------------------------------------------------

mod sync_integration {
    use super::*;
    use async_trait::async_trait;
    use prts_mcp_rust::config::{DataSource, RuntimeConfig};
    use prts_mcp_rust::sync::images_meta::active_generation;
    use prts_mcp_rust::sync::images_sync::{sync_images_with_policy, ImagesSyncOpts};
    use prts_mcp_rust::sync::release::sync_release_with_policy;
    use prts_mcp_rust::sync::signature::SignaturePolicy;
    use prts_mcp_rust::sync::transport::{DownloadStats, Transport, TransportError};
    use prts_mcp_rust::sync::types::{ReleaseSpec, SyncStatus, ZipValidator};
    use sha2::Sha256;
    use std::collections::HashMap;
    use std::io::Write as _;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            let p =
                std::env::temp_dir().join(format!("prts-sig-int-{name}-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        use sha2::Digest as _;
        format!("{:x}", Sha256::digest(bytes))
    }

    fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut cursor);
            let opts: zip::write::SimpleFileOptions = Default::default();
            for (name, data) in entries {
                zip.start_file(*name, opts).unwrap();
                zip.write_all(data).unwrap();
            }
            zip.finish().unwrap();
        }
        cursor.into_inner()
    }

    fn story_zip(marker: &str) -> Vec<u8> {
        zip_of(&[
            ("zh_CN/gamedata/excel/story_review_table.json", b"{}"),
            ("zh_CN/storyinfo.json", marker.as_bytes()),
        ])
    }

    fn png(payload: &str) -> Vec<u8> {
        let mut out = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
        out.extend_from_slice(payload.as_bytes());
        out
    }

    fn signer_policy(signer: &EphemeralSigner) -> SignaturePolicy {
        SignaturePolicy::Required(Keyring::from_custom_pubkey(&signer.minisign_pubkey).unwrap())
    }

    type SourceMap = HashMap<(Option<String>, String), Result<Vec<u8>, String>>;

    /// Multi-source mock transport: tracks per-source (direct / mirror) raw byte
    /// responses so paired `(doc, sig)` fallback and anti-mixing can be proved.
    struct MultiSourceTransport {
        releases: serde_json::Value,
        mirrors: Vec<String>,
        /// Key: (Option<mirror_prefix>, asset_filename) -> Result<Vec<u8>, u16 or network>
        source_bytes: SourceMap,
        /// Payload downloads keyed by asset filename
        downloads: HashMap<String, Vec<u8>>,
        download_calls: Mutex<Vec<String>>,
        source_calls: Mutex<Vec<(Option<String>, String)>>,
    }

    #[async_trait]
    impl Transport for MultiSourceTransport {
        async fn fetch_json(
            &self,
            url: &str,
            _timeout_ms: u64,
        ) -> Result<serde_json::Value, TransportError> {
            if url.starts_with("https://api.github.com/") {
                return Ok(self.releases.clone());
            }
            let file = url.rsplit('/').next().unwrap_or_default().to_string();
            match self.source_bytes.get(&(None, file)) {
                Some(Ok(bytes)) => serde_json::from_slice(bytes)
                    .map_err(|e| TransportError::InvalidJson(e.to_string())),
                Some(Err(code)) if code == "404" => Err(TransportError::AssetNotFound(url.into())),
                Some(Err(msg)) => Err(TransportError::Network(msg.clone())),
                None => Err(TransportError::AssetNotFound(url.into())),
            }
        }

        async fn fetch_bytes_from_source(
            &self,
            url: &str,
            mirror: Option<&str>,
            _timeout_ms: u64,
            limit: u64,
        ) -> Result<Vec<u8>, TransportError> {
            let file = url.rsplit('/').next().unwrap_or_default().to_string();
            self.source_calls
                .lock()
                .unwrap()
                .push((mirror.map(str::to_string), url.to_string()));
            match self.source_bytes.get(&(mirror.map(str::to_string), file)) {
                Some(Ok(bytes)) => {
                    if bytes.len() as u64 > limit {
                        return Err(TransportError::Network(
                            "download exceeds declared length".into(),
                        ));
                    }
                    Ok(bytes.clone())
                }
                Some(Err(code)) if code == "404" => {
                    if mirror.is_none() {
                        Err(TransportError::AssetNotFound(url.into()))
                    } else {
                        Err(TransportError::Http(404))
                    }
                }
                Some(Err(msg)) => Err(TransportError::Network(msg.clone())),
                None => {
                    if mirror.is_none() {
                        Err(TransportError::AssetNotFound(url.into()))
                    } else {
                        Err(TransportError::Http(404))
                    }
                }
            }
        }

        async fn download(
            &self,
            url: &str,
            dest: &Path,
            _timeout_ms: u64,
        ) -> Result<DownloadStats, TransportError> {
            self.download_calls.lock().unwrap().push(url.to_string());
            let file = url.rsplit('/').next().unwrap_or_default();
            let bytes = self
                .downloads
                .get(file)
                .ok_or_else(|| TransportError::AssetNotFound(url.into()))?;
            std::fs::write(dest, bytes).map_err(TransportError::LocalIo)?;
            Ok(DownloadStats {
                bytes: bytes.len() as u64,
                sha256: sha256_hex(bytes),
            })
        }

        async fn download_file_limited(
            &self,
            url: &str,
            dest: &Path,
            timeout_ms: u64,
            limit: u64,
        ) -> Result<u64, TransportError> {
            self.download_limited(url, dest, timeout_ms, limit)
                .await
                .map(|s| s.bytes)
        }

        fn mirrors(&self) -> Vec<String> {
            self.mirrors.clone()
        }
    }

    fn story_spec(dir: &Path, owner: &str, repo: &str) -> ReleaseSpec {
        ReleaseSpec {
            owner: owner.into(),
            repo: repo.into(),
            asset_name: "zh_CN.zip".into(),
            local_zip: dir.join("storyjson/zh_CN.zip"),
            verify_manifest: true,
            validator: ZipValidator::StoryJson,
        }
    }

    #[tokio::test]
    async fn default_source_data_and_datarev_sync_with_sig_and_fail_closed_on_attacks() {
        let signer = EphemeralSigner::generate(0xAA00_0000_0000_0001);
        let rogue = EphemeralSigner::generate(0xBB00_0000_0000_0002);
        let policy = signer_policy(&signer);
        let vid = "26-10-10-00-00-00_abcdef";

        // 1. Both data-* and datarev-* succeed with valid .sig.
        for (tag, rev) in [
            (format!("data-{vid}"), 1u64),
            (format!("datarev-{vid}-r2"), 2u64),
        ] {
            let tmp = TempDir::new("valid-data");
            let spec = story_spec(&tmp.0, "3aKHP", "arknights-data-pipeline");
            let zip = story_zip("{\"v\":1}");
            let manifest = serde_json::to_vec(&json!({
                "contractVersion": "prts-mcp-data/v1",
                "source": {"versionId": vid},
                "publicationRevision": rev,
                "assets": {"zh_CN.zip": {"size": zip.len(), "sha256": sha256_hex(&zip)}},
            }))
            .unwrap();
            let sig =
                signer.sign_prehashed(&manifest, &format!("tag={tag}\tfile=manifest.json"), "\n");
            let transport = MultiSourceTransport {
                releases: json!([{
                    "tag_name": tag,
                    "assets": [
                        {"name": "zh_CN.zip", "browser_download_url": format!("https://github.com/3aKHP/arknights-data-pipeline/releases/download/{tag}/zh_CN.zip")}
                    ]
                }]),
                mirrors: vec![],
                source_bytes: HashMap::from([
                    ((None, "manifest.json".into()), Ok(manifest)),
                    ((None, "manifest.json.sig".into()), Ok(sig)),
                ]),
                downloads: HashMap::from([("zh_CN.zip".into(), zip.clone())]),
                download_calls: Mutex::new(vec![]),
                source_calls: Mutex::new(vec![]),
            };
            let result = sync_release_with_policy(&transport, &spec, true, &policy).await;
            assert_eq!(
                result.status,
                SyncStatus::Updated,
                "{tag}: {:?}",
                result.error
            );
            assert_eq!(std::fs::read(&spec.local_zip).unwrap(), zip);
        }

        // 2. All attack cases fail closed BEFORE downloading the ZIP and keep the prior active ZIP.
        let tag = format!("data-{vid}");
        let zip = story_zip("{\"v\":2}");
        let valid_manifest = serde_json::to_vec(&json!({
            "contractVersion": "prts-mcp-data/v1",
            "source": {"versionId": vid},
            "assets": {"zh_CN.zip": {"size": zip.len(), "sha256": sha256_hex(&zip)}},
        }))
        .unwrap();
        let valid_sig = signer.sign_prehashed(
            &valid_manifest,
            &format!("tag={tag}\tfile=manifest.json"),
            "\n",
        );
        let mut tampered_manifest = valid_manifest.clone();
        tampered_manifest[2] ^= 0x01;
        let rogue_sig = rogue.sign_prehashed(
            &valid_manifest,
            &format!("tag={tag}\tfile=manifest.json"),
            "\n",
        );
        let transplanted_tag_sig = signer.sign_prehashed(
            &valid_manifest,
            "tag=data-26-09-01-00-00-00_000000\tfile=manifest.json",
            "\n",
        );
        let transplanted_file_sig = signer.sign_prehashed(
            &valid_manifest,
            &format!("tag={tag}\tfile=index.json"),
            "\n",
        );

        let attack_cases: Vec<(&str, SourceMap)> = vec![
            (
                "missing sig",
                HashMap::from([
                    ((None, "manifest.json".into()), Ok(valid_manifest.clone())),
                    ((None, "manifest.json.sig".into()), Err("404".into())),
                ]),
            ),
            (
                "corrupt sig",
                HashMap::from([
                    ((None, "manifest.json".into()), Ok(valid_manifest.clone())),
                    (
                        (None, "manifest.json.sig".into()),
                        Ok(b"untrusted comment: raw-secret\ngarbage\n".to_vec()),
                    ),
                ]),
            ),
            (
                "tampered manifest",
                HashMap::from([
                    ((None, "manifest.json".into()), Ok(tampered_manifest)),
                    ((None, "manifest.json.sig".into()), Ok(valid_sig.clone())),
                ]),
            ),
            (
                "rogue key",
                HashMap::from([
                    ((None, "manifest.json".into()), Ok(valid_manifest.clone())),
                    ((None, "manifest.json.sig".into()), Ok(rogue_sig)),
                ]),
            ),
            (
                "tag transplant",
                HashMap::from([
                    ((None, "manifest.json".into()), Ok(valid_manifest.clone())),
                    ((None, "manifest.json.sig".into()), Ok(transplanted_tag_sig)),
                ]),
            ),
            (
                "file transplant",
                HashMap::from([
                    ((None, "manifest.json".into()), Ok(valid_manifest.clone())),
                    (
                        (None, "manifest.json.sig".into()),
                        Ok(transplanted_file_sig),
                    ),
                ]),
            ),
            (
                "manifest 404 on data-* (backdoor closed)",
                HashMap::from([
                    ((None, "manifest.json".into()), Err("404".into())),
                    ((None, "manifest.json.sig".into()), Ok(valid_sig)),
                ]),
            ),
        ];

        for (label, source_bytes) in attack_cases {
            let tmp = TempDir::new("attack");
            let spec = story_spec(&tmp.0, "3aKHP", "arknights-data-pipeline");
            let old_zip = story_zip("{\"v\":0}");
            std::fs::create_dir_all(spec.local_zip.parent().unwrap()).unwrap();
            std::fs::write(&spec.local_zip, &old_zip).unwrap();

            let transport = MultiSourceTransport {
                releases: json!([{
                    "tag_name": tag,
                    "assets": [
                        {"name": "zh_CN.zip", "browser_download_url": format!("https://github.com/3aKHP/arknights-data-pipeline/releases/download/{tag}/zh_CN.zip")}
                    ]
                }]),
                mirrors: vec![],
                source_bytes,
                downloads: HashMap::from([("zh_CN.zip".into(), zip.clone())]),
                download_calls: Mutex::new(vec![]),
                source_calls: Mutex::new(vec![]),
            };
            let result = sync_release_with_policy(&transport, &spec, true, &policy).await;
            assert_eq!(result.status, SyncStatus::OfflineFallback, "{label}");
            assert!(
                transport.download_calls.lock().unwrap().is_empty(),
                "{label}: ZIP must never be downloaded before signature verification passes"
            );
            assert_eq!(
                std::fs::read(&spec.local_zip).unwrap(),
                old_zip,
                "{label}: prior active ZIP must remain untouched"
            );
            let err = result.error.unwrap_or_default();
            assert!(!err.contains("github.com"), "{label}: URL leaked in {err}");
            assert!(
                !err.contains("raw-secret"),
                "{label}: raw sig leaked in {err}"
            );
        }
    }

    #[tokio::test]
    async fn malicious_mirror_falls_back_to_healthy_mirror_and_never_mixes_across_sources() {
        let signer = EphemeralSigner::generate(0xCC00_0000_0000_0003);
        let policy = signer_policy(&signer);
        let vid = "26-10-11-00-00-00_123456";
        let tag = format!("data-{vid}");
        let zip = story_zip("{\"healthy\":true}");
        let valid_manifest = serde_json::to_vec(&json!({
            "contractVersion": "prts-mcp-data/v1",
            "source": {"versionId": vid},
            "assets": {"zh_CN.zip": {"size": zip.len(), "sha256": sha256_hex(&zip)}},
        }))
        .unwrap();
        let valid_sig = signer.sign_prehashed(
            &valid_manifest,
            &format!("tag={tag}\tfile=manifest.json"),
            "\n",
        );
        let evil_manifest = serde_json::to_vec(&json!({
            "contractVersion": "prts-mcp-data/v1",
            "source": {"versionId": vid},
            "assets": {"zh_CN.zip": {"size": 1, "sha256": "0".repeat(64)}},
        }))
        .unwrap();

        let mirror_evil = "https://evil.mirror.example".to_string();
        let mirror_good = "https://good.mirror.example".to_string();

        // Case A: Direct unreachable, mirror #1 tampers manifest (or strips sig), mirror #2 healthy -> succeeds!
        for (case_name, evil_sig) in [
            ("evil mirror tampered sig", Ok(valid_sig.clone())),
            ("evil mirror stripped sig", Err("404".into())),
        ] {
            let tmp = TempDir::new("mirror-fallback");
            let spec = story_spec(&tmp.0, "3aKHP", "arknights-data-pipeline");
            let transport = MultiSourceTransport {
                releases: json!([{
                    "tag_name": tag,
                    "assets": [
                        {"name": "zh_CN.zip", "browser_download_url": format!("https://github.com/3aKHP/arknights-data-pipeline/releases/download/{tag}/zh_CN.zip")}
                    ]
                }]),
                mirrors: vec![mirror_evil.clone(), mirror_good.clone()],
                source_bytes: HashMap::from([
                    ((None, "manifest.json".into()), Err("direct offline".into())),
                    (
                        (Some(mirror_evil.clone()), "manifest.json".into()),
                        Ok(evil_manifest.clone()),
                    ),
                    (
                        (Some(mirror_evil.clone()), "manifest.json.sig".into()),
                        evil_sig,
                    ),
                    (
                        (Some(mirror_good.clone()), "manifest.json".into()),
                        Ok(valid_manifest.clone()),
                    ),
                    (
                        (Some(mirror_good.clone()), "manifest.json.sig".into()),
                        Ok(valid_sig.clone()),
                    ),
                ]),
                downloads: HashMap::from([("zh_CN.zip".into(), zip.clone())]),
                download_calls: Mutex::new(vec![]),
                source_calls: Mutex::new(vec![]),
            };
            let result = sync_release_with_policy(&transport, &spec, true, &policy).await;
            assert_eq!(
                result.status,
                SyncStatus::Updated,
                "{case_name}: {:?}",
                result.error
            );
            assert_eq!(std::fs::read(&spec.local_zip).unwrap(), zip);
        }

        // Case B: Anti-mix-and-match — direct has ONLY manifest.json, mirror #1 has ONLY manifest.json.sig.
        // Must NEVER combine manifest from direct with sig from mirror #1!
        let tmp = TempDir::new("no-cross-mix");
        let spec = story_spec(&tmp.0, "3aKHP", "arknights-data-pipeline");
        let old_zip = story_zip("{\"old\":true}");
        std::fs::create_dir_all(spec.local_zip.parent().unwrap()).unwrap();
        std::fs::write(&spec.local_zip, &old_zip).unwrap();
        let transport = MultiSourceTransport {
            releases: json!([{
                "tag_name": tag,
                "assets": [
                    {"name": "zh_CN.zip", "browser_download_url": format!("https://github.com/3aKHP/arknights-data-pipeline/releases/download/{tag}/zh_CN.zip")}
                ]
            }]),
            mirrors: vec![mirror_good.clone()],
            source_bytes: HashMap::from([
                ((None, "manifest.json".into()), Ok(valid_manifest)),
                ((None, "manifest.json.sig".into()), Err("404".into())),
                (
                    (Some(mirror_good.clone()), "manifest.json".into()),
                    Err("404".into()),
                ),
                (
                    (Some(mirror_good), "manifest.json.sig".into()),
                    Ok(valid_sig),
                ),
            ]),
            downloads: HashMap::from([("zh_CN.zip".into(), zip)]),
            download_calls: Mutex::new(vec![]),
            source_calls: Mutex::new(vec![]),
        };
        let result = sync_release_with_policy(&transport, &spec, true, &policy).await;
        assert_eq!(result.status, SyncStatus::OfflineFallback);
        assert!(transport.download_calls.lock().unwrap().is_empty());
        assert_eq!(std::fs::read(&spec.local_zip).unwrap(), old_zip);
    }

    #[tokio::test]
    async fn images_v1_signing_falls_back_across_mirrors_and_ignores_newer_images2() {
        let signer = EphemeralSigner::generate(0xDD00_0000_0000_0004);
        let policy = signer_policy(&signer);
        let base = "26-01-01-00-00-00_base";
        let cur = "26-02-01-00-00-00_cur";
        let v1_tag = format!("images-{cur}");
        let v2_tag = "images2-26-09-01-00-00-00_newer";

        let img_large = png("amiya:large");
        let img_preview = png("amiya:preview");
        let index_bytes = serde_json::to_vec(&json!({
            "schemaVersion": "akdp-images/v1",
            "baselineVersion": base,
            "currentVersion": cur,
            "shards": {
                "chararts-large": "chararts-large.zip",
                "chararts-preview": "chararts-preview.zip",
                "skinpack-large": "skinpack-large.zip",
                "skinpack-preview": "skinpack-preview.zip",
            },
            "artworks": {
                "char_002_amiya#1": {
                    "kind": "base", "shard": "chararts", "sinceVersion": base,
                    "large": {"file": "chararts/char_002_amiya#1.large.png", "w": 1024, "h": 1024, "bytes": img_large.len(), "sha256": sha256_hex(&img_large)},
                    "preview": {"file": "chararts/char_002_amiya#1.preview.png", "w": 256, "h": 256, "bytes": img_preview.len(), "sha256": sha256_hex(&img_preview)},
                }
            }
        }))
        .unwrap();
        let valid_sig = signer.sign_prehashed(
            &index_bytes,
            &format!("tag={v1_tag}\tfile=index.json"),
            "\n",
        );

        let gh = |tag: &str, name: &str| {
            format!(
                "https://github.com/3aKHP/arknights-data-pipeline/releases/download/{tag}/{name}"
            )
        };
        let releases = json!([
            {
                "tag_name": v2_tag,
                "created_at": "2026-09-01T00:00:00Z",
                "assets": [{"name": "index.json", "browser_download_url": gh(v2_tag, "index.json")}]
            },
            {
                "tag_name": v1_tag,
                "created_at": "2026-02-01T00:00:00Z",
                "assets": [
                    {"name": "index.json", "browser_download_url": gh(&v1_tag, "index.json")},
                    {"name": "index.json.sig", "browser_download_url": gh(&v1_tag, "index.json.sig")},
                    {"name": format!("images-delta-{cur}.zip"), "browser_download_url": gh(&v1_tag, &format!("images-delta-{cur}.zip"))},
                ]
            },
            {
                "tag_name": format!("images-baseline-{base}"),
                "created_at": "2026-01-01T00:00:00Z",
                "assets": []
            }
        ]);

        let mirror_bad = "https://bad.images.example".to_string();
        let mirror_good = "https://good.images.example".to_string();

        // Direct offline, mirror_bad strips index.json.sig, mirror_good has valid pair -> succeeds on v1, ignores images2-*!
        let tmp = TempDir::new("images-sig");
        let transport = MultiSourceTransport {
            releases: releases.clone(),
            mirrors: vec![mirror_bad.clone(), mirror_good.clone()],
            source_bytes: HashMap::from([
                ((None, "index.json".into()), Err("direct down".into())),
                (
                    (Some(mirror_bad.clone()), "index.json".into()),
                    Ok(index_bytes.clone()),
                ),
                (
                    (Some(mirror_bad), "index.json.sig".into()),
                    Err("404".into()),
                ),
                (
                    (Some(mirror_good.clone()), "index.json".into()),
                    Ok(index_bytes.clone()),
                ),
                ((Some(mirror_good), "index.json.sig".into()), Ok(valid_sig)),
            ]),
            downloads: HashMap::from([
                (
                    "chararts-large.zip".into(),
                    zip_of(&[("chararts/char_002_amiya#1.large.png", &img_large)]),
                ),
                (
                    "chararts-preview.zip".into(),
                    zip_of(&[("chararts/char_002_amiya#1.preview.png", &img_preview)]),
                ),
                ("skinpack-large.zip".into(), zip_of(&[])),
                ("skinpack-preview.zip".into(), zip_of(&[])),
                (format!("images-delta-{cur}.zip"), zip_of(&[])),
            ]),
            download_calls: Mutex::new(vec![]),
            source_calls: Mutex::new(vec![]),
        };
        let result = sync_images_with_policy(
            &tmp.0,
            &transport,
            ImagesSyncOpts {
                include_original: false,
                force_check: true,
            },
            &DataSource::default(),
            &policy,
        )
        .await;
        assert_eq!(result.status, SyncStatus::Updated, "{:?}", result.error);
        assert_eq!(result.commit_sha.as_deref(), Some(cur));
        assert!(active_generation(&tmp.0).is_some());
        assert!(
            transport
                .source_calls
                .lock()
                .unwrap()
                .iter()
                .all(|(_, url)| !url.contains("images2-")),
            "images2-* must never be fetched"
        );
        assert!(
            transport
                .download_calls
                .lock()
                .unwrap()
                .iter()
                .all(|url| !url.contains("images2-")),
            "images2-* payloads must never be downloaded"
        );

        // Next sync with corrupted signature fails closed BEFORE downloading shards and keeps prior generation.
        let before_gen = active_generation(&tmp.0).unwrap();
        let cur2 = "26-03-01-00-00-00_cur2";
        let v1_tag2 = format!("images-{cur2}");
        let fail_transport = MultiSourceTransport {
            releases: json!([{
                "tag_name": v1_tag2,
                "created_at": "2026-03-01T00:00:00Z",
                "assets": [
                    {"name": "index.json", "browser_download_url": gh(&v1_tag2, "index.json")},
                    {"name": "index.json.sig", "browser_download_url": gh(&v1_tag2, "index.json.sig")},
                ]
            }]),
            mirrors: vec![],
            source_bytes: HashMap::from([
                ((None, "index.json".into()), Ok(index_bytes)),
                (
                    (None, "index.json.sig".into()),
                    Ok(b"untrusted comment: bad\nbad\n".to_vec()),
                ),
            ]),
            downloads: HashMap::new(),
            download_calls: Mutex::new(vec![]),
            source_calls: Mutex::new(vec![]),
        };
        let fail_res = sync_images_with_policy(
            &tmp.0,
            &fail_transport,
            ImagesSyncOpts {
                include_original: false,
                force_check: true,
            },
            &DataSource::default(),
            &policy,
        )
        .await;
        assert_eq!(fail_res.status, SyncStatus::OfflineFallback);
        assert!(fail_transport.download_calls.lock().unwrap().is_empty());
        assert_eq!(active_generation(&tmp.0).unwrap(), before_gen);
    }

    #[tokio::test]
    async fn custom_source_policy_matrix_and_default_source_pubkey_rejection() {
        let custom_signer = EphemeralSigner::generate(0xEE00_0000_0000_0005);
        let other_signer = EphemeralSigner::generate(0xFF00_0000_0000_0006);

        // 1. Default source + PRTS_DATA_SOURCE_PUBKEY is rejected at config resolution.
        assert!(RuntimeConfig::try_from_lookup(|k| match k {
            "PRTS_DATA_SOURCE_PUBKEY" => Some(custom_signer.minisign_pubkey.clone()),
            _ => None,
        })
        .is_err());
        assert!(RuntimeConfig::try_from_lookup(|k| match k {
            "PRTS_DATA_SOURCE_REPO" => Some("3aKHP/arknights-data-pipeline".into()),
            "PRTS_DATA_SOURCE_PUBKEY" => Some(custom_signer.minisign_pubkey.clone()),
            _ => None,
        })
        .is_err());

        // 2. Custom source without PRTS_DATA_SOURCE_PUBKEY -> DisabledCustomSource, unsigned sync works.
        let unsigned_cfg = RuntimeConfig::try_from_lookup(|k| match k {
            "PRTS_DATA_SOURCE_REPO" => Some("team/custom-mirror".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(
            unsigned_cfg.signature_policy,
            SignaturePolicy::DisabledCustomSource
        );

        let vid = "26-10-12-00-00-00_abcdef";
        let tag = format!("data-{vid}");
        let zip = story_zip("{\"custom\":true}");
        let manifest = serde_json::to_vec(&json!({
            "contractVersion": "prts-mcp-data/v1",
            "source": {"versionId": vid},
            "assets": {"zh_CN.zip": {"size": zip.len(), "sha256": sha256_hex(&zip)}},
        }))
        .unwrap();
        let make_transport = |sig: Result<Vec<u8>, String>| MultiSourceTransport {
            releases: json!([{
                "tag_name": tag,
                "assets": [
                    {"name": "zh_CN.zip", "browser_download_url": format!("https://github.com/team/custom-mirror/releases/download/{tag}/zh_CN.zip")}
                ]
            }]),
            mirrors: vec![],
            source_bytes: HashMap::from([
                ((None, "manifest.json".into()), Ok(manifest.clone())),
                ((None, "manifest.json.sig".into()), sig),
            ]),
            downloads: HashMap::from([("zh_CN.zip".into(), zip.clone())]),
            download_calls: Mutex::new(vec![]),
            source_calls: Mutex::new(vec![]),
        };

        let tmp1 = TempDir::new("custom-unsigned");
        let spec1 = story_spec(&tmp1.0, "team", "custom-mirror");
        let res = sync_release_with_policy(
            &make_transport(Err("404".into())),
            &spec1,
            true,
            &unsigned_cfg.signature_policy,
        )
        .await;
        assert_eq!(res.status, SyncStatus::Updated);

        // 3. Custom source WITH PRTS_DATA_SOURCE_PUBKEY -> fail-closed enforcement!
        let signed_cfg = RuntimeConfig::try_from_lookup(|k| match k {
            "PRTS_DATA_SOURCE_REPO" => Some("team/custom-mirror".into()),
            "PRTS_DATA_SOURCE_PUBKEY" => Some(custom_signer.minisign_pubkey.clone()),
            _ => None,
        })
        .unwrap();
        assert!(signed_cfg.signature_policy.is_required());

        // Missing sig -> rejected.
        let tmp2 = TempDir::new("custom-signed-missing");
        let spec2 = story_spec(&tmp2.0, "team", "custom-mirror");
        let res = sync_release_with_policy(
            &make_transport(Err("404".into())),
            &spec2,
            true,
            &signed_cfg.signature_policy,
        )
        .await;
        assert_eq!(res.status, SyncStatus::NoData);

        // Wrong key sig -> rejected.
        let wrong_sig =
            other_signer.sign_prehashed(&manifest, &format!("tag={tag}\tfile=manifest.json"), "\n");
        let res = sync_release_with_policy(
            &make_transport(Ok(wrong_sig)),
            &spec2,
            true,
            &signed_cfg.signature_policy,
        )
        .await;
        assert_eq!(res.status, SyncStatus::NoData);

        // Matching custom key sig -> succeeds!
        let good_sig = custom_signer.sign_prehashed(
            &manifest,
            &format!("tag={tag}\tfile=manifest.json"),
            "\n",
        );
        let res = sync_release_with_policy(
            &make_transport(Ok(good_sig)),
            &spec2,
            true,
            &signed_cfg.signature_policy,
        )
        .await;
        assert_eq!(res.status, SyncStatus::Updated);
    }

    #[tokio::test]
    async fn sqlite_sync_enforces_signature_before_download_and_falls_back_across_mirrors() {
        let signer = EphemeralSigner::generate(0xAA11_BB22_CC33_DD44);
        let policy = signer_policy(&signer);
        let vid = "26-10-15-00-00-00_fedcba";
        let tag = format!("datarev-{vid}-r2");
        let gh = |name: &str| {
            format!(
                "https://github.com/3aKHP/arknights-data-pipeline/releases/download/{tag}/{name}"
            )
        };

        // 1. Missing manifest.json.sig in release assets fails closed before any .sqlite.gz download.
        let tmp = TempDir::new("sqlite-sig-missing");
        let missing_sig_transport = MultiSourceTransport {
            releases: json!([{
                "tag_name": tag,
                "assets": [
                    {"name": "manifest.json", "browser_download_url": gh("manifest.json")},
                    {"name": "zh_CN.sqlite.gz", "browser_download_url": gh("zh_CN.sqlite.gz")},
                ]
            }]),
            mirrors: vec![],
            source_bytes: HashMap::new(),
            downloads: HashMap::new(),
            download_calls: Mutex::new(vec![]),
            source_calls: Mutex::new(vec![]),
        };
        let err = prts_mcp_rust::sync::database::sync_with_policy(
            &missing_sig_transport,
            &tmp.0,
            prts_mcp_rust::config::ValidationMode::Normal,
            &DataSource::default(),
            &policy,
        )
        .await
        .unwrap_err();
        assert!(err.contains("manifest.json.sig"), "{err}");
        assert!(missing_sig_transport
            .download_calls
            .lock()
            .unwrap()
            .is_empty());

        // 2. Evil mirror #1 strips/tampers sig -> falls back to healthy mirror #2,
        //    verifies signature, and reaches manifest validation (fails on invalid schema,
        //    proving mirror #2's verified manifest was parsed, with zero downloads).
        let mirror_evil = "https://evil-sqlite.example".to_string();
        let mirror_good = "https://good-sqlite.example".to_string();
        let signed_manifest = serde_json::to_vec(&json!({
            "contractVersion": "prts-mcp-data/v1",
            "source": {"versionId": vid},
            "publicationRevision": 2,
            "assets": {},
            "sqlite": {"schemaVersion": "invalid-on-purpose"},
        }))
        .unwrap();
        let valid_sig = signer.sign_prehashed(
            &signed_manifest,
            &format!("tag={tag}\tfile=manifest.json"),
            "\n",
        );
        let fallback_transport = MultiSourceTransport {
            releases: json!([{
                "tag_name": tag,
                "assets": [
                    {"name": "manifest.json", "browser_download_url": gh("manifest.json")},
                    {"name": "manifest.json.sig", "browser_download_url": gh("manifest.json.sig")},
                    {"name": "zh_CN.sqlite.gz", "browser_download_url": gh("zh_CN.sqlite.gz")},
                ]
            }]),
            mirrors: vec![mirror_evil.clone(), mirror_good.clone()],
            source_bytes: HashMap::from([
                ((None, "manifest.json".into()), Err("direct offline".into())),
                (
                    (Some(mirror_evil.clone()), "manifest.json".into()),
                    Ok(b"{\"tampered\":true}".to_vec()),
                ),
                (
                    (Some(mirror_evil), "manifest.json.sig".into()),
                    Ok(valid_sig.clone()),
                ),
                (
                    (Some(mirror_good.clone()), "manifest.json".into()),
                    Ok(signed_manifest),
                ),
                (
                    (Some(mirror_good), "manifest.json.sig".into()),
                    Ok(valid_sig),
                ),
            ]),
            downloads: HashMap::new(),
            download_calls: Mutex::new(vec![]),
            source_calls: Mutex::new(vec![]),
        };
        let tmp2 = TempDir::new("sqlite-sig-fallback");
        let err = prts_mcp_rust::sync::database::sync_with_policy(
            &fallback_transport,
            &tmp2.0,
            prts_mcp_rust::config::ValidationMode::Normal,
            &DataSource::default(),
            &policy,
        )
        .await
        .unwrap_err();
        assert!(
            !err.contains("signature"),
            "mirror #2 should pass signature check and reach DatabaseManifest validation: {err}"
        );
        assert!(fallback_transport.download_calls.lock().unwrap().is_empty());
    }
}
