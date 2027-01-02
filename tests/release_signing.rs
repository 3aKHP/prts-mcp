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
