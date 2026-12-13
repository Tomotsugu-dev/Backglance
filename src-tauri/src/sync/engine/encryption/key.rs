//! 同步口令与密钥派生（ADR-0023）：随机口令生成、Argon2id 确定性派生与 `KeyId` 计算。
//!
//! 本模块不碰数据库也不发网络请求。同一句口令在任意设备、任意云端都会派生出
//! 相同的 256-bit 对称密钥与 16 字节 `KeyId`。

use std::fmt;

use aes_gcm::{Aes256Gcm, Key, KeyInit};
use argon2::{Algorithm, Argon2, Params, Version};
use rand::rngs::OsRng;
use rand::RngCore;
use sha2::{Digest, Sha256};

use crate::error::{Error, Result};

/// 用户自定义口令的最短长度（按 Unicode 字符数计）。
pub(crate) const MIN_PASSPHRASE_CHARS: usize = 12;

// 固定域分离盐与 Argon2id 参数（参照 OWASP 基线：64 MiB、3 次迭代、1 线程）。
// 改参数就换了密钥：每台设备要重新输入口令，还要升 `SYNC_VERSION`，否则旧版本解不开新文件，
// 拉取进度直接越过它们（ADR-0024）。
const KDF_SALT: &[u8] = b"hindsight-sync-encryption-v1";
const KDF_MEMORY_KIB: u32 = 64 * 1024;
const KDF_ITERATIONS: u32 = 3;
const KDF_PARALLELISM: u32 = 1;

// 计算 KeyId 时的域分离前缀，避免直接暴露原始密钥字节的普通哈希。
const KEY_ID_DOMAIN: &[u8] = b"hindsight-sync-key-id-v1";

// Crockford Base32 字符表（去掉易混淆的 I / L / O / U；32 个字符 = 每字符 5 bit）。
const PASSPHRASE_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
// 7 组 × 4 字符 = 140 bit 熵。
const PASSPHRASE_GROUPS: usize = 7;
const PASSPHRASE_GROUP_LEN: usize = 4;

/// 16 字节确定性密钥标识，写入密文头用于快速判断密钥是否匹配。
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct KeyId([u8; 16]);

impl KeyId {
    /// 由 32 字节同步密钥确定性派生 16 字节标识。
    pub(crate) fn from_key_bytes(key_bytes: &[u8; 32]) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(KEY_ID_DOMAIN);
        hasher.update(key_bytes);
        let digest = hasher.finalize();
        let mut id = [0u8; 16];
        id.copy_from_slice(&digest[..16]);
        Self(id)
    }

    pub(crate) fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

impl fmt::Display for KeyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for b in self.0 {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for KeyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "KeyId({self})")
    }
}

/// 由口令派生的对称同步密钥，附带确定性 [`KeyId`]。
#[derive(Clone)]
pub(crate) struct SyncKey {
    pub id: KeyId,
    bytes: [u8; 32],
}

/// 隐藏原始密钥字节，防止误打进日志。
impl fmt::Debug for SyncKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SyncKey")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl SyncKey {
    /// 从本机解密还原的 32 字节重建 [`SyncKey`]，自动算出一致的 [`KeyId`]。
    pub(crate) fn from_bytes(bytes: [u8; 32]) -> Self {
        Self {
            id: KeyId::from_key_bytes(&bytes),
            bytes,
        }
    }

    /// 返回 32 字节原始密钥（仅用于本机主密钥二次加密落盘，严禁打日志）。
    pub(crate) fn as_bytes(&self) -> &[u8; 32] {
        &self.bytes
    }

    pub(super) fn cipher(&self) -> Aes256Gcm {
        Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&self.bytes))
    }
}

/// 生成 7 组 × 4 字符的可读随机口令（140 bit 熵）。
pub fn generate_passphrase() -> String {
    let mut raw = [0u8; PASSPHRASE_GROUPS * PASSPHRASE_GROUP_LEN];
    OsRng.fill_bytes(&mut raw);
    raw.chunks(PASSPHRASE_GROUP_LEN)
        .map(|group| {
            group
                .iter()
                .map(|b| PASSPHRASE_ALPHABET[usize::from(b & 31)] as char)
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("-")
}

/// 校验口令长度并用 Argon2id 确定性派生 [`SyncKey`]。
///
/// 口令先去掉所有空白、a–z 转大写：多了空格、大小写不同，还是同一把密钥。
/// 设备页的口令输入框按同一条规则过滤，用户看到的就是这里用的口令。
///
/// # Errors
///
/// 去掉空白后少于 [`MIN_PASSPHRASE_CHARS`] 个字符时返回 [`Error::PassphraseTooShort`]。
pub(crate) fn derive_key(passphrase: &str) -> Result<SyncKey> {
    derive_key_with(passphrase, KDF_MEMORY_KIB, KDF_ITERATIONS, KDF_PARALLELISM)
}

fn derive_key_with(
    passphrase: &str,
    memory_kib: u32,
    iterations: u32,
    parallelism: u32,
) -> Result<SyncKey> {
    // 只转 a–z：别的字母转大写的结果随 Unicode 版本变，密钥不能跟着变。
    let passphrase: String = passphrase
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if passphrase.chars().count() < MIN_PASSPHRASE_CHARS {
        return Err(Error::PassphraseTooShort);
    }
    let params = Params::new(memory_kib, iterations, parallelism, Some(32))
        .map_err(|_| Error::Crypto("argon2 params"))?;
    let mut bytes = [0u8; 32];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(passphrase.as_bytes(), KDF_SALT, &mut bytes)
        .map_err(|_| Error::Crypto("argon2"))?;
    Ok(SyncKey::from_bytes(bytes))
}

#[cfg(test)]
pub(super) fn test_key(byte: u8) -> SyncKey {
    SyncKey::from_bytes([byte; 32])
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASS: &str = "correct horse battery";

    #[test]
    fn generated_passphrase_has_seven_groups_of_four() {
        let p = generate_passphrase();
        let groups: Vec<&str> = p.split('-').collect();
        assert_eq!(groups.len(), 7, "{p}");
        for g in groups {
            assert_eq!(g.len(), 4, "{p}");
            assert!(g.bytes().all(|b| PASSPHRASE_ALPHABET.contains(&b)), "{p}");
        }
        assert_ne!(generate_passphrase(), generate_passphrase());
    }

    /// 按字符数校验：11 个汉字拒绝，12 个汉字通过。
    #[test]
    fn short_passphrase_is_rejected_by_characters() {
        assert!(matches!(
            derive_key_with("一二三四五六七八九十甲", 64, 1, 1),
            Err(Error::PassphraseTooShort)
        ));
        assert!(derive_key_with("一二三四五六七八九十甲乙", 64, 1, 1).is_ok());
    }

    /// 空白不算、英文字母不分大小写：粘贴多了空格、手打成小写，还是同一把密钥。
    #[test]
    fn spaces_and_letter_case_do_not_change_the_key() {
        let typed = derive_key_with(" 7k2m-qx9p-0abc-defg-hjkm-npqr-stvw \n", 64, 1, 1).unwrap();
        let shown = derive_key_with("7K2M-QX9P-0ABC-DEFG-HJKM-NPQR-STVW", 64, 1, 1).unwrap();
        assert_eq!(typed.bytes, shown.bytes);

        let spaced = derive_key_with("correct horse battery", 64, 1, 1).unwrap();
        let joined = derive_key_with("CORRECTHORSEBATTERY", 64, 1, 1).unwrap();
        assert_eq!(spaced.bytes, joined.bytes);
    }

    /// 只有 a–z 转大写，别的字母不动：各平台转大写的结果不一定一样。
    #[test]
    fn only_ascii_letters_ignore_case() {
        let lower = derive_key_with("äöü-passphrase", 64, 1, 1).unwrap();
        let upper = derive_key_with("ÄÖÜ-PASSPHRASE", 64, 1, 1).unwrap();
        assert_ne!(lower.bytes, upper.bytes);
    }

    /// 去掉空白以后再数字符：11 个字母加空格还是太短。
    #[test]
    fn spaces_do_not_count_toward_the_length() {
        assert!(matches!(
            derive_key_with("a b c d e f g h i j k", 64, 1, 1),
            Err(Error::PassphraseTooShort)
        ));
    }

    /// 同一句口令确定性派生出完全相同的密钥与 KeyId，不同口令不同。
    #[test]
    fn same_passphrase_derives_identical_key_and_id() {
        let a = derive_key(PASS).unwrap();
        let b = derive_key(PASS).unwrap();
        assert_eq!(a.id, b.id);
        assert_eq!(a.bytes, b.bytes);

        let other = derive_key_with("another valid passphrase", 64, 1, 1).unwrap();
        assert_ne!(a.id, other.id);
    }

    #[test]
    fn debug_hides_the_key_bytes() {
        let text = format!("{:?}", test_key(0xee));
        assert!(!text.contains("238"), "{text}");
        assert!(text.contains("id"), "{text}");
    }
}
