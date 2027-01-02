// Ephemeral Minisign prehashed (ED / BLAKE2b-512) Ed25519 signer for local
// sync probes, lifecycle harnesses, and benchmarks (never uses production keys).
import assert from "node:assert/strict";
import { createHash, generateKeyPairSync, randomBytes, sign } from "node:crypto";

export function createEphemeralSigner({
  keynum = randomBytes(8),
  untrustedComment = "ephemeral test signature",
} = {}) {
  const keyId = Buffer.isBuffer(keynum) ? keynum : Buffer.from(keynum);
  assert.equal(keyId.length, 8, "Minisign keynum must be exactly 8 bytes");
  const { publicKey, privateKey } = generateKeyPairSync("ed25519");
  // SPKI DER for Ed25519 ends with the 32-byte raw public key.
  const spki = publicKey.export({ type: "spki", format: "der" });
  const rawPub = spki.subarray(spki.length - 32);
  assert.equal(rawPub.length, 32, "Unexpected Ed25519 SPKI key length");
  const pubkey = Buffer.concat([Buffer.from("Ed", "ascii"), keyId, rawPub]).toString("base64");

  function signDocument(payload, tag, file = "manifest.json") {
    assert(typeof tag === "string" && tag.length > 0, "tag must be a non-empty string");
    assert(typeof file === "string" && file.length > 0, "file must be a non-empty string");
    const bytes = Buffer.isBuffer(payload) ? payload : Buffer.from(payload);
    const digest = createHash("blake2b512").update(bytes).digest();
    const mainSig = sign(null, digest, privateKey);
    const sigBlob = Buffer.concat([Buffer.from("ED", "ascii"), keyId, mainSig]);
    const trustedComment = `tag=${tag}\tfile=${file}`;
    const globalMsg = Buffer.concat([mainSig, Buffer.from(trustedComment, "utf8")]);
    const globalSig = sign(null, globalMsg, privateKey);
    return [
      `untrusted comment: ${untrustedComment}`,
      sigBlob.toString("base64"),
      `trusted comment: ${trustedComment}`,
      globalSig.toString("base64"),
      "",
    ].join("\n");
  }

  return {
    pubkey,
    signDocument,
    signManifest(payload, tag) {
      return signDocument(payload, tag, "manifest.json");
    },
    signIndex(payload, tag) {
      return signDocument(payload, tag, "index.json");
    },
  };
}
