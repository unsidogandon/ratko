use serde_json::{Map, Value};
use std::{collections::HashMap, sync::LazyLock};

const MAX_INPUT: usize = 4 * 1024 * 1024;
const MAX_STRING: usize = 1024 * 1024;
const MAX_VECTOR: usize = 10_000;
const MAX_DEPTH: usize = 32;
const MAX_VALUES: usize = 100_000;
const VECTOR: u32 = 0x1cb5c415;

struct Constructor {
    name: String,
    result: &'static str,
    fields: Vec<Field>,
}

struct Field {
    name: &'static str,
    ty: &'static str,
    flag: Option<(usize, u32)>,
    hidden: bool,
}

fn flag_index(name: &str) -> usize {
    match name {
        "flags" => 0,
        "flags2" => 1,
        _ => panic!("unknown flag word in sdk/api.tl"),
    }
}

// Filter by wire field, before dropping the constructor namespace. Some
// sensitive constructors use innocuous field names such as `bytes` or `hash`.
fn hidden(ctor: &str, name: &str) -> bool {
    ctor.starts_with("auth.")
        || ctor.starts_with("secure")
        || ctor.starts_with("encrypted")
        || ctor.starts_with("account.password")
        || matches!(
            ctor,
            "authorization" | "webAuthorization" | "updateNewAuthorization" | "postAddress"
        )
        || name.split('_').any(|part| {
            matches!(
                part,
                "hash"
                    | "secret"
                    | "key"
                    | "keys"
                    | "auth"
                    | "authorization"
                    | "authorizations"
                    | "token"
                    | "tokens"
                    | "phone"
                    | "email"
                    | "password"
                    | "credentials"
                    | "credential"
                    | "session"
                    | "sessions"
                    | "nonce"
                    | "signature"
                    | "proof"
                    | "ip"
                    | "seed"
                    | "encrypted"
                    | "encryption"
                    | "srp"
            ) && name != "hash"
        })
        || name.starts_with("salt")
        || matches!(
            name,
            "file_reference"
                | "vcard"
                | "payload"
                | "passkeys"
                | "authenticator_data"
                | "payment_data"
                | "provider_data"
                | "code"
                | "g_a"
                | "g_b"
                | "g_a_or_b"
                | "shipping_address"
                | "gift_code_slug"
        )
}

// Only the bundled, trusted schema is parsed here, never response data.
static SCHEMA: LazyLock<HashMap<u32, Constructor>> = LazyLock::new(|| {
    let mut schema = HashMap::new();
    for line in include_str!("../../sdk/api.tl").lines() {
        let line = line.split("//").next().unwrap().trim();
        if line == "---functions---" {
            break;
        }
        if line.is_empty() || line.starts_with("vector#") || line == "---types---" {
            continue;
        }
        let (lhs, result) = line.strip_suffix(';').unwrap().split_once(" = ").unwrap();
        let mut words = lhs.split_ascii_whitespace();
        let (ctor, hex) = words.next().unwrap().split_once('#').unwrap();
        let id = u32::from_str_radix(hex, 16).unwrap();
        let mut name = ctor.rsplit('.').next().unwrap().to_owned();
        name[..1].make_ascii_uppercase();
        let fields = words
            .map(|word| {
                let (name, spec) = word.split_once(':').unwrap();
                let (flag, ty) = match spec.split_once('?') {
                    Some((condition, ty)) => {
                        let (word, bit) = condition.split_once('.').unwrap();
                        (
                            Some((flag_index(word), 1u32 << bit.parse::<u32>().unwrap())),
                            ty,
                        )
                    }
                    None => (None, spec),
                };
                Field {
                    name,
                    ty,
                    flag,
                    hidden: hidden(ctor, name),
                }
            })
            .collect();
        schema.insert(
            id,
            Constructor {
                name,
                result,
                fields,
            },
        );
    }
    schema
});

pub(super) fn decode(bytes: &[u8], result: &str) -> Result<Value, String> {
    if bytes.len() > MAX_INPUT || result.len() > 256 {
        return Err("TL input too large".into());
    }
    // Validate even empty vectors, whose elements will never be visited.
    let mut base = result;
    while let Some(inner) = element(base) {
        base = inner;
    }
    if !matches!(base, "int" | "long" | "double" | "string" | "bytes")
        && !SCHEMA.values().any(|c| c.result == base)
    {
        return Err("Unknown TL result type".into());
    }
    let mut reader = Reader {
        bytes,
        remaining: MAX_VALUES,
    };
    let value = reader.value(result, 0)?;
    if !reader.bytes.is_empty() {
        return Err("Trailing TL bytes".into());
    }
    Ok(value)
}

fn element(ty: &str) -> Option<&str> {
    ty.strip_prefix("Vector<")?.strip_suffix('>')
}

struct Reader<'a> {
    bytes: &'a [u8],
    remaining: usize,
}

type ReadResult<T> = Result<T, &'static str>;

impl<'a> Reader<'a> {
    fn charge(&mut self, n: usize) -> ReadResult<()> {
        self.remaining = self.remaining.checked_sub(n).ok_or("Too many TL values")?;
        Ok(())
    }

    fn take(&mut self, n: usize) -> ReadResult<&'a [u8]> {
        let (head, tail) = self.bytes.split_at_checked(n).ok_or("Truncated TL data")?;
        self.bytes = tail;
        Ok(head)
    }

    fn word(&mut self) -> ReadResult<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn blob(&mut self) -> ReadResult<&'a [u8]> {
        let (len, header) = match self.take(1)?[0] {
            255 => return Err("Invalid TL length"),
            254 => {
                let b = self.take(3)?;
                let len = u32::from_le_bytes([b[0], b[1], b[2], 0]) as usize;
                if !(254..=MAX_STRING).contains(&len) {
                    return Err("Invalid TL length");
                }
                (len, 4)
            }
            n => (n as usize, 1),
        };
        let data = self.take(len)?;
        self.take((4 - (header + len) % 4) % 4)?;
        Ok(data)
    }

    fn value(&mut self, ty: &str, depth: usize) -> ReadResult<Value> {
        if depth >= MAX_DEPTH {
            return Err("TL nesting too deep");
        }
        self.charge(1)?;
        match ty {
            "int" => Ok((self.word()? as i32).into()),
            "long" => Ok(i64::from_le_bytes(self.take(8)?.try_into().unwrap()).into()),
            "double" => {
                let n = f64::from_le_bytes(self.take(8)?.try_into().unwrap());
                if !n.is_finite() {
                    return Err("Non-finite TL double");
                }
                Ok(n.into())
            }
            "string" => Ok(std::str::from_utf8(self.blob()?)
                .map_err(|_| "Invalid TL string")?
                .into()),
            "bytes" => {
                let data = self.blob()?;
                self.charge(data.len())?;
                Ok(Value::from(data))
            }
            "true" => Ok(true.into()),
            _ => {
                let id = self.word()?;
                if let Some(inner) = element(ty) {
                    if id != VECTOR {
                        return Err("Expected TL vector");
                    }
                    let n = self.word()? as usize;
                    if n > MAX_VECTOR || n > self.remaining || n > self.bytes.len() / 4 {
                        return Err("Invalid TL vector length");
                    }
                    let mut items = Vec::with_capacity(n);
                    for _ in 0..n {
                        items.push(self.value(inner, depth + 1)?);
                    }
                    return Ok(Value::Array(items));
                }
                let ctor = SCHEMA
                    .get(&id)
                    .filter(|c| c.result == ty)
                    .ok_or("Unexpected TL constructor")?;
                match ty {
                    "Bool" => return Ok((id == 0x997275b5).into()),
                    "True" => return Ok(true.into()),
                    "Null" => return Ok(Value::Null),
                    _ => {}
                }
                let mut flags = [0u32; 2];
                let mut object = Map::new();
                object.insert("_type".into(), ctor.name.clone().into());
                for field in &ctor.fields {
                    if field.ty == "#" {
                        flags[flag_index(field.name)] = self.word()?;
                        continue;
                    }
                    let value = if field.flag.is_some_and(|(i, mask)| flags[i] & mask == 0) {
                        self.charge(1)?;
                        if field.ty == "true" {
                            false.into()
                        } else {
                            Value::Null
                        }
                    } else {
                        self.value(field.ty, depth + 1)?
                    };
                    if !field.hidden {
                        object.insert(field.name.into(), value);
                    }
                }
                Ok(Value::Object(object))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use grammers_client::tl::{Serializable, enums, types};
    use serde_json::json;

    #[test]
    fn nested_stickers_and_vector() {
        let stickers = vec![enums::Document::Empty(types::DocumentEmpty { id: -42 })];
        let expected = json!([{"_type":"DocumentEmpty","id":-42}]);
        assert_eq!(
            decode(&stickers.to_bytes(), "Vector<Document>").unwrap(),
            expected
        );
        let reply = enums::messages::Stickers::Stickers(types::messages::Stickers {
            hash: 123,
            stickers,
        });
        assert_eq!(
            decode(&reply.to_bytes(), "messages.Stickers").unwrap(),
            json!({"_type":"Stickers","hash":123,"stickers":expected})
        );
    }

    #[test]
    fn flags_bools_and_redaction() {
        for field in [
            "phone",
            "phone_number",
            "auth_key",
            "future_auth_token",
            "secret",
        ] {
            assert!(hidden("user", field));
        }
        let photo = enums::UserProfilePhoto::Photo(types::UserProfilePhoto {
            has_video: true,
            personal: false,
            photo_id: 4,
            stripped_thumb: None,
            dc_id: 2,
        });
        assert_eq!(
            decode(&photo.to_bytes(), "UserProfilePhoto").unwrap(),
            json!({"_type":"UserProfilePhoto","has_video":true,"personal":false,
                "photo_id":4,"stripped_thumb":null,"dc_id":2})
        );
        assert_eq!(decode(&false.to_bytes(), "Bool").unwrap(), false);
        let peer = enums::InputPeer::User(types::InputPeerUser {
            user_id: 7,
            access_hash: 99,
        });
        assert_eq!(
            decode(&peer.to_bytes(), "InputPeer").unwrap(),
            json!({"_type":"InputPeerUser","user_id":7})
        );
    }

    #[test]
    fn rejects_invalid_frames_and_limits() {
        let bytes = true.to_bytes();
        assert!(decode(&bytes, "Document").is_err());
        assert!(decode(&bytes[..3], "Bool").is_err());
        assert!(decode(&bytes.repeat(2), "Bool").is_err());
        assert!(decode(&vec![1i32; MAX_VECTOR + 1].to_bytes(), "Vector<int>").is_err());
        let mut nested = bytes;
        let mut ty = "Bool".to_owned();
        for _ in 0..MAX_DEPTH {
            nested = [
                VECTOR.to_le_bytes().as_slice(),
                &1u32.to_le_bytes(),
                &nested,
            ]
            .concat();
            ty = format!("Vector<{ty}>");
        }
        assert!(decode(&nested, &ty).is_err());
    }
}
