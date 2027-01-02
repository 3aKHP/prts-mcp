//! Ephemeral in-memory Ed25519 signing fixture for integration tests.
//!
//! Generates fresh test keypairs in memory using `ring` and produces standard
//! prehashed Minisign (`ED`) detached signatures compatible with ADR-0031.

#![allow(dead_code)]

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use blake2::{Blake2b512, Digest};
use prts_mcp_rust::sync::signature::{Keyring, SignaturePolicy};
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair};

pub struct EphemeralSigner {
    keypair: Ed25519KeyPair,
    keynum: [u8; 8],
    pub key_id: String,
    pub minisign_pubkey: String,
}

impl EphemeralSigner {
    pub fn generate(keynum_u64: u64) -> Self {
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

    pub fn keyring(&self) -> Keyring {
        Keyring::from_custom_pubkey(&self.minisign_pubkey).expect("valid ephemeral pubkey")
    }

    pub fn policy(&self) -> SignaturePolicy {
        SignaturePolicy::Required(self.keyring())
    }

    pub fn sign(&self, payload: &[u8], tag: &str, file: &str) -> Vec<u8> {
        let tc = format!("tag={tag}\tfile={file}");
        self.sign_with_comment(payload, &tc, "\n")
    }

    pub fn sign_with_comment(&self, payload: &[u8], trusted_comment: &str, eol: &str) -> Vec<u8> {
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
}
