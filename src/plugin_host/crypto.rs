//! Sandboxed Fernet and Ed25519 host crypto adapter.

use aes::{
    Aes128,
    cipher::{Array, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit},
};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD as B64, URL_SAFE as B64_URL},
};
use hmac::{Hmac, Mac};
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use serde_json::{Value, json};
use sha2::Sha256;
use std::time::{SystemTime, UNIX_EPOCH};

type HmacSha256 = Hmac<Sha256>;

const MAX_DATA_BYTES: usize = 4 * 1024 * 1024;
const MAX_KEY_BYTES: usize = 16 * 1024;
const MAX_KEY_INPUT_LEN: usize = MAX_KEY_BYTES.div_ceil(3) * 4;
const MAX_SIG_BYTES: usize = 1024;

const FERNET_VERSION: u8 = 0x80;
const FERNET_KEY_LEN: usize = 32;
const FERNET_IV_LEN: usize = 16;
const FERNET_HMAC_LEN: usize = 32;
const FERNET_OVERHEAD: usize = 1 + 8 + FERNET_IV_LEN + FERNET_HMAC_LEN;
const FERNET_MIN_TOKEN_LEN: usize = FERNET_OVERHEAD + 16;
const MAX_FERNET_TOKEN_BYTES: usize = FERNET_OVERHEAD + MAX_DATA_BYTES + 16;
const MAX_FERNET_TOKEN_B64_LEN: usize = MAX_FERNET_TOKEN_BYTES.div_ceil(3) * 4;
const FERNET_MAX_CLOCK_SKEW: u64 = 60;

const ED25519_KEY_LEN: usize = 32;
// RFC 8410 id-Ed25519 OID (1.3.101.112).
const ED25519_ALG_ID_VALUE: [u8; 5] = [0x06, 0x03, 0x2b, 0x65, 0x70];
// RFC 8410 / OpenSSL / Python cryptography PKCS#8 v1 prefix (16 bytes + 32-byte seed = 48 bytes).
const ED25519_PKCS8_V1_PREFIX: [u8; 16] = [
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
];
// RFC 8410 SubjectPublicKeyInfo prefix (12 bytes + 32-byte public key = 44 bytes).
const ED25519_SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

pub(super) fn dispatch(req: &Value) -> Result<Value, String> {
    let action = req["action"].as_str().ok_or("Missing crypto action")?;
    match action {
        "fernet_generate_key" => op_fernet_generate_key(),
        "fernet_encrypt" => op_fernet_encrypt(req),
        "fernet_decrypt" => op_fernet_decrypt(req),
        "ed25519_generate" => op_ed25519_generate(),
        "ed25519_from_private" => op_ed25519_from_private(req),
        "ed25519_sign" => op_ed25519_sign(req),
        "ed25519_verify" => op_ed25519_verify(req),
        "ed25519_export" => op_ed25519_export(req),
        _ => Err(format!("Unsupported crypto action: {action}")),
    }
}

fn req_str<'a>(req: &'a Value, key: &str) -> Result<&'a str, String> {
    req.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("Missing or invalid {key}"))
}

fn opt_u64(req: &Value, key: &str) -> Result<Option<u64>, String> {
    match req.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_u64().map(Some).ok_or_else(|| format!("Invalid {key}")),
    }
}

fn now_unix_secs() -> Result<u64, String> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|e| format!("System clock error: {e}"))
}

fn decode_std_b64(s: &str, max_bytes: usize, label: &str) -> Result<Vec<u8>, String> {
    let max_b64 = max_bytes.div_ceil(3) * 4;
    if s.len() > max_b64 {
        return Err(format!("{label} exceeds maximum size of {max_bytes} bytes"));
    }
    let bytes = B64
        .decode(s)
        .map_err(|e| format!("Invalid {label} base64: {e}"))?;
    if bytes.len() > max_bytes {
        return Err(format!("{label} exceeds maximum size of {max_bytes} bytes"));
    }
    Ok(bytes)
}

fn decode_data_b64(req: &Value) -> Result<Vec<u8>, String> {
    decode_std_b64(req_str(req, "data_b64")?, MAX_DATA_BYTES, "data")
}

fn parse_fernet_key(req: &Value) -> Result<([u8; 16], [u8; 16]), String> {
    let key_str = req_str(req, "key")?;
    if key_str.len() > 64 {
        return Err("Fernet key must be 32 url-safe base64-encoded bytes".into());
    }
    let key = B64_URL
        .decode(key_str)
        .map_err(|_| "Fernet key must be 32 url-safe base64-encoded bytes".to_string())?;
    if key.len() != FERNET_KEY_LEN {
        return Err("Fernet key must be 32 url-safe base64-encoded bytes".into());
    }
    let signing_key: [u8; 16] = key[..16].try_into().unwrap();
    let encryption_key: [u8; 16] = key[16..32].try_into().unwrap();
    Ok((signing_key, encryption_key))
}

fn pkcs7_pad(data: &[u8]) -> Vec<u8> {
    let pad_len = 16 - (data.len() % 16);
    let mut out = Vec::with_capacity(data.len() + pad_len);
    out.extend_from_slice(data);
    out.resize(data.len() + pad_len, pad_len as u8);
    out
}

fn pkcs7_unpad(buf: &mut Vec<u8>) -> Result<(), String> {
    if buf.is_empty() || !buf.len().is_multiple_of(16) {
        return Err("InvalidToken: invalid padded block length".into());
    }
    let pad = usize::from(*buf.last().unwrap());
    if pad == 0 || pad > 16 || pad > buf.len() {
        return Err("InvalidToken: invalid PKCS7 padding".into());
    }
    let pad_byte = pad as u8;
    let start = buf.len() - pad;
    let mut diff = 0u8;
    for &b in &buf[start..] {
        diff |= b ^ pad_byte;
    }
    if diff != 0 {
        return Err("InvalidToken: invalid PKCS7 padding".into());
    }
    buf.truncate(start);
    Ok(())
}

fn aes128_cbc_encrypt(key: &[u8; 16], iv: &[u8; 16], buf: &mut [u8]) {
    let cipher = Aes128::new(&Array::from(*key));
    let mut prev = *iv;
    for chunk in buf.chunks_exact_mut(16) {
        let mut xored = [0u8; 16];
        for i in 0..16 {
            xored[i] = chunk[i] ^ prev[i];
        }
        let mut block = Array::from(xored);
        cipher.encrypt_block(&mut block);
        let ct: [u8; 16] = block.into();
        chunk.copy_from_slice(&ct);
        prev = ct;
    }
}

fn aes128_cbc_decrypt(key: &[u8; 16], iv: &[u8; 16], buf: &mut [u8]) {
    let cipher = Aes128::new(&Array::from(*key));
    let mut prev = *iv;
    for chunk in buf.chunks_exact_mut(16) {
        let ct: [u8; 16] = chunk.try_into().unwrap();
        let mut block = Array::from(ct);
        cipher.decrypt_block(&mut block);
        let dec: [u8; 16] = block.into();
        for i in 0..16 {
            chunk[i] = dec[i] ^ prev[i];
        }
        prev = ct;
    }
}

fn fernet_encrypt_parts(
    signing_key: &[u8; 16],
    encryption_key: &[u8; 16],
    data: &[u8],
    timestamp: u64,
    iv: [u8; 16],
) -> Result<String, String> {
    let mut ciphertext = pkcs7_pad(data);
    aes128_cbc_encrypt(encryption_key, &iv, &mut ciphertext);

    let mut payload = Vec::with_capacity(FERNET_OVERHEAD + ciphertext.len());
    payload.push(FERNET_VERSION);
    payload.extend_from_slice(&timestamp.to_be_bytes());
    payload.extend_from_slice(&iv);
    payload.extend_from_slice(&ciphertext);

    let mut mac =
        HmacSha256::new_from_slice(signing_key).map_err(|_| "Invalid HMAC key".to_string())?;
    mac.update(&payload);
    let tag = mac.finalize().into_bytes();
    payload.extend_from_slice(&tag);

    Ok(B64_URL.encode(&payload))
}

fn op_fernet_generate_key() -> Result<Value, String> {
    let mut key = [0u8; FERNET_KEY_LEN];
    getrandom::fill(&mut key).map_err(|e| format!("Random generation failed: {e}"))?;
    Ok(json!({ "key": B64_URL.encode(key) }))
}

fn op_fernet_encrypt(req: &Value) -> Result<Value, String> {
    let (signing_key, encryption_key) = parse_fernet_key(req)?;
    let data = decode_data_b64(req)?;
    let timestamp = match opt_u64(req, "timestamp")? {
        Some(ts) => ts,
        None => now_unix_secs()?,
    };
    let mut iv = [0u8; FERNET_IV_LEN];
    getrandom::fill(&mut iv).map_err(|e| format!("Random generation failed: {e}"))?;
    let token = fernet_encrypt_parts(&signing_key, &encryption_key, &data, timestamp, iv)?;
    Ok(json!({ "token": token }))
}

fn op_fernet_decrypt(req: &Value) -> Result<Value, String> {
    let (signing_key, encryption_key) = parse_fernet_key(req)?;
    let token_str = req_str(req, "token")?;
    let ttl = opt_u64(req, "ttl")?;

    if token_str.len() > MAX_FERNET_TOKEN_B64_LEN {
        return Err("InvalidToken: token exceeds maximum size".into());
    }
    let raw = B64_URL
        .decode(token_str)
        .map_err(|_| "InvalidToken: invalid base64 token".to_string())?;
    if raw.len() < FERNET_MIN_TOKEN_LEN || raw.len() > MAX_FERNET_TOKEN_BYTES {
        return Err("InvalidToken: malformed token length".into());
    }
    if raw[0] != FERNET_VERSION {
        return Err("InvalidToken: unsupported token version".into());
    }
    let ciphertext_len = raw.len() - FERNET_OVERHEAD;
    if ciphertext_len == 0 || !ciphertext_len.is_multiple_of(16) {
        return Err("InvalidToken: malformed ciphertext length".into());
    }

    let mac_offset = raw.len() - FERNET_HMAC_LEN;
    let signed_payload = &raw[..mac_offset];
    let tag = &raw[mac_offset..];
    let mut mac =
        HmacSha256::new_from_slice(&signing_key).map_err(|_| "Invalid HMAC key".to_string())?;
    mac.update(signed_payload);
    mac.verify_slice(tag)
        .map_err(|_| "InvalidToken: HMAC verification failed".to_string())?;

    if let Some(ttl) = ttl {
        let timestamp = u64::from_be_bytes(raw[1..9].try_into().unwrap());
        let now = now_unix_secs()?;
        if u128::from(timestamp) + u128::from(ttl) < u128::from(now) {
            return Err("InvalidToken: token expired".into());
        }
        if u128::from(now) + u128::from(FERNET_MAX_CLOCK_SKEW) < u128::from(timestamp) {
            return Err("InvalidToken: token timestamp is too far in the future".into());
        }
    }

    let iv: [u8; 16] = raw[9..25].try_into().unwrap();
    let mut plaintext = raw[25..mac_offset].to_vec();
    aes128_cbc_decrypt(&encryption_key, &iv, &mut plaintext);
    pkcs7_unpad(&mut plaintext)?;
    if plaintext.len() > MAX_DATA_BYTES {
        return Err("InvalidToken: plaintext exceeds maximum size".into());
    }

    Ok(json!({ "data_b64": B64.encode(&plaintext) }))
}

fn encode_pkcs8_v1(seed: &[u8; ED25519_KEY_LEN]) -> [u8; 48] {
    let mut out = [0u8; 48];
    out[..16].copy_from_slice(&ED25519_PKCS8_V1_PREFIX);
    out[16..].copy_from_slice(seed);
    out
}

fn encode_spki(pubkey: &[u8; ED25519_KEY_LEN]) -> [u8; 44] {
    let mut out = [0u8; 44];
    out[..12].copy_from_slice(&ED25519_SPKI_PREFIX);
    out[12..].copy_from_slice(pubkey);
    out
}

fn encode_pem(label: &str, der: &[u8]) -> Vec<u8> {
    let b64 = B64.encode(der);
    let mut out = String::with_capacity(label.len() * 2 + b64.len() + 64);
    out.push_str("-----BEGIN ");
    out.push_str(label);
    out.push_str("-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).expect("base64 is valid ASCII"));
        out.push('\n');
    }
    out.push_str("-----END ");
    out.push_str(label);
    out.push_str("-----\n");
    out.into_bytes()
}

fn starts_with_pem_header(bytes: &[u8]) -> bool {
    let trimmed = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .map_or(&[][..], |i| &bytes[i..]);
    trimmed.starts_with(b"-----BEGIN ")
}

fn decode_pem(bytes: &[u8], expected_label: &str) -> Result<Vec<u8>, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "PEM is not valid UTF-8".to_string())?;
    let begin = format!("-----BEGIN {expected_label}-----");
    let end = format!("-----END {expected_label}-----");
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let first = lines
        .next()
        .ok_or_else(|| format!("Empty PEM (expected {expected_label})"))?;
    if first != begin {
        return Err(format!("Invalid PEM header: expected {expected_label}"));
    }
    let mut b64 = String::new();
    let mut found_end = false;
    for line in lines.by_ref() {
        if line == end {
            found_end = true;
            break;
        }
        if line.starts_with("-----") {
            return Err(format!("Unexpected PEM boundary in {expected_label}"));
        }
        b64.extend(line.chars().filter(|c| !c.is_ascii_whitespace()));
    }
    if !found_end {
        return Err(format!("Missing PEM footer for {expected_label}"));
    }
    if lines.next().is_some() {
        return Err("Unexpected trailing data after PEM footer".into());
    }
    B64.decode(&b64)
        .map_err(|e| format!("Invalid PEM base64 body: {e}"))
}

fn read_der_tlv(input: &[u8]) -> Result<(u8, &[u8], &[u8]), String> {
    let (&tag, rest) = input
        .split_first()
        .ok_or_else(|| "Unexpected EOF in DER".to_string())?;
    let (&first_len, rest) = rest
        .split_first()
        .ok_or_else(|| "Unexpected EOF in DER length".to_string())?;
    let (len, rest) = if first_len < 0x80 {
        (usize::from(first_len), rest)
    } else {
        let num_bytes = usize::from(first_len & 0x7f);
        if num_bytes == 0 || num_bytes > 4 || rest.len() < num_bytes {
            return Err("Invalid DER length encoding".into());
        }
        let (len_bytes, rest) = rest.split_at(num_bytes);
        let mut len = 0usize;
        for &b in len_bytes {
            len = (len << 8) | usize::from(b);
        }
        (len, rest)
    };
    if rest.len() < len {
        return Err("Truncated DER element".into());
    }
    let (val, tail) = rest.split_at(len);
    Ok((tag, val, tail))
}

fn extract_ed25519_seed_from_pkcs8(der: &[u8]) -> Result<[u8; ED25519_KEY_LEN], String> {
    let (tag, seq, tail) = read_der_tlv(der)?;
    if tag != 0x30 || !tail.is_empty() {
        return Err("Invalid PKCS#8 outer SEQUENCE".into());
    }
    let (ver_tag, ver_val, rest) = read_der_tlv(seq)?;
    if ver_tag != 0x02 || !(ver_val == [0] || ver_val == [1]) {
        return Err("Unsupported PKCS#8 version".into());
    }
    let (alg_tag, alg_val, rest) = read_der_tlv(rest)?;
    if alg_tag != 0x30 || alg_val != ED25519_ALG_ID_VALUE {
        return Err("Not an Ed25519 PKCS#8 key".into());
    }
    let (priv_tag, priv_octets, _rest) = read_der_tlv(rest)?;
    if priv_tag != 0x04 {
        return Err("Invalid PKCS#8 privateKey field".into());
    }
    let (inner_tag, seed_bytes, inner_tail) = read_der_tlv(priv_octets)?;
    if inner_tag != 0x04 || !inner_tail.is_empty() || seed_bytes.len() != ED25519_KEY_LEN {
        return Err("Invalid Ed25519 CurvePrivateKey encoding".into());
    }
    Ok(seed_bytes.try_into().unwrap())
}

fn parse_pkcs8_der(der: &[u8]) -> Result<([u8; ED25519_KEY_LEN], Ed25519KeyPair), String> {
    let kp = Ed25519KeyPair::from_pkcs8_maybe_unchecked(der)
        .map_err(|e| format!("Invalid Ed25519 PKCS#8 key: {e}"))?;
    let seed = extract_ed25519_seed_from_pkcs8(der)?;
    let check_kp = Ed25519KeyPair::from_seed_unchecked(&seed)
        .map_err(|_| "Invalid Ed25519 seed".to_string())?;
    if check_kp.public_key().as_ref() != kp.public_key().as_ref() {
        return Err("Inconsistent Ed25519 PKCS#8 key".into());
    }
    Ok((seed, kp))
}

fn parse_private_key(input: &str) -> Result<([u8; ED25519_KEY_LEN], Ed25519KeyPair), String> {
    if input.len() > MAX_KEY_INPUT_LEN {
        return Err("Private key input exceeds maximum size".into());
    }
    if input.trim_start().starts_with("-----BEGIN ") {
        let der = decode_pem(input.as_bytes(), "PRIVATE KEY")?;
        return parse_pkcs8_der(&der);
    }
    let raw = decode_std_b64(input, MAX_KEY_BYTES, "private key")?;
    if raw.len() == ED25519_KEY_LEN {
        let seed: [u8; ED25519_KEY_LEN] = raw.try_into().unwrap();
        let kp = Ed25519KeyPair::from_seed_unchecked(&seed)
            .map_err(|_| "Invalid Ed25519 private key".to_string())?;
        return Ok((seed, kp));
    }
    if starts_with_pem_header(&raw) {
        let der = decode_pem(&raw, "PRIVATE KEY")?;
        return parse_pkcs8_der(&der);
    }
    parse_pkcs8_der(&raw)
}

fn parse_spki_der(der: &[u8]) -> Result<[u8; ED25519_KEY_LEN], String> {
    if der.len() != ED25519_SPKI_PREFIX.len() + ED25519_KEY_LEN
        || !der.starts_with(&ED25519_SPKI_PREFIX)
    {
        return Err("Invalid Ed25519 SubjectPublicKeyInfo DER".into());
    }
    Ok(der[ED25519_SPKI_PREFIX.len()..].try_into().unwrap())
}

fn parse_public_key(input: &str) -> Result<[u8; ED25519_KEY_LEN], String> {
    if input.len() > MAX_KEY_INPUT_LEN {
        return Err("Public key input exceeds maximum size".into());
    }
    if input.trim_start().starts_with("-----BEGIN ") {
        let der = decode_pem(input.as_bytes(), "PUBLIC KEY")?;
        return parse_spki_der(&der);
    }
    let raw = decode_std_b64(input, MAX_KEY_BYTES, "public key")?;
    if raw.len() == ED25519_KEY_LEN {
        return Ok(raw.try_into().unwrap());
    }
    if starts_with_pem_header(&raw) {
        let der = decode_pem(&raw, "PUBLIC KEY")?;
        return parse_spki_der(&der);
    }
    parse_spki_der(&raw)
}

fn op_ed25519_generate() -> Result<Value, String> {
    let mut seed = [0u8; ED25519_KEY_LEN];
    getrandom::fill(&mut seed).map_err(|e| format!("Random generation failed: {e}"))?;
    let kp = Ed25519KeyPair::from_seed_unchecked(&seed)
        .map_err(|_| "Failed to construct Ed25519 key pair".to_string())?;
    Ok(json!({
        "private_b64": B64.encode(seed),
        "public_b64": B64.encode(kp.public_key().as_ref()),
    }))
}

fn op_ed25519_from_private(req: &Value) -> Result<Value, String> {
    let private_input = req_str(req, "private_b64")?;
    let (seed, kp) = parse_private_key(private_input)?;
    let pkcs8 = encode_pkcs8_v1(&seed);
    Ok(json!({
        "private_b64": B64.encode(seed),
        "public_b64": B64.encode(kp.public_key().as_ref()),
        "pkcs8_b64": B64.encode(pkcs8),
    }))
}

fn op_ed25519_sign(req: &Value) -> Result<Value, String> {
    let private_input = req_str(req, "private_b64")?;
    let (_, kp) = parse_private_key(private_input)?;
    let data = decode_data_b64(req)?;
    let sig = kp.sign(&data);
    Ok(json!({ "sig_b64": B64.encode(sig.as_ref()) }))
}

fn op_ed25519_verify(req: &Value) -> Result<Value, String> {
    let public_input = req_str(req, "public_b64")?;
    let pub_raw = parse_public_key(public_input)?;
    let data = decode_data_b64(req)?;
    let sig = decode_std_b64(req_str(req, "sig_b64")?, MAX_SIG_BYTES, "signature")?;
    UnparsedPublicKey::new(&ED25519, &pub_raw)
        .verify(&data, &sig)
        .map_err(|_| "InvalidSignature".to_string())?;
    Ok(json!({ "valid": true }))
}

fn op_ed25519_export(req: &Value) -> Result<Value, String> {
    let kind = req_str(req, "kind")?;
    let key_input = req_str(req, "key_b64")?;
    let encoding = req_str(req, "encoding")?;
    let format = req_str(req, "format")?;

    let bytes = match kind {
        "private" => {
            let (seed, _) = parse_private_key(key_input)?;
            match (encoding, format) {
                ("Raw", "Raw") => seed.to_vec(),
                ("DER", "PKCS8") => encode_pkcs8_v1(&seed).to_vec(),
                ("PEM", "PKCS8") => encode_pem("PRIVATE KEY", &encode_pkcs8_v1(&seed)),
                _ => {
                    return Err(format!(
                        "Unsupported private key export: encoding={encoding}, format={format}"
                    ));
                }
            }
        }
        "public" => {
            let pub_raw = parse_public_key(key_input)?;
            match (encoding, format) {
                ("Raw", "Raw") => pub_raw.to_vec(),
                ("DER", "SubjectPublicKeyInfo") => encode_spki(&pub_raw).to_vec(),
                ("PEM", "SubjectPublicKeyInfo") => encode_pem("PUBLIC KEY", &encode_spki(&pub_raw)),
                _ => {
                    return Err(format!(
                        "Unsupported public key export: encoding={encoding}, format={format}"
                    ));
                }
            }
        }
        _ => return Err(format!("Unsupported key kind: {kind}")),
    };

    Ok(json!({ "bytes_b64": B64.encode(&bytes) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Deterministic vectors cross-checked with Python cryptography 50.0.2.
    const PY_FERNET_KEY: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
    const PY_FERNET_TOK: &str = "gAAAAABlU_EAEBESExQVFhcYGRobHB0eH96m_P3ywtTFyP1F05tBvIDEWkdntB9PHCM1YAfgm0Tqxw-OHpop199b19Qf8ZTPLg==";
    const PY_FERNET_TOK_EMPTY: &str = "gAAAAABlU_EAEBESExQVFhcYGRobHB0eH5xU1XFwLPoPA_NiFWdrq3hpIdtWlV_SrX47DRRp86UWSI0LP_fktQlVIFdjReq9HA==";
    const PY_FERNET_TOK_16: &str = "gAAAAABlU_EAEBESExQVFhcYGRobHB0eHw_yHwO9rhrm-typDeRgQ8YryFUnTtBs9K7v5icmMIFufS3nCmaobzOfzu7cuYZoP-d_Ej8MdV8mM9Zy0Hh8p8c=";

    const PY_ED_SEED_B64: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
    const PY_ED_PUB_B64: &str = "A6EHv/POEL4dcN0Y50vAmWfk1jCbpQ1fHdyGZBJVMbg=";
    const PY_ED_SIG_B64: &str =
        "h7K19g5r5SMjNQXXNMvwYwsdhZJDM9wzPTTH2fq/QTFjLErS6YlVmsqwxttl6ZsAD/NxbDTrKL/oy+fiJ26EDQ==";
    const PY_ED_PKCS8_DER_B64: &str =
        "MC4CAQAwBQYDK2VwBCIEIAABAgMEBQYHCAkKCwwNDg8QERITFBUWFxgZGhscHR4f";
    const PY_ED_PKCS8_PEM: &str = "-----BEGIN PRIVATE KEY-----\nMC4CAQAwBQYDK2VwBCIEIAABAgMEBQYHCAkKCwwNDg8QERITFBUWFxgZGhscHR4f\n-----END PRIVATE KEY-----\n";
    const PY_ED_SPKI_DER_B64: &str = "MCowBQYDK2VwAyEAA6EHv/POEL4dcN0Y50vAmWfk1jCbpQ1fHdyGZBJVMbg=";
    const PY_ED_SPKI_PEM: &str = "-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEAA6EHv/POEL4dcN0Y50vAmWfk1jCbpQ1fHdyGZBJVMbg=\n-----END PUBLIC KEY-----\n";

    #[test]
    fn fernet_generate_key_format() {
        let r1 = dispatch(&json!({ "action": "fernet_generate_key" })).unwrap();
        let r2 = dispatch(&json!({ "action": "fernet_generate_key" })).unwrap();
        let k1 = r1["key"].as_str().unwrap();
        let k2 = r2["key"].as_str().unwrap();
        assert_eq!(k1.len(), 44);
        assert!(k1.ends_with('='));
        assert_eq!(B64_URL.decode(k1).unwrap().len(), 32);
        assert_ne!(k1, k2);
    }

    #[test]
    fn fernet_roundtrip_various_sizes() {
        let key = dispatch(&json!({ "action": "fernet_generate_key" })).unwrap()["key"]
            .as_str()
            .unwrap()
            .to_string();

        let all_bytes: Vec<u8> = (0u8..=255).collect();
        let cases: Vec<&[u8]> = vec![
            b"",
            b"a",
            b"0123456789abcde",
            b"0123456789abcdef",
            b"0123456789abcdefg",
            &all_bytes,
        ];
        for plain in cases {
            let enc = dispatch(&json!({
                "action": "fernet_encrypt",
                "key": key,
                "data_b64": B64.encode(plain),
            }))
            .unwrap();
            let token = enc["token"].as_str().unwrap();
            let dec = dispatch(&json!({
                "action": "fernet_decrypt",
                "key": key,
                "token": token,
            }))
            .unwrap();
            let out = B64.decode(dec["data_b64"].as_str().unwrap()).unwrap();
            assert_eq!(out, plain);
        }
    }

    #[test]
    fn fernet_python_cryptography_interop_vectors() {
        let signing_key: [u8; 16] = core::array::from_fn(|i| i as u8);
        let encryption_key: [u8; 16] = core::array::from_fn(|i| (i + 16) as u8);
        let iv: [u8; 16] = core::array::from_fn(|i| (i + 16) as u8);

        assert_eq!(
            fernet_encrypt_parts(
                &signing_key,
                &encryption_key,
                b"hello fernet!",
                1_700_000_000,
                iv
            )
            .unwrap(),
            PY_FERNET_TOK
        );
        assert_eq!(
            fernet_encrypt_parts(&signing_key, &encryption_key, b"", 1_700_000_000, iv).unwrap(),
            PY_FERNET_TOK_EMPTY
        );
        assert_eq!(
            fernet_encrypt_parts(
                &signing_key,
                &encryption_key,
                b"0123456789abcdef",
                1_700_000_000,
                iv
            )
            .unwrap(),
            PY_FERNET_TOK_16
        );

        for (tok, expected) in [
            (PY_FERNET_TOK, b"hello fernet!".as_slice()),
            (PY_FERNET_TOK_EMPTY, b"".as_slice()),
            (PY_FERNET_TOK_16, b"0123456789abcdef".as_slice()),
        ] {
            let dec = dispatch(&json!({
                "action": "fernet_decrypt",
                "key": PY_FERNET_KEY,
                "token": tok,
            }))
            .unwrap();
            assert_eq!(
                B64.decode(dec["data_b64"].as_str().unwrap()).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn fernet_wrong_key_and_tampered_tokens() {
        let key1 = dispatch(&json!({ "action": "fernet_generate_key" })).unwrap()["key"]
            .as_str()
            .unwrap()
            .to_string();
        let key2 = dispatch(&json!({ "action": "fernet_generate_key" })).unwrap()["key"]
            .as_str()
            .unwrap()
            .to_string();

        let tok = dispatch(&json!({
            "action": "fernet_encrypt",
            "key": key1,
            "data_b64": B64.encode(b"secret payload"),
        }))
        .unwrap()["token"]
            .as_str()
            .unwrap()
            .to_string();

        // Wrong valid key.
        let err = dispatch(&json!({
            "action": "fernet_decrypt",
            "key": key2,
            "token": tok,
        }))
        .unwrap_err();
        assert!(err.contains("InvalidToken"), "unexpected error: {err}");

        // Malformed key.
        assert!(
            dispatch(&json!({
                "action": "fernet_encrypt",
                "key": "not-a-valid-key",
                "data_b64": "",
            }))
            .is_err()
        );

        // Tamper every section of the token (version, timestamp, IV, ciphertext, HMAC).
        let raw = B64_URL.decode(&tok).unwrap();
        for pos in [0, 1, 9, 25, raw.len() - 1] {
            let mut tampered = raw.clone();
            tampered[pos] ^= 0x01;
            let err = dispatch(&json!({
                "action": "fernet_decrypt",
                "key": key1,
                "token": B64_URL.encode(&tampered),
            }))
            .unwrap_err();
            assert!(
                err.contains("InvalidToken"),
                "pos {pos} unexpected error: {err}"
            );
        }

        // Truncated token and invalid base64 token.
        for bad_tok in ["", "!!!not_base64!!!", &B64_URL.encode(&raw[..40])] {
            let err = dispatch(&json!({
                "action": "fernet_decrypt",
                "key": key1,
                "token": bad_tok,
            }))
            .unwrap_err();
            assert!(err.contains("InvalidToken"), "unexpected error: {err}");
        }

        // Valid HMAC over ciphertext whose decrypted plaintext has invalid PKCS7 padding.
        let key_bytes = B64_URL.decode(&key1).unwrap();
        let signing_key: [u8; 16] = key_bytes[..16].try_into().unwrap();
        let encryption_key: [u8; 16] = key_bytes[16..32].try_into().unwrap();
        let iv = [7u8; 16];
        let bad_blocks: [[u8; 16]; 3] = [
            [0u8; 16],                                         // trailing 0x00
            [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 17], // pad > 16
            [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2],  // mismatched pad byte
        ];
        for mut bad_padded in bad_blocks {
            aes128_cbc_encrypt(&encryption_key, &iv, &mut bad_padded);
            let mut crafted = Vec::new();
            crafted.push(FERNET_VERSION);
            crafted.extend_from_slice(&now_unix_secs().unwrap().to_be_bytes());
            crafted.extend_from_slice(&iv);
            crafted.extend_from_slice(&bad_padded);
            let mut mac = HmacSha256::new_from_slice(&signing_key).unwrap();
            mac.update(&crafted);
            crafted.extend_from_slice(&mac.finalize().into_bytes());
            let err = dispatch(&json!({
                "action": "fernet_decrypt",
                "key": key1,
                "token": B64_URL.encode(&crafted),
            }))
            .unwrap_err();
            assert!(err.contains("InvalidToken"), "unexpected error: {err}");
        }
    }

    #[test]
    fn fernet_ttl_validation() {
        let key = dispatch(&json!({ "action": "fernet_generate_key" })).unwrap()["key"]
            .as_str()
            .unwrap()
            .to_string();
        let now = now_unix_secs().unwrap();

        // Fresh token passes TTL.
        let fresh = dispatch(&json!({
            "action": "fernet_encrypt",
            "key": key,
            "data_b64": B64.encode(b"fresh"),
            "timestamp": now,
        }))
        .unwrap()["token"]
            .as_str()
            .unwrap()
            .to_string();
        let ok = dispatch(&json!({
            "action": "fernet_decrypt",
            "key": key,
            "token": fresh,
            "ttl": 60,
        }))
        .unwrap();
        assert_eq!(
            B64.decode(ok["data_b64"].as_str().unwrap()).unwrap(),
            b"fresh"
        );

        // Expired token fails TTL, succeeds without TTL.
        let expired = dispatch(&json!({
            "action": "fernet_encrypt",
            "key": key,
            "data_b64": B64.encode(b"old"),
            "timestamp": now.saturating_sub(120),
        }))
        .unwrap()["token"]
            .as_str()
            .unwrap()
            .to_string();
        let err = dispatch(&json!({
            "action": "fernet_decrypt",
            "key": key,
            "token": expired,
            "ttl": 30,
        }))
        .unwrap_err();
        assert!(err.contains("InvalidToken"), "unexpected error: {err}");
        let no_ttl = dispatch(&json!({
            "action": "fernet_decrypt",
            "key": key,
            "token": expired,
        }))
        .unwrap();
        assert_eq!(
            B64.decode(no_ttl["data_b64"].as_str().unwrap()).unwrap(),
            b"old"
        );

        // Far-future token fails clock skew check when TTL is set.
        let future = dispatch(&json!({
            "action": "fernet_encrypt",
            "key": key,
            "data_b64": B64.encode(b"future"),
            "timestamp": now + 300,
        }))
        .unwrap()["token"]
            .as_str()
            .unwrap()
            .to_string();
        let err = dispatch(&json!({
            "action": "fernet_decrypt",
            "key": key,
            "token": future,
            "ttl": 600,
        }))
        .unwrap_err();
        assert!(err.contains("InvalidToken"), "unexpected error: {err}");
    }

    #[test]
    fn ed25519_generate_sign_verify_and_invalid_signature() {
        let pair = dispatch(&json!({ "action": "ed25519_generate" })).unwrap();
        let priv_b64 = pair["private_b64"].as_str().unwrap();
        let pub_b64 = pair["public_b64"].as_str().unwrap();
        assert_eq!(B64.decode(priv_b64).unwrap().len(), 32);
        assert_eq!(B64.decode(pub_b64).unwrap().len(), 32);

        let msg_b64 = B64.encode(b"hello ed25519");
        let sig_b64 = dispatch(&json!({
            "action": "ed25519_sign",
            "private_b64": priv_b64,
            "data_b64": msg_b64,
        }))
        .unwrap()["sig_b64"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(B64.decode(&sig_b64).unwrap().len(), 64);

        let verified = dispatch(&json!({
            "action": "ed25519_verify",
            "public_b64": pub_b64,
            "data_b64": msg_b64,
            "sig_b64": sig_b64,
        }))
        .unwrap();
        assert_eq!(verified, json!({ "valid": true }));

        // Tampered signature -> InvalidSignature.
        let mut bad_sig = B64.decode(&sig_b64).unwrap();
        bad_sig[0] ^= 0x80;
        let err = dispatch(&json!({
            "action": "ed25519_verify",
            "public_b64": pub_b64,
            "data_b64": msg_b64,
            "sig_b64": B64.encode(&bad_sig),
        }))
        .unwrap_err();
        assert_eq!(err, "InvalidSignature");

        // Wrong message -> InvalidSignature.
        let err = dispatch(&json!({
            "action": "ed25519_verify",
            "public_b64": pub_b64,
            "data_b64": B64.encode(b"other message"),
            "sig_b64": sig_b64,
        }))
        .unwrap_err();
        assert_eq!(err, "InvalidSignature");

        // Wrong public key -> InvalidSignature.
        let other = dispatch(&json!({ "action": "ed25519_generate" })).unwrap();
        let err = dispatch(&json!({
            "action": "ed25519_verify",
            "public_b64": other["public_b64"],
            "data_b64": msg_b64,
            "sig_b64": sig_b64,
        }))
        .unwrap_err();
        assert_eq!(err, "InvalidSignature");
    }

    #[test]
    fn ed25519_python_interop_and_export_import() {
        // From raw seed matches Python public key, PKCS#8 DER, and signature.
        let imported = dispatch(&json!({
            "action": "ed25519_from_private",
            "private_b64": PY_ED_SEED_B64,
        }))
        .unwrap();
        assert_eq!(imported["private_b64"].as_str().unwrap(), PY_ED_SEED_B64);
        assert_eq!(imported["public_b64"].as_str().unwrap(), PY_ED_PUB_B64);
        assert_eq!(imported["pkcs8_b64"].as_str().unwrap(), PY_ED_PKCS8_DER_B64);

        let msg_b64 = B64.encode(b"ratko ed25519 test message");
        let sig = dispatch(&json!({
            "action": "ed25519_sign",
            "private_b64": PY_ED_SEED_B64,
            "data_b64": msg_b64,
        }))
        .unwrap();
        assert_eq!(sig["sig_b64"].as_str().unwrap(), PY_ED_SIG_B64);

        // Export private key in Raw, DER/PKCS8, PEM/PKCS8.
        let exp_priv_raw = dispatch(&json!({
            "action": "ed25519_export",
            "kind": "private",
            "key_b64": PY_ED_SEED_B64,
            "encoding": "Raw",
            "format": "Raw",
        }))
        .unwrap();
        assert_eq!(exp_priv_raw["bytes_b64"].as_str().unwrap(), PY_ED_SEED_B64);

        let exp_priv_der = dispatch(&json!({
            "action": "ed25519_export",
            "kind": "private",
            "key_b64": PY_ED_SEED_B64,
            "encoding": "DER",
            "format": "PKCS8",
        }))
        .unwrap();
        assert_eq!(
            exp_priv_der["bytes_b64"].as_str().unwrap(),
            PY_ED_PKCS8_DER_B64
        );

        let exp_priv_pem = dispatch(&json!({
            "action": "ed25519_export",
            "kind": "private",
            "key_b64": PY_ED_SEED_B64,
            "encoding": "PEM",
            "format": "PKCS8",
        }))
        .unwrap();
        let pem_bytes = B64
            .decode(exp_priv_pem["bytes_b64"].as_str().unwrap())
            .unwrap();
        assert_eq!(std::str::from_utf8(&pem_bytes).unwrap(), PY_ED_PKCS8_PEM);

        // Export public key in Raw, DER/SPKI, PEM/SPKI.
        let exp_pub_raw = dispatch(&json!({
            "action": "ed25519_export",
            "kind": "public",
            "key_b64": PY_ED_PUB_B64,
            "encoding": "Raw",
            "format": "Raw",
        }))
        .unwrap();
        assert_eq!(exp_pub_raw["bytes_b64"].as_str().unwrap(), PY_ED_PUB_B64);

        let exp_pub_der = dispatch(&json!({
            "action": "ed25519_export",
            "kind": "public",
            "key_b64": PY_ED_PUB_B64,
            "encoding": "DER",
            "format": "SubjectPublicKeyInfo",
        }))
        .unwrap();
        assert_eq!(
            exp_pub_der["bytes_b64"].as_str().unwrap(),
            PY_ED_SPKI_DER_B64
        );

        let exp_pub_pem = dispatch(&json!({
            "action": "ed25519_export",
            "kind": "public",
            "key_b64": PY_ED_PUB_B64,
            "encoding": "PEM",
            "format": "SubjectPublicKeyInfo",
        }))
        .unwrap();
        let pub_pem_bytes = B64
            .decode(exp_pub_pem["bytes_b64"].as_str().unwrap())
            .unwrap();
        assert_eq!(std::str::from_utf8(&pub_pem_bytes).unwrap(), PY_ED_SPKI_PEM);

        // Re-import private key from DER, base64-encoded PEM, raw PEM string, and CRLF PEM.
        let crlf_pem = PY_ED_PKCS8_PEM.replace('\n', "\r\n");
        for priv_input in [
            PY_ED_PKCS8_DER_B64.to_string(),
            B64.encode(PY_ED_PKCS8_PEM.as_bytes()),
            PY_ED_PKCS8_PEM.to_string(),
            B64.encode(crlf_pem.as_bytes()),
        ] {
            let res = dispatch(&json!({
                "action": "ed25519_from_private",
                "private_b64": priv_input,
            }))
            .unwrap();
            assert_eq!(res["private_b64"].as_str().unwrap(), PY_ED_SEED_B64);
            assert_eq!(res["public_b64"].as_str().unwrap(), PY_ED_PUB_B64);
            assert_eq!(res["pkcs8_b64"].as_str().unwrap(), PY_ED_PKCS8_DER_B64);
        }

        // Also import ring PKCS#8 v2 DER (with embedded public key) and reject corrupted v2.
        let rng = ring::rand::SystemRandom::new();
        let ring_v2_doc = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let ring_kp = Ed25519KeyPair::from_pkcs8(ring_v2_doc.as_ref()).unwrap();
        let from_v2 = dispatch(&json!({
            "action": "ed25519_from_private",
            "private_b64": B64.encode(ring_v2_doc.as_ref()),
        }))
        .unwrap();
        assert_eq!(
            from_v2["public_b64"].as_str().unwrap(),
            B64.encode(ring_kp.public_key().as_ref())
        );
        let mut bad_v2 = ring_v2_doc.as_ref().to_vec();
        *bad_v2.last_mut().unwrap() ^= 0x01;
        assert!(
            dispatch(&json!({
                "action": "ed25519_from_private",
                "private_b64": B64.encode(&bad_v2),
            }))
            .is_err()
        );

        // Verify signature using raw, SPKI DER, base64-encoded SPKI PEM, and raw SPKI PEM.
        for pub_input in [
            PY_ED_PUB_B64.to_string(),
            PY_ED_SPKI_DER_B64.to_string(),
            B64.encode(PY_ED_SPKI_PEM.as_bytes()),
            PY_ED_SPKI_PEM.to_string(),
        ] {
            let ok = dispatch(&json!({
                "action": "ed25519_verify",
                "public_b64": pub_input,
                "data_b64": msg_b64,
                "sig_b64": PY_ED_SIG_B64,
            }))
            .unwrap();
            assert_eq!(ok, json!({ "valid": true }));
        }

        // Reject invalid export combinations and wrong PEM labels.
        assert!(
            dispatch(&json!({
                "action": "ed25519_export",
                "kind": "private",
                "key_b64": PY_ED_SEED_B64,
                "encoding": "PEM",
                "format": "Raw",
            }))
            .is_err()
        );
        assert!(
            dispatch(&json!({
                "action": "ed25519_export",
                "kind": "public",
                "key_b64": PY_ED_PUB_B64,
                "encoding": "DER",
                "format": "PKCS8",
            }))
            .is_err()
        );
        assert!(
            dispatch(&json!({
                "action": "ed25519_from_private",
                "private_b64": PY_ED_SPKI_PEM,
            }))
            .is_err()
        );
        assert!(
            dispatch(&json!({
                "action": "ed25519_verify",
                "public_b64": PY_ED_PKCS8_PEM,
                "data_b64": msg_b64,
                "sig_b64": PY_ED_SIG_B64,
            }))
            .is_err()
        );
    }

    #[test]
    fn enforces_data_size_limit_and_unknown_action() {
        let key = dispatch(&json!({ "action": "fernet_generate_key" })).unwrap()["key"]
            .as_str()
            .unwrap()
            .to_string();
        let too_big = B64.encode(vec![0u8; MAX_DATA_BYTES + 1]);
        assert!(
            dispatch(&json!({
                "action": "fernet_encrypt",
                "key": key,
                "data_b64": too_big,
            }))
            .is_err()
        );
        assert!(
            dispatch(&json!({
                "action": "ed25519_sign",
                "private_b64": PY_ED_SEED_B64,
                "data_b64": too_big,
            }))
            .is_err()
        );
        assert!(dispatch(&json!({ "action": "unknown_op" })).is_err());
        assert!(dispatch(&json!({})).is_err());
    }
}
