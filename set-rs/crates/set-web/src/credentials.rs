//! 交易所 API 凭据的本地加密存储。
//!
//! # 安全模型（如实说明）
//!
//! - 凭据以 AES-256-GCM 加密后写入数据目录的 `credentials.json`，**明文密钥不进 git、
//!   不进日志、不进接口响应**；接口只返回掩码。
//! - 加密密钥优先由本机 `machine-id` 经 PBKDF2-HMAC-SHA256 派生；容器/无 machine-id 时
//!   回退为数据目录下权限 `0600` 的 `master.key`。
//! - 这能防止凭据以明文形式随配置/备份泄露，但**不能**防御同时读到数据目录与主密钥的
//!   本机攻击者；更高安全等级应使用系统密钥环（keyring）或用户口令派生。
//! - 默认 `allow_trading=false`：即使保存了密钥，也只允许只读查询；真实下单/撤单需显式开启，
//!   且仍要经过风控与二次确认（当前 web 尚未开放真实下单路由）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::pbkdf2;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};

const APP_SALT: &[u8] = b"set-rs-credential-v1";
const PBKDF2_ITER: u32 = 100_000;
const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 12;
const FILE_VERSION: u32 = 1;

/// 内存中的明文凭据（仅进程内使用，不序列化到磁盘）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredCred {
    pub exchange: String,
    pub api_key: String,
    pub api_secret: String,
    /// OKX 等交易所额外要求的 API Passphrase；其余交易所留空。
    #[serde(default)]
    pub passphrase: String,
    /// 是否允许真实下单/撤单。默认 false（只读）。
    #[serde(default)]
    pub allow_trading: bool,
}

/// 对外暴露的掩码凭据（绝不包含完整密钥）。
#[derive(Debug, Clone, Serialize)]
pub struct CredMask {
    pub exchange: String,
    pub api_key_masked: String,
    pub has_secret: bool,
    pub has_passphrase: bool,
    pub allow_trading: bool,
}

#[derive(Serialize, Deserialize, Default)]
struct EncryptedFile {
    version: u32,
    kdf: String,
    iterations: u32,
    salt: String,
    records: HashMap<String, EncryptedRecord>,
}

#[derive(Serialize, Deserialize)]
struct EncryptedRecord {
    nonce: String,
    ciphertext: String,
}

/// 凭据存储：加载时解密，保存时加密落盘。
pub struct CredentialStore {
    path: PathBuf,
    key: [u8; KEY_LEN],
    records: HashMap<String, StoredCred>,
}

impl CredentialStore {
    /// 打开（或初始化）数据目录下的凭据库。文件损坏/解密失败时按空库处理，
    /// 避免阻止控制台启动；下一次保存会覆盖损坏文件。
    pub fn new(data_dir: &Path) -> Self {
        let path = data_dir.join("credentials.json");
        let key = derive_key(data_dir);
        let mut records = HashMap::new();
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(file) = serde_json::from_str::<EncryptedFile>(&text) {
                for (ex, rec) in file.records {
                    if let (Ok(nonce), Ok(ct)) =
                        (hex_decode(&rec.nonce), hex_decode(&rec.ciphertext))
                    {
                        if let Ok(plain) = open(&key, &nonce, &ct) {
                            if let Ok(mut cred) = serde_json::from_slice::<StoredCred>(&plain) {
                                cred.exchange = ex.clone();
                                records.insert(ex, cred);
                            }
                        }
                    }
                }
            }
        }
        Self { path, key, records }
    }

    /// 列出已配置交易所（掩码）。
    pub fn list_masked(&self) -> Vec<CredMask> {
        let mut out: Vec<CredMask> = self
            .records
            .values()
            .map(|c| CredMask {
                exchange: c.exchange.clone(),
                api_key_masked: mask(&c.api_key),
                has_secret: !c.api_secret.is_empty(),
                has_passphrase: !c.passphrase.is_empty(),
                allow_trading: c.allow_trading,
            })
            .collect();
        out.sort_by(|a, b| a.exchange.cmp(&b.exchange));
        out
    }

    pub fn get(&self, exchange: &str) -> Option<StoredCred> {
        self.records.get(exchange).cloned()
    }

    /// 新增或更新。`api_secret` / `passphrase` 为空时保留原值（用于只改开关/Key 的场景）。
    pub fn upsert(
        &mut self,
        exchange: &str,
        api_key: &str,
        api_secret: &str,
        passphrase: &str,
        allow_trading: bool,
    ) {
        let mut cred = self
            .records
            .get(exchange)
            .cloned()
            .unwrap_or_else(|| StoredCred {
                exchange: exchange.to_string(),
                api_key: String::new(),
                api_secret: String::new(),
                passphrase: String::new(),
                allow_trading: false,
            });
        if !api_key.is_empty() {
            cred.api_key = api_key.to_string();
        }
        if !api_secret.is_empty() {
            cred.api_secret = api_secret.to_string();
        }
        if !passphrase.is_empty() {
            cred.passphrase = passphrase.to_string();
        }
        cred.allow_trading = allow_trading;
        cred.exchange = exchange.to_string();
        self.records.insert(exchange.to_string(), cred);
    }

    pub fn remove(&mut self, exchange: &str) {
        self.records.remove(exchange);
    }

    /// 加密并写入磁盘（文件权限 0600）。
    pub fn save(&self) -> std::io::Result<()> {
        let mut file = EncryptedFile {
            version: FILE_VERSION,
            kdf: "pbkdf2-sha256".to_string(),
            iterations: PBKDF2_ITER,
            salt: hex_encode(APP_SALT),
            records: HashMap::new(),
        };
        for (ex, cred) in &self.records {
            let plain = serde_json::to_vec(cred)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
            let (nonce, ciphertext) = seal(&self.key, &plain);
            file.records
                .insert(ex.clone(), EncryptedRecord { nonce, ciphertext });
        }
        let json = serde_json::to_vec_pretty(&file)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
        std::fs::write(&self.path, json)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }
}

/// 派生 32 字节主密钥：优先 machine-id + PBKDF2，否则用本地 0600 主密钥文件。
fn derive_key(data_dir: &Path) -> [u8; KEY_LEN] {
    if let Some(id) = machine_id() {
        let mut key = [0u8; KEY_LEN];
        let iterations = std::num::NonZeroU32::new(PBKDF2_ITER).expect("iterations > 0");
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA256,
            iterations,
            APP_SALT,
            id.as_bytes(),
            &mut key,
        );
        return key;
    }
    let key_path = data_dir.join("master.key");
    if let Ok(bytes) = std::fs::read(&key_path) {
        if bytes.len() >= KEY_LEN {
            let mut key = [0u8; KEY_LEN];
            key.copy_from_slice(&bytes[..KEY_LEN]);
            return key;
        }
    }
    let rng = SystemRandom::new();
    let mut key = [0u8; KEY_LEN];
    if rng.fill(&mut key).is_ok() {
        let _ = std::fs::write(&key_path, key);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600));
        }
    }
    key
}

fn machine_id() -> Option<String> {
    for p in ["/etc/machine-id", "/var/lib/dbus/machine-id"] {
        if let Ok(s) = std::fs::read_to_string(p) {
            let t = s.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    None
}

fn seal(key: &[u8; KEY_LEN], plaintext: &[u8]) -> (String, String) {
    let unbound = UnboundKey::new(&AES_256_GCM, key).expect("valid key length");
    let aead = LessSafeKey::new(unbound);
    let rng = SystemRandom::new();
    let mut nonce = [0u8; NONCE_LEN];
    rng.fill(&mut nonce).expect("rng");
    let mut buf = plaintext.to_vec();
    aead.seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut buf)
        .expect("seal");
    (hex_encode(&nonce), hex_encode(&buf))
}

fn open(key: &[u8; KEY_LEN], nonce: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, ()> {
    if nonce.len() != NONCE_LEN {
        return Err(());
    }
    let unbound = UnboundKey::new(&AES_256_GCM, key).map_err(|_| ())?;
    let aead = LessSafeKey::new(unbound);
    let mut nonce_arr = [0u8; NONCE_LEN];
    nonce_arr.copy_from_slice(nonce);
    let mut buf = ciphertext.to_vec();
    let plain = aead
        .open_in_place(
            Nonce::assume_unique_for_key(nonce_arr),
            Aad::empty(),
            &mut buf,
        )
        .map_err(|_| ())?;
    Ok(plain.to_vec())
}

fn mask(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= 4 {
        "****".to_string()
    } else {
        format!(
            "{}{}…{}",
            chars[..4].iter().collect::<String>(),
            "",
            chars[chars.len() - 2..].iter().collect::<String>()
        )
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn hex_decode(s: &str) -> Result<Vec<u8>, ()> {
    if !s.len().is_multiple_of(2) {
        return Err(());
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    for i in (0..s.len()).step_by(2) {
        let byte = u8::from_str_radix(&s[i..i + 2], 16).map_err(|_| ())?;
        out.push(byte);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("set-cred-test-{}", rand_suffix()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn rand_suffix() -> u64 {
        use std::time::{SystemTime, UNIX_EPOCH};
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0)
    }

    #[test]
    fn encrypt_decrypt_roundtrip_and_mask() {
        let dir = temp_dir();
        let mut store = CredentialStore::new(&dir);
        store.upsert("binance", "ak-1234567890", "secret-abcdef", "", false);
        store.save().unwrap();

        let loaded = CredentialStore::new(&dir);
        let cred = loaded.get("binance").expect("loaded");
        assert_eq!(cred.api_key, "ak-1234567890");
        assert_eq!(cred.api_secret, "secret-abcdef");
        assert!(cred.passphrase.is_empty());
        assert!(!cred.allow_trading);

        let masked = loaded.list_masked()[0].clone();
        assert!(masked.api_key_masked.contains('…'));
        assert!(!masked.api_key_masked.contains("1234567890"));
        assert!(masked.has_secret);
        assert!(!masked.has_passphrase);

        // 磁盘文件不含明文密钥。
        let raw = fs::read_to_string(dir.join("credentials.json")).unwrap();
        assert!(!raw.contains("secret-abcdef"));
        assert!(!raw.contains("ak-1234567890"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn update_preserves_secret_when_blank_and_remove() {
        let dir = temp_dir();
        let mut store = CredentialStore::new(&dir);
        store.upsert("gate", "gate-key", "gate-secret", "", false);
        // 只改 key，secret / passphrase 留空应保留。
        store.upsert("gate", "gate-key-2", "", "", true);
        let c = store.get("gate").unwrap();
        assert_eq!(c.api_key, "gate-key-2");
        assert_eq!(c.api_secret, "gate-secret");
        assert!(c.allow_trading);

        // Passphrase：首次写入，留空更新保留原值。
        store.upsert("okx", "okx-key", "okx-secret", "okx-pass-123", false);
        let o = store.get("okx").unwrap();
        assert_eq!(o.passphrase, "okx-pass-123");
        let masked = store.list_masked();
        assert!(masked
            .iter()
            .any(|m| m.exchange == "okx" && m.has_passphrase));
        store.upsert("okx", "okx-key-2", "", "", false);
        assert_eq!(store.get("okx").unwrap().passphrase, "okx-pass-123");

        store.remove("gate");
        assert!(store.get("gate").is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn wrong_key_fails_to_open() {
        let key = [1u8; 32];
        let (nonce, ct) = seal(&key, b"hello");
        let nonce = hex_decode(&nonce).unwrap();
        let ct = hex_decode(&ct).unwrap();
        assert!(open(&[2u8; 32], &nonce, &ct).is_err());
        assert!(open(&key, &nonce, &ct).is_ok());
    }
}
