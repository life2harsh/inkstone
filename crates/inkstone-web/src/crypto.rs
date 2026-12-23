use argon2::{Algorithm, Argon2, Params, Version};
use base64::Engine;
use sha2::{Digest, Sha256};
use uuid::Uuid;
use x25519_dalek::{PublicKey, StaticSecret};

pub use inkstone_core::crypto::*;

pub const WRAPPING_VERSION: i32 = 1;
const PUBLIC_ENVELOPE_MAGIC: &[u8; 4] = b"IKX1";

pub const MIN_PASSWORD_BYTES: usize = 12;

pub fn check_new_password(password: &str) -> Result<(), String> {
    if password.len() < MIN_PASSWORD_BYTES {
        return Err(format!(
            "Use at least {MIN_PASSWORD_BYTES} characters for your password"
        ));
    }
    if password.len() > 1024 {
        return Err("Password must be at most 1024 bytes".into());
    }
    Ok(())
}

/// What the server sees instead of the password. The vault key is derived
/// from the password separately, so the server can't unlock anything.
pub fn login_secret(password: &str, email: &str) -> Result<String, String> {
    if password.is_empty() || password.len() > 1024 {
        return Err("Password must be between 1 and 1024 bytes".into());
    }
    let mut salt_hash = Sha256::new();
    salt_hash.update(b"inkstone:v1:login-salt:");
    salt_hash.update(email.trim().to_lowercase().as_bytes());
    let salt = salt_hash.finalize();
    let params = Params::new(19 * 1024, 2, 1, Some(32)).map_err(|e| e.to_string())?;
    let mut secret = [0_u8; 32];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), &salt[..16], &mut secret)
        .map_err(|e| e.to_string())?;
    Ok(secret.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub fn derive_account_kek(passphrase: &str, user_id: Uuid) -> Result<[u8; 32], String> {
    if passphrase.is_empty() || passphrase.len() > 1024 {
        return Err("Password must be between 1 and 1024 bytes".into());
    }
    let mut salt_hash = Sha256::new();
    salt_hash.update(b"inkstone:v1:account-kek-salt:");
    salt_hash.update(user_id.as_bytes());
    let salt = salt_hash.finalize();
    let params = Params::new(19 * 1024, 2, 1, Some(32)).map_err(|e| e.to_string())?;
    let mut key = [0_u8; 32];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(passphrase.as_bytes(), &salt[..16], &mut key)
        .map_err(|e| e.to_string())?;
    Ok(key)
}

pub fn derive_passkey_kek(prf: &[u8], user_id: Uuid) -> Result<[u8; 32], String> {
    let mut key = [0_u8; 32];
    hkdf::Hkdf::<Sha256>::new(None, prf)
        .expand(
            format!("inkstone:v1:passkey-kek:{user_id}").as_bytes(),
            &mut key,
        )
        .map_err(|_| "Failed to derive the passkey key".to_string())?;
    Ok(key)
}

pub fn recovery_key_to_string(key: &[u8; 32]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(key)
}

pub fn recovery_key_from_string(value: &str) -> Result<[u8; 32], String> {
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(value.trim())
        .map_err(|_| "Invalid recovery key".to_string())?;
    bytes
        .try_into()
        .map_err(|_| "Invalid recovery key length".to_string())
}

pub fn generate_device_keypair() -> Result<([u8; 32], [u8; 32]), String> {
    let private = random_key()?;
    let public = PublicKey::from(&StaticSecret::from(private)).to_bytes();
    Ok((private, public))
}

pub fn seal_workspace_key_for_device(
    workspace_key: &[u8; 32],
    recipient_public_key: &[u8; 32],
    workspace_id: Uuid,
    recipient_user_id: Uuid,
) -> Result<Ciphertext, String> {
    let ephemeral_private = StaticSecret::from(random_key()?);
    let ephemeral_public = PublicKey::from(&ephemeral_private).to_bytes();
    let shared = ephemeral_private.diffie_hellman(&PublicKey::from(*recipient_public_key));
    let mut key = [0_u8; 32];
    hkdf::Hkdf::<Sha256>::new(Some(b"inkstone:v1:x25519-workspace-key"), shared.as_bytes())
        .expand(
            &workspace_key_aad(workspace_id, recipient_user_id),
            &mut key,
        )
        .map_err(|_| "Failed to derive invitation key".to_string())?;
    let sealed = encrypt(
        &key,
        workspace_key,
        &workspace_key_aad(workspace_id, recipient_user_id),
    )?;
    let ciphertext = base64::engine::general_purpose::STANDARD
        .decode(&sealed.ciphertext_b64)
        .map_err(|_| "Invalid generated envelope".to_string())?;
    let mut framed = Vec::with_capacity(4 + 32 + ciphertext.len());
    framed.extend_from_slice(PUBLIC_ENVELOPE_MAGIC);
    framed.extend_from_slice(&ephemeral_public);
    framed.extend_from_slice(&ciphertext);
    Ok(Ciphertext {
        ciphertext_b64: base64::engine::general_purpose::STANDARD.encode(framed),
        nonce_b64: sealed.nonce_b64,
    })
}

pub fn open_workspace_key_for_device(
    envelope: &Ciphertext,
    private_key: &[u8; 32],
    workspace_id: Uuid,
    user_id: Uuid,
) -> Result<[u8; 32], String> {
    let framed = base64::engine::general_purpose::STANDARD
        .decode(&envelope.ciphertext_b64)
        .map_err(|_| "Invalid invitation envelope".to_string())?;
    if framed.len() < 4 + 32 + 16 || &framed[..4] != PUBLIC_ENVELOPE_MAGIC {
        return Err("Unsupported invitation envelope".into());
    }
    let ephemeral_public: [u8; 32] = framed[4..36]
        .try_into()
        .map_err(|_| "Invalid invitation public key".to_string())?;
    let shared =
        StaticSecret::from(*private_key).diffie_hellman(&PublicKey::from(ephemeral_public));
    let mut key = [0_u8; 32];
    hkdf::Hkdf::<Sha256>::new(Some(b"inkstone:v1:x25519-workspace-key"), shared.as_bytes())
        .expand(&workspace_key_aad(workspace_id, user_id), &mut key)
        .map_err(|_| "Failed to derive invitation key".to_string())?;
    let plaintext = decrypt(
        &key,
        &base64::engine::general_purpose::STANDARD.encode(&framed[36..]),
        &envelope.nonce_b64,
        &workspace_key_aad(workspace_id, user_id),
    )?;
    plaintext
        .try_into()
        .map_err(|_| "Invitation envelope has an invalid key length".to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    fn login_secret_ignores_email_case_and_differs_from_the_vault_key() {
        let user = Uuid::from_u128(7);
        let secret = login_secret("correct horse battery", " Owner@Example.test ").unwrap();
        assert_eq!(secret.len(), 64);
        assert_eq!(
            secret,
            login_secret("correct horse battery", "owner@example.test").unwrap()
        );
        assert_ne!(
            secret,
            login_secret("correct horse battery", "other@example.test").unwrap()
        );
        let kek = derive_account_kek("correct horse battery", user).unwrap();
        let kek_hex: String = kek.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_ne!(secret, kek_hex);
        assert!(check_new_password("short").is_err());
        assert!(check_new_password("long enough now").is_ok());
    }

    use super::*;
    use inkstone_core::{
        CollaborativeTextUpdate, DOCUMENT_UPDATE_V2_VERSION, DocId, DocumentOp, DocumentUpdate,
        TextTarget, UpdateId,
    };

    #[test]
    fn passkey_envelope_is_bound_to_prf_output_user_and_credential() {
        let user = Uuid::from_u128(9);
        let kek = derive_passkey_kek(&[1; 32], user).unwrap();
        assert_ne!(kek, derive_passkey_kek(&[2; 32], user).unwrap());
        assert_ne!(
            kek,
            derive_passkey_kek(&[1; 32], Uuid::from_u128(10)).unwrap()
        );
        let sealed = encrypt(&kek, &[5; 32], &passkey_vault_aad(user, "cred")).unwrap();
        let open = |aad: &[u8]| decrypt(&kek, &sealed.ciphertext_b64, &sealed.nonce_b64, aad);
        assert_eq!(open(&passkey_vault_aad(user, "cred")).unwrap(), [5; 32]);
        assert!(open(&passkey_vault_aad(user, "other")).is_err());
    }

    #[test]
    fn recovery_key_and_account_vault_roundtrip() {
        let user = Uuid::from_u128(8);
        let recovery = random_key().unwrap();
        let displayed = recovery_key_to_string(&recovery);
        assert_eq!(recovery_key_from_string(&displayed).unwrap(), recovery);
        let vault = random_key().unwrap();
        let envelope =
            encrypt(&recovery, &vault, &account_vault_aad(user, "recovery_key")).unwrap();
        assert_eq!(
            decrypt(
                &recovery,
                &envelope.ciphertext_b64,
                &envelope.nonce_b64,
                &account_vault_aad(user, "recovery_key")
            )
            .unwrap(),
            vault
        );
    }

    #[test]
    fn x25519_workspace_envelope_rejects_wrong_device_and_tampering() {
        let workspace = Uuid::from_u128(4);
        let user = Uuid::from_u128(5);
        let (private, public) = generate_device_keypair().unwrap();
        let (wrong_private, _) = generate_device_keypair().unwrap();
        let envelope = seal_workspace_key_for_device(&[7; 32], &public, workspace, user).unwrap();
        assert_eq!(
            open_workspace_key_for_device(&envelope, &private, workspace, user).unwrap(),
            [7; 32]
        );
        assert!(open_workspace_key_for_device(&envelope, &wrong_private, workspace, user).is_err());
        let mut tampered = envelope.clone();
        tampered.ciphertext_b64.push('A');
        assert!(open_workspace_key_for_device(&tampered, &private, workspace, user).is_err());
    }

    #[test]
    fn document_update_v2_roundtrips_only_inside_ciphertext() {
        let workspace = Uuid::from_u128(1);
        let update = DocumentUpdate {
            version: DOCUMENT_UPDATE_V2_VERSION,
            update_id: UpdateId::new_v4(),
            doc_id: DocId::new_v4(),
            applied_at_ms: 7,
            op: DocumentOp::ApplyTextUpdateV2 {
                payload: CollaborativeTextUpdate {
                    version: 2,
                    target: TextTarget::Title,
                    update_v1: vec![1, 2, 3],
                },
            },
        };
        let plaintext = serde_json::to_vec(&update).unwrap();
        let aad = update_aad(workspace, update.doc_id.0, update.update_id.0);
        let encrypted = encrypt(&[9; 32], &plaintext, &aad).unwrap();
        let decoded: DocumentUpdate = serde_json::from_slice(
            &decrypt(
                &[9; 32],
                &encrypted.ciphertext_b64,
                &encrypted.nonce_b64,
                &aad,
            )
            .unwrap(),
        )
        .unwrap();

        assert_eq!(decoded.version, DOCUMENT_UPDATE_V2_VERSION);
        assert!(matches!(decoded.op, DocumentOp::ApplyTextUpdateV2 { .. }));
        assert!(!encrypted.ciphertext_b64.contains("apply_text_update_v2"));
    }

    #[test]
    fn encrypted_ink_update_exposes_no_stonepen_fields() {
        let workspace = Uuid::from_u128(1);
        let update = DocumentUpdate {
            version: DOCUMENT_UPDATE_V2_VERSION,
            update_id: UpdateId::new_v4(),
            doc_id: DocId::new_v4(),
            applied_at_ms: 9,
            op: DocumentOp::ApplyInkUpdateV2 {
                payload: inkstone_core::CollaborativeInkUpdate {
                    version: inkstone_core::INK_UPDATE_PAYLOAD_VERSION,
                    block_id: inkstone_core::BlockId::new_v4(),
                    stream_epoch: Uuid::new_v4(),
                    update: b"raw_pts stroke brush layers".to_vec(),
                    bootstrap_snapshot: None,
                },
            },
        };
        let plaintext = serde_json::to_vec(&update).unwrap();
        let aad = update_aad(workspace, update.doc_id.0, update.update_id.0);
        let encrypted = encrypt(&[11; 32], &plaintext, &aad).unwrap();

        for recognizable in ["raw_pts", "stroke", "brush", "layers"] {
            assert!(!encrypted.ciphertext_b64.contains(recognizable));
        }
        let decoded: DocumentUpdate = serde_json::from_slice(
            &decrypt(
                &[11; 32],
                &encrypted.ciphertext_b64,
                &encrypted.nonce_b64,
                &aad,
            )
            .unwrap(),
        )
        .unwrap();
        assert!(matches!(decoded.op, DocumentOp::ApplyInkUpdateV2 { .. }));
    }
}
