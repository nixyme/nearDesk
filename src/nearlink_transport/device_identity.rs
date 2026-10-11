//! Convert the existing sodium device key without generating or rotating its identity.

use hbb_common::{anyhow::anyhow, nearlink_engine::Identity, ResultType};

pub(super) fn from_key_pair(secret: &[u8], public: &[u8]) -> ResultType<Identity> {
    if secret.len() != 64 || public.len() != 32 || &secret[32..] != public {
        return Err(anyhow!(
            "device key pair is not a consistent sodium Ed25519 pair"
        ));
    }
    // RFC 5958 / RFC 8410 OneAsymmetricKey v2 (version INTEGER 1). ring's checked
    // importer requires the public key, and verifies it against the seed. The previous
    // seed-only v1 wrapper was always rejected; do not weaken the importer to accept it.
    let mut pkcs8 = Vec::with_capacity(83);
    pkcs8.extend_from_slice(&[
        0x30, 0x51, 0x02, 0x01, 0x01, // SEQUENCE, version 1
        0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, // Ed25519 AlgorithmIdentifier
        0x04, 0x22, 0x04, 0x20, // nested OCTET STRING containing the seed
    ]);
    pkcs8.extend_from_slice(&secret[..32]);
    pkcs8.extend_from_slice(&[0x81, 0x21, 0x00]); // [1] IMPLICIT BIT STRING, no unused bits
    pkcs8.extend_from_slice(public);
    Identity::from_pkcs8(&pkcs8)
        .map_err(|e| anyhow!("device signing seed and registered public key do not agree: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbb_common::sodiumoxide::crypto::sign::{keypair_from_seed, Seed};

    #[test]
    fn retains_existing_identity_and_can_reload_its_encoding() {
        let (public, secret) = keypair_from_seed(&Seed([7; 32]));
        let identity = from_key_pair(&secret.0, &public.0).unwrap();
        assert_eq!(identity.public_key(), public.0);
        let restored = Identity::from_pkcs8(&identity.to_pkcs8()).unwrap();
        assert_eq!(restored.public_key(), public.0);
    }

    #[test]
    fn rejects_corrupt_lengths_seed_and_public_key() {
        let (public, secret) = keypair_from_seed(&Seed([7; 32]));
        assert!(from_key_pair(&secret.0[..32], &public.0).is_err());
        assert!(from_key_pair(&secret.0, &public.0[..31]).is_err());
        let mut changed = secret.0;
        changed[0] ^= 1;
        assert!(from_key_pair(&changed, &public.0).is_err());
        let mut wrong_public = public.0;
        wrong_public[0] ^= 1;
        assert!(from_key_pair(&secret.0, &wrong_public).is_err());
        changed = secret.0;
        changed[32] ^= 1;
        assert!(from_key_pair(&changed, &public.0).is_err());
    }
}
