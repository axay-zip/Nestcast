use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CredentialKind {
    Hap,
    Legacy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredCredential {
    pub kind: CredentialKind,
    pub storage: String,
}

#[derive(Serialize, Deserialize)]
struct CredentialFile {
    kind: CredentialKind,
    blob: String,
}

pub fn credentials_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("credentials")
}

pub fn save(dir: &Path, device_id: &str, credential: &StoredCredential) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|err| err.to_string())?;
    let protected = protect(credential.storage.as_bytes())?;
    let file = CredentialFile {
        kind: credential.kind,
        blob: encode_hex(&protected),
    };
    let raw = serde_json::to_vec_pretty(&file).map_err(|err| err.to_string())?;
    fs::write(path_for(dir, device_id), raw).map_err(|err| err.to_string())
}

pub fn load(dir: &Path, device_id: &str) -> Result<Option<StoredCredential>, String> {
    let path = path_for(dir, device_id);
    if !path.exists() {
        return Ok(None);
    }
    let raw = fs::read(&path).map_err(|err| err.to_string())?;
    let file: CredentialFile = serde_json::from_slice(&raw).map_err(|err| err.to_string())?;
    let protected = decode_hex(&file.blob)?;
    let plain = unprotect(&protected)?;
    let storage = String::from_utf8(plain).map_err(|_| "Stored pairing could not be read.".to_string())?;
    Ok(Some(StoredCredential {
        kind: file.kind,
        storage,
    }))
}

pub fn remove(dir: &Path, device_id: &str) -> Result<(), String> {
    let path = path_for(dir, device_id);
    if path.exists() {
        fs::remove_file(path).map_err(|err| err.to_string())?;
    }
    Ok(())
}

fn path_for(dir: &Path, device_id: &str) -> PathBuf {
    let safe: String = device_id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    dir.join(format!("{safe}.json"))
}

fn encode_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn decode_hex(text: &str) -> Result<Vec<u8>, String> {
    if text.len() % 2 != 0 {
        return Err("Stored pairing is incomplete.".into());
    }
    (0..text.len())
        .step_by(2)
        .map(|index| {
            u8::from_str_radix(&text[index..index + 2], 16)
                .map_err(|_| "Stored pairing is incomplete.".to_string())
        })
        .collect()
}

#[cfg(windows)]
fn protect(plain: &[u8]) -> Result<Vec<u8>, String> {
    dpapi(plain, true)
}

#[cfg(windows)]
fn unprotect(cipher: &[u8]) -> Result<Vec<u8>, String> {
    dpapi(cipher, false)
}

#[cfg(windows)]
fn dpapi(input: &[u8], protect: bool) -> Result<Vec<u8>, String> {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN,
    };

    let mut input_blob = CRYPT_INTEGER_BLOB {
        cbData: input.len() as u32,
        pbData: input.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    let result = unsafe {
        if protect {
            CryptProtectData(
                &input_blob,
                windows::core::PCWSTR::null(),
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input_blob,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        }
    };
    let _ = &mut input_blob;
    result.map_err(|_| "Windows could not protect the pairing record.".to_string())?;
    if output.pbData.is_null() {
        return Err("Windows could not protect the pairing record.".into());
    }
    let bytes = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec();
    unsafe {
        let _ = LocalFree(Some(HLOCAL(output.pbData.cast())));
    }
    Ok(bytes)
}

#[cfg(not(windows))]
fn protect(_plain: &[u8]) -> Result<Vec<u8>, String> {
    Err("Pairing storage is available on Windows.".into())
}

#[cfg(not(windows))]
fn unprotect(_cipher: &[u8]) -> Result<Vec<u8>, String> {
    Err("Pairing storage is available on Windows.".into())
}

#[cfg(test)]
mod tests {
    use super::{load, save, CredentialKind, StoredCredential};
    use std::fs;

    #[test]
    fn dpapi_round_trip_hides_plaintext() {
        let dir = std::env::temp_dir().join(format!(
            "nestcast-cred-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let credential = StoredCredential {
            kind: CredentialKind::Hap,
            storage: "secret-pairing-material".into(),
        };
        save(&dir, "airplay:abcd", &credential).expect("save");
        let on_disk = fs::read_to_string(dir.join("airplay_abcd.json")).expect("file");
        assert!(!on_disk.contains("secret-pairing-material"));
        let loaded = load(&dir, "airplay:abcd").expect("load").expect("present");
        assert_eq!(loaded, credential);
        let _ = fs::remove_dir_all(dir);
    }
}
