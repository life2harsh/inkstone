use base64::Engine;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const AAD_VERSION: i32 = 1;
pub const NONCE_LEN: usize = 12;
pub const LOCAL_MAGIC: &[u8; 4] = b"IKF1";
const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Ciphertext {
    pub ciphertext_b64: String,
    pub nonce_b64: String,
}

pub fn workspace_key_aad(workspace_id: Uuid, user_id: Uuid) -> Vec<u8> {
    format!("inkstone:v1:workspace-key:{workspace_id}:{user_id}").into_bytes()
}

pub fn server_workspace_key_aad(workspace_id: Uuid) -> Vec<u8> {
    format!("inkstone:v1:server-workspace-key:{workspace_id}").into_bytes()
}

pub fn local_file_aad(workspace_id: Uuid) -> Vec<u8> {
    format!("inkstone:v1:local-file:{workspace_id}").into_bytes()
}

pub fn local_record_aad(storage_key: &str) -> Vec<u8> {
    format!("inkstone:v1:local-record:{storage_key}").into_bytes()
}

pub fn workspace_metadata_aad(workspace_id: Uuid) -> Vec<u8> {
    format!("inkstone:v1:workspace-metadata:{workspace_id}").into_bytes()
}

pub fn guest_name_aad(workspace_id: Uuid) -> Vec<u8> {
    format!("inkstone:v1:guest-name:{workspace_id}").into_bytes()
}

pub fn account_vault_aad(user_id: Uuid, kind: &str) -> Vec<u8> {
    format!("inkstone:v1:account-vault:{user_id}:{kind}").into_bytes()
}

pub fn passkey_vault_aad(user_id: Uuid, credential_id: &str) -> Vec<u8> {
    format!("inkstone:v1:passkey-vault:{user_id}:{credential_id}").into_bytes()
}

pub fn device_private_key_aad(user_id: Uuid, device_id: Uuid) -> Vec<u8> {
    format!("inkstone:v1:device-private-key:{user_id}:{device_id}").into_bytes()
}

pub fn presence_aad(workspace_id: Uuid, doc_id: Uuid, device_id: Uuid, counter: u64) -> Vec<u8> {
    format!("inkstone:v1:presence:{workspace_id}:{doc_id}:{device_id}:{counter}").into_bytes()
}

pub fn path_aad(workspace_id: Uuid, doc_id: Uuid) -> Vec<u8> {
    format!("inkstone:v1:path:{workspace_id}:{doc_id}").into_bytes()
}

pub fn folder_path_aad(workspace_id: Uuid, folder_id: Uuid) -> Vec<u8> {
    format!("inkstone:v1:folder-path:{workspace_id}:{folder_id}").into_bytes()
}

pub fn title_aad(workspace_id: Uuid, doc_id: Uuid) -> Vec<u8> {
    format!("inkstone:v1:title:{workspace_id}:{doc_id}").into_bytes()
}

pub fn update_aad(workspace_id: Uuid, doc_id: Uuid, update_id: Uuid) -> Vec<u8> {
    format!("inkstone:v1:update:{workspace_id}:{doc_id}:{update_id}").into_bytes()
}

pub fn snapshot_aad(workspace_id: Uuid, doc_id: Uuid, base_seq: i64) -> Vec<u8> {
    format!("inkstone:v1:snapshot:{workspace_id}:{doc_id}:{base_seq}").into_bytes()
}

pub fn random_key() -> Result<[u8; 32], String> {
    let mut key = [0_u8; 32];
    getrandom::getrandom(&mut key).map_err(|error| error.to_string())?;
    Ok(key)
}

pub fn seal(
    key: &[u8; 32],
    plaintext: &[u8],
    aad: &[u8],
) -> Result<([u8; NONCE_LEN], Vec<u8>), String> {
    let mut nonce = [0_u8; NONCE_LEN];
    getrandom::getrandom(&mut nonce).map_err(|e| e.to_string())?;
    let ciphertext = ChaCha20Poly1305::new(Key::from_slice(key))
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| "encryption failed".to_string())?;
    Ok((nonce, ciphertext))
}

pub fn open(
    key: &[u8; 32],
    nonce: &[u8],
    ciphertext: &[u8],
    aad: &[u8],
) -> Result<Vec<u8>, String> {
    if nonce.len() != NONCE_LEN {
        return Err("nonce must be 12 bytes".into());
    }
    ChaCha20Poly1305::new(Key::from_slice(key))
        .decrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: ciphertext,
                aad,
            },
        )
        .map_err(|_| "authentication failed".to_string())
}

pub fn seal_local(key: &[u8; 32], data: &[u8], aad: &[u8]) -> Result<Vec<u8>, String> {
    let (nonce, sealed) = seal(key, data, aad)?;
    Ok([LOCAL_MAGIC.as_slice(), &nonce, &sealed].concat())
}

pub fn open_local(key: Option<&[u8; 32]>, raw: Vec<u8>, aad: &[u8]) -> Result<Vec<u8>, String> {
    let Some(sealed) = raw.strip_prefix(LOCAL_MAGIC.as_slice()) else {
        return Ok(raw);
    };
    let key = key.ok_or("encrypted local data needs its vault key")?;
    let (nonce, sealed) = sealed.split_at(sealed.len().min(NONCE_LEN));
    open(key, nonce, sealed, aad)
}

pub fn encrypt(key: &[u8; 32], plaintext: &[u8], aad: &[u8]) -> Result<Ciphertext, String> {
    let (nonce, ciphertext) = seal(key, plaintext, aad)?;
    Ok(Ciphertext {
        ciphertext_b64: B64.encode(ciphertext),
        nonce_b64: B64.encode(nonce),
    })
}

pub fn decrypt(
    key: &[u8; 32],
    ciphertext_b64: &str,
    nonce_b64: &str,
    aad: &[u8],
) -> Result<Vec<u8>, String> {
    let ciphertext = B64
        .decode(ciphertext_b64)
        .map_err(|_| "invalid ciphertext base64".to_string())?;
    let nonce = B64
        .decode(nonce_b64)
        .map_err(|_| "invalid nonce base64".to_string())?;
    open(key, &nonce, &ciphertext, aad)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aad_is_deterministic_and_identity_bound() {
        let workspace = Uuid::from_u128(1);
        let doc = Uuid::from_u128(2);
        let update = Uuid::from_u128(3);
        assert_eq!(
            update_aad(workspace, doc, update),
            b"inkstone:v1:update:00000000-0000-0000-0000-000000000001:00000000-0000-0000-0000-000000000002:00000000-0000-0000-0000-000000000003"
        );
        assert_ne!(
            update_aad(workspace, doc, update),
            update_aad(workspace, Uuid::from_u128(4), update)
        );
        assert_ne!(
            snapshot_aad(workspace, doc, 8),
            snapshot_aad(workspace, doc, 9)
        );
        assert_ne!(path_aad(workspace, doc), title_aad(workspace, doc));
        assert_ne!(
            passkey_vault_aad(workspace, "one"),
            passkey_vault_aad(workspace, "two")
        );
        assert_ne!(
            passkey_vault_aad(workspace, "one"),
            passkey_vault_aad(doc, "one")
        );
        assert_ne!(
            server_workspace_key_aad(workspace),
            local_file_aad(workspace)
        );
    }

    #[test]
    fn ciphertext_rejects_wrong_aad_key_and_tampering() {
        let key = [7_u8; 32];
        let encrypted = encrypt(&key, b"private", b"identity-a").unwrap();
        let open_with = |key: &[u8; 32], ciphertext: &str, aad: &[u8]| {
            decrypt(key, ciphertext, &encrypted.nonce_b64, aad)
        };
        assert_eq!(
            open_with(&key, &encrypted.ciphertext_b64, b"identity-a").unwrap(),
            b"private"
        );
        assert!(open_with(&key, &encrypted.ciphertext_b64, b"identity-b").is_err());
        assert!(open_with(&[8; 32], &encrypted.ciphertext_b64, b"identity-a").is_err());
        let mut bytes = B64.decode(&encrypted.ciphertext_b64).unwrap();
        bytes[0] ^= 1;
        assert!(open_with(&key, &B64.encode(bytes), b"identity-a").is_err());
    }

    #[test]
    fn local_values_round_trip_and_pass_legacy_plaintext_through() {
        let key = [3_u8; 32];
        let aad = local_record_aad("ws/doc");
        let sealed = seal_local(&key, b"{\"title\":\"x\"}", &aad).unwrap();
        assert!(sealed.starts_with(LOCAL_MAGIC));
        assert!(!sealed.windows(5).any(|w| w == b"title"));
        assert_eq!(
            open_local(Some(&key), sealed.clone(), &aad).unwrap(),
            b"{\"title\":\"x\"}"
        );
        assert!(open_local(Some(&key), sealed.clone(), &local_record_aad("ws/other")).is_err());
        assert!(open_local(None, sealed, &aad).is_err());
        assert_eq!(open_local(None, b"{}".to_vec(), &aad).unwrap(), b"{}");
    }
}
