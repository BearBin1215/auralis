use aes::cipher::{
    block_padding::Pkcs7, AsyncStreamCipher, BlockDecryptMut, BlockEncryptMut, KeyInit, KeyIvInit,
    StreamCipher,
};
use base64::Engine;
use rand::RngCore;
use serde_json::{json, Value};
use sha2::Digest;

fn bytes(value: &Value) -> Result<Vec<u8>, String> {
    if let Some(text) = value.as_str() {
        return Ok(text.as_bytes().to_vec());
    }
    if let Some(list) = value.as_array() {
        return list
            .iter()
            .map(|v| {
                v.as_u64()
                    .filter(|v| *v <= 255)
                    .map(|v| v as u8)
                    .ok_or_else(|| "无效的字节".into())
            })
            .collect();
    }
    if let Some(words) = value.get("words").and_then(Value::as_array) {
        let mut bytes = words
            .iter()
            .flat_map(|v| (v.as_i64().unwrap_or(0) as i32).to_be_bytes())
            .collect::<Vec<_>>();
        bytes.truncate(
            value
                .get("sigBytes")
                .and_then(Value::as_u64)
                .unwrap_or(bytes.len() as u64) as usize,
        );
        return Ok(bytes);
    }
    Err("无效的字节输入".into())
}

fn aes(data: &[u8], key: &[u8], iv: &[u8], mode: &str, encrypt: bool) -> Result<Vec<u8>, String> {
    let mode = mode.to_ascii_lowercase();
    let mode = match mode.as_str() {
        "cbc" | "ecb" | "cfb" | "ctr" | "ofb" => mode.as_str(),
        _ => "cbc",
    };
    macro_rules! run {
        ($cipher:ty) => {{
            let mut data = data.to_vec();
            // 上游 CryptoJS 对流模式同样使用 PKCS#7。
            if encrypt && matches!(mode, "cfb" | "ctr" | "ofb") {
                let padding = 16 - data.len() % 16;
                data.extend(std::iter::repeat(padding as u8).take(padding));
            }
            match mode {
                "cbc" | "ecb" => {
                    if encrypt {
                        let length = data.len();
                        data.resize(length + 16, 0);
                        let output = if mode == "cbc" {
                            cbc::Encryptor::<$cipher>::new_from_slices(key, iv)
                                .map_err(|_| "AES 参数错误")?
                                .encrypt_padded_mut::<Pkcs7>(&mut data, length)
                        } else {
                            ecb::Encryptor::<$cipher>::new_from_slice(key)
                                .map_err(|_| "AES 参数错误")?
                                .encrypt_padded_mut::<Pkcs7>(&mut data, length)
                        }
                        .map_err(|_| "AES 加密失败")?;
                        Ok(output.to_vec())
                    } else {
                        let output = if mode == "cbc" {
                            cbc::Decryptor::<$cipher>::new_from_slices(key, iv)
                                .map_err(|_| "AES 参数错误")?
                                .decrypt_padded_mut::<Pkcs7>(&mut data)
                        } else {
                            ecb::Decryptor::<$cipher>::new_from_slice(key)
                                .map_err(|_| "AES 参数错误")?
                                .decrypt_padded_mut::<Pkcs7>(&mut data)
                        }
                        .map_err(|_| "AES 解密失败")?;
                        Ok(output.to_vec())
                    }
                }
                "cfb" => {
                    if encrypt {
                        cfb_mode::Encryptor::<$cipher>::new_from_slices(key, iv)
                            .map_err(|_| "AES 参数错误")?
                            .encrypt(&mut data);
                    } else {
                        cfb_mode::Decryptor::<$cipher>::new_from_slices(key, iv)
                            .map_err(|_| "AES 参数错误")?
                            .decrypt(&mut data);
                    }
                    unpad_stream(data, encrypt)
                }
                "ctr" => {
                    ctr::Ctr32BE::<$cipher>::new_from_slices(key, iv)
                        .map_err(|_| "AES 参数错误")?
                        .apply_keystream(&mut data);
                    unpad_stream(data, encrypt)
                }
                "ofb" => {
                    ofb::Ofb::<$cipher>::new_from_slices(key, iv)
                        .map_err(|_| "AES 参数错误")?
                        .apply_keystream(&mut data);
                    unpad_stream(data, encrypt)
                }
                _ => Err("不支持的 AES 模式".into()),
            }
        }};
    }
    match key.len() {
        16 => run!(aes::Aes128),
        24 => run!(aes::Aes192),
        32 => run!(aes::Aes256),
        _ => Err("AES 密钥长度错误".into()),
    }
}

fn unpad_stream(mut data: Vec<u8>, encrypt: bool) -> Result<Vec<u8>, String> {
    if !encrypt {
        let padding = *data.last().ok_or("AES 密文为空")? as usize;
        if padding == 0
            || padding > 16
            || padding > data.len()
            || !data[data.len() - padding..]
                .iter()
                .all(|v| *v as usize == padding)
        {
            return Err("AES 填充错误".into());
        }
        data.truncate(data.len() - padding);
    }
    Ok(data)
}

pub fn execute(operation: &str, args: &str) -> Result<String, String> {
    let args: Vec<Value> = serde_json::from_str(args).map_err(|_| "加密参数错误")?;
    let first = args.first().cloned().unwrap_or(Value::Null);
    let output = match operation {
        "md5" => json!(format!("{:x}", md5::Md5::digest(bytes(&first)?))),
        "sha1" => json!(format!("{:x}", sha1::Sha1::digest(bytes(&first)?))),
        "sha256" => json!(format!("{:x}", sha2::Sha256::digest(bytes(&first)?))),
        "random" => {
            let mut bytes = vec![0; first.as_u64().unwrap_or(0).min(65536) as usize];
            rand::thread_rng().fill_bytes(&mut bytes);
            json!(bytes)
        }
        "base64Encode" => json!(base64::engine::general_purpose::STANDARD.encode(bytes(&first)?)),
        "base64Decode" => json!(base64::engine::general_purpose::STANDARD
            .decode(first.as_str().unwrap_or(""))
            .map_err(|_| "Base64 无效")?),
        "btoa" => {
            let bytes = first
                .as_str()
                .unwrap_or("")
                .chars()
                .map(|c| u8::try_from(c as u32).map_err(|_| "btoa 输入无效"))
                .collect::<Result<Vec<_>, _>>()?;
            json!(base64::engine::general_purpose::STANDARD.encode(bytes))
        }
        "atob" => json!(base64::engine::general_purpose::STANDARD
            .decode(first.as_str().unwrap_or(""))
            .map_err(|_| "Base64 无效")?
            .into_iter()
            .map(char::from)
            .collect::<String>()),
        "aesEncrypt" | "aesDecrypt" => json!(aes(
            &bytes(&first)?,
            &bytes(args.get(2).ok_or("缺少密钥")?)?,
            &bytes(args.get(3).unwrap_or(&json!([])))?,
            args.get(1).and_then(Value::as_str).unwrap_or("cbc"),
            operation == "aesEncrypt"
        )?),
        "rsaEncrypt" => {
            use rsa::{pkcs1::DecodeRsaPublicKey, pkcs8::DecodePublicKey};
            let pem = args.get(1).and_then(Value::as_str).ok_or("缺少公钥")?;
            let key = rsa::RsaPublicKey::from_public_key_pem(pem)
                .or_else(|_| rsa::RsaPublicKey::from_pkcs1_pem(pem))
                .map_err(|_| "RSA 公钥错误")?;
            json!(key
                .encrypt(
                    &mut rand::thread_rng(),
                    rsa::Pkcs1v15Encrypt,
                    &bytes(&first)?
                )
                .map_err(|_| "RSA 加密失败")?)
        }
        "rsaDecrypt" => {
            use rsa::{pkcs1::DecodeRsaPrivateKey, pkcs8::DecodePrivateKey};
            let pem = args.get(1).and_then(Value::as_str).ok_or("缺少私钥")?;
            let key = rsa::RsaPrivateKey::from_pkcs8_pem(pem)
                .or_else(|_| rsa::RsaPrivateKey::from_pkcs1_pem(pem))
                .map_err(|_| "RSA 私钥错误")?;
            json!(key
                .decrypt(rsa::Pkcs1v15Encrypt, &bytes(&first)?)
                .map_err(|_| "RSA 解密失败")?)
        }
        "deflate" | "inflate" => {
            use std::io::{Read, Write};
            let data = bytes(&first)?;
            if operation == "deflate" {
                let mut encoder =
                    flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
                encoder.write_all(&data).map_err(|_| "压缩失败")?;
                json!(encoder.finish().map_err(|_| "压缩失败")?)
            } else {
                let decoder = flate2::read::ZlibDecoder::new(data.as_slice());
                let mut result = Vec::new();
                decoder
                    .take(16 * 1024 * 1024 + 1)
                    .read_to_end(&mut result)
                    .map_err(|_| "解压失败")?;
                if result.len() > 16 * 1024 * 1024 {
                    return Err("解压结果过大".into());
                }
                json!(result)
            }
        }
        _ => return Err("未知加密操作".into()),
    };
    Ok(output.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn aes_matches_existing_cryptojs_vectors() {
        // 由渲染层实际依赖 crypto-js 4.2.0 生成，防止仅自加密/解密掩盖协议变化。
        for (mode, expected) in [
            (
                "cbc",
                "46bd8517b809f65faf2cbb132d68eda8d1a62d96965fc4a8d909694750575ce8",
            ),
            (
                "ecb",
                "ad4e524da5556dd9006e507cbec8d6740950013d77ed2905ce50637eca5442ee",
            ),
            (
                "cfb",
                "62ee9afdf2eb52bd9530cc76c06880e38e5bd957befbad59a96485d0896e0f65",
            ),
            (
                "ctr",
                "62ee9afdf2eb52bd9530cc76c06880e3d0421d7bc75bde5119497cab9a504e20",
            ),
            (
                "ofb",
                "62ee9afdf2eb52bd9530cc76c06880e3b627cded8e44534f7acf76dbfa945f85",
            ),
        ] {
            let output = aes(
                b"music source data",
                b"0123456789abcdef",
                b"abcdef0123456789",
                mode,
                true,
            )
            .unwrap();
            let actual: String = output.iter().map(|byte| format!("{byte:02x}")).collect();
            assert_eq!(actual, expected, "{mode}");
        }
    }
    #[test]
    fn aes_modes_round_trip() {
        for key in [vec![1; 16], vec![2; 24], vec![3; 32]] {
            for mode in ["cbc", "ecb", "cfb", "ctr", "ofb"] {
                let encrypted = aes(b"music source data", &key, &[0; 16], mode, true).unwrap();
                assert_eq!(
                    aes(&encrypted, &key, &[0; 16], mode, false).unwrap(),
                    b"music source data"
                );
            }
        }
    }
}
