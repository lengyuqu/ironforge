//! Signed statement of bytes received from a successful CI execution.

use base64::{engine::general_purpose::STANDARD, Engine};
use ed25519_dalek::{pkcs8::DecodePrivateKey, Signer, SigningKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const SCHEMA: &str = "ironforge.build-provenance.v1";
pub const SIGNING_DOMAIN: &[u8] = b"ironforge.build-provenance.v1\n";

#[derive(Debug, Deserialize, Serialize)]
pub struct BuildStatement {
    pub schema: String,
    pub issuer: String,
    pub repo_id: i64,
    pub repository: String,
    pub workflow_path: String,
    pub workflow_commit: String,
    pub pipeline_id: i64,
    pub attempt: i64,
    pub job_id: i64,
    pub runner_id: Option<i64>,
    pub commit_sha: String,
    pub ref_name: String,
    pub artifact_id: i64,
    pub artifact_name: String,
    pub size: u64,
    pub sha256: String,
    pub issued_at: i64,
    pub release_id: i64,
    pub release_tag: String,
    pub tag_object_sha: String,
    pub asset_id: i64,
    pub asset_name: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct BuildProof {
    pub algorithm: String,
    pub key_id: String,
    /// Preserve these exact UTF-8 bytes when storing the envelope.
    pub statement: String,
    pub signature: String,
}

pub struct BuildSigner(SigningKey);

impl BuildSigner {
    pub fn from_pem(pem: &str) -> Option<Self> {
        SigningKey::from_pkcs8_pem(pem).ok().map(Self)
    }

    pub fn sign(&self, statement: &BuildStatement) -> Result<BuildProof, serde_json::Error> {
        let statement = serde_json::to_string(statement)?;
        let mut message = SIGNING_DOMAIN.to_vec();
        message.extend_from_slice(statement.as_bytes());
        Ok(BuildProof {
            algorithm: "ed25519".into(),
            key_id: hex::encode(Sha256::digest(self.0.verifying_key().as_bytes())),
            statement,
            signature: STANDARD.encode(self.0.sign(&message).to_bytes()),
        })
    }
}

pub fn canonical_instance(raw: &str) -> Option<String> {
    let url = reqwest::Url::parse(raw).ok()?;
    let loopback = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    if (url.scheme() != "https" && !(url.scheme() == "http" && loopback))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    Some(url.as_str().trim_end_matches('/').to_owned())
}
