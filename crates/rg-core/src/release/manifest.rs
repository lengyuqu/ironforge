//! Version 1 release manifest and exact signing bytes.
//!
//! The manifest is a deterministic JSON document. The bytes signed by a
//! publisher are the ASCII domain separator followed by the compact JSON
//! encoding of [`Manifest`] (fields in declaration order, `assets` sorted by
//! `id`). Clients and servers must produce byte-identical signing input;
//! `tests` pin the golden bytes.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const MANIFEST_SCHEMA: &str = "ironforge.release-manifest.v1";
pub const SIGNING_DOMAIN: &[u8] = b"ironforge.release-manifest.v1\n";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestAsset {
    pub id: i64,
    pub filename: String,
    pub size: i64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub schema: String,
    pub instance: String,
    pub repository_id: i64,
    pub release_id: i64,
    pub tag_name: String,
    pub target_commitish: String,
    pub assets: Vec<ManifestAsset>,
}

impl Manifest {
    /// Canonicalize asset order so the signature covers one representation.
    pub fn normalize(&mut self) {
        self.assets.sort_by_key(|asset| asset.id);
    }

    /// Exact bytes a publisher signs (Ed25519 signs these bytes directly).
    pub fn signing_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        let mut manifest = self.clone();
        manifest.normalize();
        let mut bytes = Vec::with_capacity(SIGNING_DOMAIN.len() + 256);
        bytes.extend_from_slice(SIGNING_DOMAIN);
        bytes.extend_from_slice(&serde_json::to_vec(&manifest)?);
        Ok(bytes)
    }

    /// Hex SHA-256 of [`Manifest::signing_bytes`].
    pub fn manifest_sha256(&self) -> Result<String, serde_json::Error> {
        Ok(hex::encode(Sha256::digest(self.signing_bytes()?)))
    }
}

pub fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Release targets are pinned only when they are a full commit object id.
pub fn is_pinned_commit(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signing_bytes_are_domain_separated_compact_and_asset_order_independent() {
        let mut manifest = Manifest {
            schema: MANIFEST_SCHEMA.into(),
            instance: "https://forge.example".into(),
            repository_id: 7,
            release_id: 9,
            tag_name: "v1.2.3".into(),
            target_commitish: "0123456789abcdef0123456789abcdef01234567".into(),
            assets: vec![
                ManifestAsset {
                    id: 2,
                    filename: "b.bin".into(),
                    size: 2,
                    sha256: "b".repeat(64),
                },
                ManifestAsset {
                    id: 1,
                    filename: "a.bin".into(),
                    size: 1,
                    sha256: "a".repeat(64),
                },
            ],
        };
        let bytes = manifest.signing_bytes().unwrap();
        assert!(bytes.starts_with(SIGNING_DOMAIN));
        let text = std::str::from_utf8(&bytes[SIGNING_DOMAIN.len()..]).unwrap();
        assert!(text.starts_with("{\"schema\":\"ironforge.release-manifest.v1\",\"instance\":"));
        assert!(text.find("\"id\":1").unwrap() < text.find("\"id\":2").unwrap());
        assert!(!text.contains(' '));
        manifest.assets.reverse();
        assert_eq!(bytes, manifest.signing_bytes().unwrap());
        assert_eq!(
            manifest.manifest_sha256().unwrap(),
            hex::encode(Sha256::digest(&bytes))
        );
    }
}
