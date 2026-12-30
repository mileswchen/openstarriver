//! WI-268: ed25519 manifest signature verification + trust assessment.
//!
//! The signature lives in `ui/manifest.json` (`signature: { publicKey, value }`,
//! both base64). The signed payload is the manifest body with the `signature`
//! key removed, canonicalized to compact JSON with recursively sorted object
//! keys — key order is the only cross-serializer instability, so sorting makes
//! the payload deterministic. A declared signature MUST verify at install/update
//! (fail-at-install); trust is a separate, user-managed assurance label.

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A manifest's embedded ed25519 signature. `publicKey` is the base64 32-byte
/// verifying key; `value` is the base64 64-byte signature over the canonical body.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ManifestSignature {
    #[serde(rename = "publicKey", alias = "public_key")]
    pub public_key: String,
    pub value: String,
}

/// Persisted + wire signature status strings.
pub const STATUS_UNSIGNED: &str = "unsigned";
pub const STATUS_SIGNED_TRUSTED: &str = "signed-trusted";
pub const STATUS_SIGNED_UNTRUSTED: &str = "signed-untrusted";

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

/// Recursively sort object keys so the canonical payload is serializer-independent.
fn sort_keys(v: &Value) -> Value {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut sorted = serde_json::Map::new();
            for k in keys {
                sorted.insert(k.clone(), sort_keys(&map[k]));
            }
            Value::Object(sorted)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(sort_keys).collect()),
        other => other.clone(),
    }
}

/// Canonical signed payload: manifest minus `signature`, keys sorted, compact JSON.
pub fn canonical_manifest_bytes(manifest: &Value) -> Vec<u8> {
    let mut clone = manifest.clone();
    if let Value::Object(map) = &mut clone {
        map.remove("signature");
    }
    serde_json::to_vec(&sort_keys(&clone)).unwrap_or_default()
}

/// Decode + validate a base64 ed25519 public key (32 bytes, valid curve point).
pub fn decode_public_key(public_key: &str) -> anyhow::Result<[u8; 32]> {
    use ed25519_dalek::VerifyingKey;
    let bytes = b64()
        .decode(public_key.trim())
        .map_err(|e| anyhow::anyhow!("invalid base64 public key: {e}"))?;
    let arr: [u8; 32] = bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("public key must be 32 bytes"))?;
    VerifyingKey::from_bytes(&arr)
        .map_err(|e| anyhow::anyhow!("invalid ed25519 public key: {e}"))?;
    Ok(arr)
}

/// Verify the embedded signature over the canonical body. `Ok(true)` = valid,
/// `Ok(false)` = crypto check failed, `Err` = malformed encoding/lengths (callers
/// treat both as a hard rejection).
pub fn verify_manifest_signature(manifest: &Value, sig: &ManifestSignature) -> anyhow::Result<bool> {
    use ed25519_dalek::{Signature, VerifyingKey};
    let pk_arr = decode_public_key(&sig.public_key)?;
    let sig_bytes = b64()
        .decode(sig.value.trim())
        .map_err(|e| anyhow::anyhow!("signature.value: invalid base64: {e}"))?;
    let sig_arr: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("signature.value must be 64 bytes"))?;
    let key = VerifyingKey::from_bytes(&pk_arr)
        .map_err(|e| anyhow::anyhow!("invalid ed25519 public key: {e}"))?;
    let signature = Signature::from_bytes(&sig_arr);
    let payload = canonical_manifest_bytes(manifest);
    Ok(key.verify_strict(&payload, &signature).is_ok())
}

/// Assess a manifest's signature against the trusted public keys. `manifest` is
/// the raw `ui/manifest.json` Value (None for pure-skill plugins → unsigned).
/// A declared signature must verify or this bails (fail-at-install); a valid
/// signature is `signed-trusted` iff its key is trusted, else `signed-untrusted`.
pub fn assess_signature(manifest: Option<&Value>, trusted_keys: &[String]) -> anyhow::Result<&'static str> {
    let Some(manifest) = manifest else {
        return Ok(STATUS_UNSIGNED);
    };
    let sig = match manifest.get("signature") {
        None | Some(Value::Null) => return Ok(STATUS_UNSIGNED),
        Some(v) => serde_json::from_value::<ManifestSignature>(v.clone())
            .map_err(|e| anyhow::anyhow!("manifest.signature malformed: {e}"))?,
    };
    if !verify_manifest_signature(manifest, &sig)? {
        anyhow::bail!("manifest signature verification failed (tampered manifest or wrong key)");
    }
    let pk = decode_public_key(&sig.public_key)?;
    let trusted = trusted_keys
        .iter()
        .any(|k| decode_public_key(k).map(|b| b == pk).unwrap_or(false));
    Ok(if trusted { STATUS_SIGNED_TRUSTED } else { STATUS_SIGNED_UNTRUSTED })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use serde_json::json;

    fn signed_manifest(seed: u8) -> (Value, String) {
        let sk = SigningKey::from_bytes(&[seed; 32]);
        let pk_b64 = b64().encode(sk.verifying_key().to_bytes());
        let mut manifest = json!({
            "entry": "index.html",
            "tabs": [{"id": "board", "title": "Board"}],
            "permissions": ["task:run"],
        });
        let payload = canonical_manifest_bytes(&manifest);
        let sig = sk.sign(&payload);
        manifest["signature"] = json!({ "publicKey": pk_b64, "value": b64().encode(sig.to_bytes()) });
        (manifest, pk_b64)
    }

    #[test]
    fn canonical_removes_signature_and_sorts_keys() {
        let a = json!({"b": 1, "a": {"z": 2, "y": 3}, "signature": {"value": "x"}});
        let b = json!({"a": {"y": 3, "z": 2}, "b": 1});
        assert_eq!(canonical_manifest_bytes(&a), canonical_manifest_bytes(&b));
        assert!(!String::from_utf8_lossy(&canonical_manifest_bytes(&a)).contains("signature"));
    }

    #[test]
    fn valid_signature_verifies_and_tampering_fails() {
        let (manifest, _pk) = signed_manifest(7);
        let sig: ManifestSignature = serde_json::from_value(manifest["signature"].clone()).unwrap();
        assert!(verify_manifest_signature(&manifest, &sig).unwrap());
        // Tamper the body → verification fails.
        let mut tampered = manifest.clone();
        tampered["permissions"] = json!(["danger-full-access"]);
        assert!(!verify_manifest_signature(&tampered, &sig).unwrap());
        // Tamper the signature → fails.
        let mut bad_sig = sig.clone();
        bad_sig.value = b64().encode([0u8; 64]);
        assert!(!verify_manifest_signature(&manifest, &bad_sig).unwrap());
    }

    #[test]
    fn malformed_encoding_is_a_hard_error() {
        let (manifest, _pk) = signed_manifest(7);
        let mut sig: ManifestSignature = serde_json::from_value(manifest["signature"].clone()).unwrap();
        sig.public_key = "not-base64!!!".into();
        assert!(verify_manifest_signature(&manifest, &sig).is_err());
        sig.public_key = b64().encode([1u8; 31]); // wrong length
        assert!(verify_manifest_signature(&manifest, &sig).is_err());
    }

    #[test]
    fn assess_covers_unsigned_trusted_untrusted_and_rejects_invalid() {
        assert_eq!(assess_signature(None, &[]).unwrap(), STATUS_UNSIGNED);
        let unsigned = json!({"entry": "index.html", "tabs": []});
        assert_eq!(assess_signature(Some(&unsigned), &[]).unwrap(), STATUS_UNSIGNED);

        let (manifest, pk) = signed_manifest(7);
        assert_eq!(assess_signature(Some(&manifest), &[]).unwrap(), STATUS_SIGNED_UNTRUSTED);
        assert_eq!(assess_signature(Some(&manifest), &[pk.clone()]).unwrap(), STATUS_SIGNED_TRUSTED);

        let mut tampered = manifest.clone();
        tampered["entry"] = json!("evil.html");
        assert!(assess_signature(Some(&tampered), &[pk]).is_err());
    }
}
