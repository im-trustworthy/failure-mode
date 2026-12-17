use sha2::{Digest, Sha256};

/// Genesis hash anchoring the first event in the append-only audit hash chain.
pub const GENESIS_AUDIT_HASH: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

/// Computes a lowercase hexadecimal SHA-256 digest of a raw API key.
/// Raw API keys are never persisted; only this digest is stored.
pub fn hash_api_key(raw: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(raw.as_bytes());
    hex::encode(hasher.finalize())
}

/// Computes the deterministic SHA-256 hash for an audit event over all canonical fields.
/// Uses length-prefixed encoding to eliminate field-boundary ambiguity.
#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_audit_hash(
    prev_hash: &str,
    id: &str,
    timestamp_rfc3339: &str,
    actor: &str,
    department_id: Option<&str>,
    action: &str,
    resource_type: &str,
    resource_id: &str,
    details_json: &str,
) -> String {
    let mut hasher = Sha256::new();
    update_len_prefixed(&mut hasher, prev_hash);
    update_len_prefixed(&mut hasher, id);
    update_len_prefixed(&mut hasher, timestamp_rfc3339);
    update_len_prefixed(&mut hasher, actor);
    match department_id {
        Some(dept) => {
            hasher.update([1u8]);
            update_len_prefixed(&mut hasher, dept);
        }
        None => {
            hasher.update([0u8]);
        }
    }
    update_len_prefixed(&mut hasher, action);
    update_len_prefixed(&mut hasher, resource_type);
    update_len_prefixed(&mut hasher, resource_id);
    update_len_prefixed(&mut hasher, details_json);
    hex::encode(hasher.finalize())
}

fn update_len_prefixed(hasher: &mut Sha256, value: &str) {
    hasher.update((value.len() as u64).to_be_bytes());
    hasher.update(value.as_bytes());
}
