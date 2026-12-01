//! 私钥格式兼容：russh 不支持的写法先转换成标准写法再解析。
//!
//! 目前处理：PKCS#8 ECDSA 私钥用「显式曲线参数」而不是曲线名（macOS 自带 ssh-keygen
//! `-m PKCS8` 和部分旧版 OpenSSL 会这样导出）。按私钥长度识别曲线（P-256/384/521），
//! 重新编码为带曲线名的 PKCS#8。

use pkcs8::der::{self, Decode, Tagged};
use pkcs8::{EncryptedPrivateKeyInfoRef, LineEnding, PrivateKeyInfoRef, SecretDocument};
use zeroize::Zeroizing;

const EC_PUBLIC_KEY_OID: pkcs8::ObjectIdentifier = pkcs8::ObjectIdentifier::new_unwrap("1.2.840.10045.2.1");

/// 若是显式曲线参数的 ECDSA PKCS#8 私钥，返回等价的标准（未加密）PEM；其他情况返回 None
pub fn normalize_explicit_ec(pem: &str, passphrase: Option<&str>) -> Option<Zeroizing<String>> {
    let (label, doc) = SecretDocument::from_pem(pem.trim()).ok()?;
    let plain: SecretDocument = match label {
        "ENCRYPTED PRIVATE KEY" => {
            let enc = EncryptedPrivateKeyInfoRef::from_der(doc.as_bytes()).ok()?;
            enc.decrypt(passphrase?).ok()?
        }
        "PRIVATE KEY" => doc,
        _ => return None,
    };
    let pki = PrivateKeyInfoRef::from_der(plain.as_bytes()).ok()?;
    if pki.algorithm.oid != EC_PUBLIC_KEY_OID {
        return None;
    }
    // 标准写法的参数是 OID；只有参数是 SEQUENCE（显式参数）时才需要转换
    let params = pki.algorithm.parameters.as_ref()?;
    if params.tag() != der::Tag::Sequence {
        return None;
    }
    let ec = sec1::EcPrivateKey::from_der(pki.private_key.as_bytes()).ok()?;
    let scalar = ec.private_key;
    use p256::pkcs8::EncodePrivateKey;
    let pem = match scalar.len() {
        32 => p256::SecretKey::from_slice(scalar).ok()?.to_pkcs8_pem(LineEnding::LF).ok()?,
        48 => p384::SecretKey::from_slice(scalar).ok()?.to_pkcs8_pem(LineEnding::LF).ok()?,
        66 => p521::SecretKey::from_slice(scalar).ok()?.to_pkcs8_pem(LineEnding::LF).ok()?,
        _ => return None,
    };
    Some(Zeroizing::new(pem.to_string()))
}
