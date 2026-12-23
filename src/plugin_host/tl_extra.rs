use crate::forum::requests::{page, replies};
use grammers_client::tl::{enums as e, functions as f, types as t};
use serde_json::{Value, json};

fn username(value: &Value) -> Result<&str, String> {
    let name = value.as_str().ok_or("Expected username")?;
    let name = name.strip_prefix('@').unwrap_or(name);
    if !(1..=32).contains(&name.len())
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        || !name.bytes().any(|b| b.is_ascii_alphabetic())
    {
        return Err("Invalid username".into());
    }
    Ok(name)
}

fn ids(value: &Value) -> Result<Vec<e::InputMessage>, String> {
    let list = value
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(std::slice::from_ref(value));
    if !(1..=20).contains(&list.len()) {
        return Err("Expected 1..20 message IDs".into());
    }
    list.iter()
        .map(|v| {
            let id = v
                .get("id")
                .unwrap_or(v)
                .as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .filter(|n| *n > 0)
                .ok_or("Invalid message ID")?;
            Ok(e::InputMessage::Id(t::InputMessageId { id }))
        })
        .collect()
}

fn entities(kind: &str, chats: Vec<e::Chat>, users: Vec<e::User>) -> Value {
    let mut p = page(kind, 0, vec![], vec![], chats, users);
    json!({"_type":kind, "chats":p["chats"].take(), "users":p["users"].take()})
}

fn full(e::messages::ChatFull::Full(x): e::messages::ChatFull) -> Result<Value, String> {
    let info = match x.full_chat {
        e::ChatFull::Full(c) => json!({"_type":"ChatFull","id":c.id,"about":c.about,
            "pinned_msg_id":c.pinned_msg_id,"ttl_period":c.ttl_period}),
        e::ChatFull::ChannelFull(c) => json!({"_type":"ChannelFull","id":c.id,"about":c.about,
            "participants_count":c.participants_count,"online_count":c.online_count,
            "linked_chat_id":c.linked_chat_id,"pinned_msg_id":c.pinned_msg_id,
            "slowmode_seconds":c.slowmode_seconds,"ttl_period":c.ttl_period,"pts":c.pts}),
        _ => return Err("Unsupported chat type".into()),
    };
    // Basic groups can include the entire membership in users.
    let mut result = entities("ChatFull", x.chats, vec![]);
    result["full_chat"] = info;
    Ok(result)
}

pub(super) fn invoke(
    host: &super::HostState,
    method: &str,
    params: &Value,
) -> Result<Value, String> {
    params.as_object().ok_or("Expected named TL parameters")?;
    let handle = host.handle.as_ref().ok_or("Async runtime недоступен")?;
    let client = host.client.as_ref().ok_or("Telegram недоступен")?;
    macro_rules! read {
        ($req:expr) => {{
            let req = $req;
            handle
                .block_on(client.invoke(&req))
                .map_err(|e| e.to_string())?
        }};
    }
    let peer = |v: &Value| -> Result<e::InputPeer, String> {
        let v = ["id", "channel_id", "chat_id", "user_id"]
            .iter()
            .find_map(|k| v.get(*k))
            .unwrap_or(v);
        if matches!(v.as_str(), Some("me" | "self")) {
            return Ok(e::InputPeer::PeerSelf);
        }
        if v.is_null() || v.as_str() == Some("current") {
            return Ok(host.peer.ok_or("Чат недоступен")?.into());
        }
        if let Some(id) = v.as_i64().or_else(|| v.as_str()?.parse().ok()) {
            if let Some(p) = host.peer
                && (p.id.bot_api_dialog_id() == Some(id) || p.id.bare_id() == Some(id))
            {
                return Ok(p.into());
            }
            if id > 0 && id == host.me_id {
                return Ok(e::InputPeer::PeerSelf);
            }
            return Err("Only current chat or self may be addressed by ID".into());
        }
        let name = username(v)?;
        handle.block_on(async {
            let p = client
                .resolve_username(name)
                .await
                .map_err(|e| e.to_string())?
                .ok_or("Username not found")?;
            Ok(p.to_ref()
                .await
                .map_err(|e| e.to_string())?
                .ok_or("Peer unavailable")?
                .into())
        })
    };
    let channel = || -> Result<e::InputChannel, String> {
        let e::InputPeer::Channel(c) = peer(&params["channel"])? else {
            return Err("Expected channel".into());
        };
        Ok(e::InputChannel::Channel(t::InputChannel {
            channel_id: c.channel_id,
            access_hash: c.access_hash,
        }))
    };
    let int = |key: &str, default: i32| -> Result<i32, String> {
        match &params[key] {
            Value::Null => Ok(default),
            v => serde::Deserialize::deserialize(v).map_err(|e| format!("{key}: {e}")),
        }
    };
    match method {
        "messages.GetHistoryRequest" => Ok(replies(read!(f::messages::GetHistory {
            peer: peer(&params["peer"])?,
            offset_id: int("offset_id", 0)?,
            offset_date: int("offset_date", 0)?,
            add_offset: int("add_offset", 0)?,
            limit: int("limit", 20)?.clamp(1, 50),
            max_id: int("max_id", 0)?,
            min_id: int("min_id", 0)?,
            hash: match &params["hash"] {
                Value::Null => 0,
                v => v.as_i64().ok_or("Invalid hash")?,
            },
        }))),
        "messages.GetMessagesRequest" => {
            // Non-channel message IDs are account-wide. Check the entire response,
            // including mixed batches, before exposing any associated entities.
            let (key, id) = match peer(&params["peer"])? {
                e::InputPeer::Chat(c) => ("chat_id", c.chat_id),
                e::InputPeer::User(u) => ("user_id", u.user_id),
                e::InputPeer::PeerSelf if host.me_id > 0 => ("user_id", host.me_id),
                _ => return Err("Expected user or basic group".into()),
            };
            let result = replies(read!(f::messages::GetMessages {
                id: ids(&params["id"])?
            }));
            for m in result["messages"].as_array().ok_or("Expected messages")? {
                if m["_type"] != "MessageEmpty" && m["peer_id"][key].as_i64() != Some(id) {
                    return Err("Message unavailable in this chat".into());
                }
            }
            Ok(result)
        }
        "channels.GetMessagesRequest" => Ok(replies(read!(f::channels::GetMessages {
            channel: channel()?,
            id: ids(&params["id"])?,
        }))),
        "channels.GetFullChannelRequest" => full(read!(f::channels::GetFullChannel {
            channel: channel()?,
        })),
        "messages.GetFullChatRequest" => {
            let e::InputPeer::Chat(c) = peer(&params["chat_id"])? else {
                return Err("Expected basic group".into());
            };
            full(read!(f::messages::GetFullChat { chat_id: c.chat_id }))
        }
        "messages.GetDiscussionMessageRequest" => {
            let msg_id = int("msg_id", 0)?;
            if msg_id <= 0 {
                return Err("Invalid msg_id".into());
            }
            let e::messages::DiscussionMessage::Message(x) =
                read!(f::messages::GetDiscussionMessage {
                    peer: peer(&params["peer"])?,
                    msg_id,
                });
            let mut result = page(
                "DiscussionMessage",
                x.messages.len() as i32,
                vec![],
                x.messages,
                x.chats,
                x.users,
            );
            result["max_id"] = json!(x.max_id);
            result["read_inbox_max_id"] = json!(x.read_inbox_max_id);
            result["read_outbox_max_id"] = json!(x.read_outbox_max_id);
            result["unread_count"] = json!(x.unread_count);
            Ok(result)
        }
        "help.GetConfigRequest" => {
            let e::Config::Config(c) = read!(f::help::GetConfig {});
            Ok(json!({"_type":"Config","date":c.date,"expires":c.expires,
                "test_mode":c.test_mode,"this_dc":c.this_dc,"chat_size_max":c.chat_size_max,
                "megagroup_size_max":c.megagroup_size_max,"forwarded_count_max":c.forwarded_count_max,
                "edit_time_limit":c.edit_time_limit,"caption_length_max":c.caption_length_max,
                "message_length_max":c.message_length_max}))
        }
        "help.GetNearestDcRequest" => {
            let e::NearestDc::Dc(d) = read!(f::help::GetNearestDc {});
            Ok(
                json!({"_type":"NearestDc","country":d.country,"this_dc":d.this_dc,"nearest_dc":d.nearest_dc}),
            )
        }
        "users.GetUsersRequest" => {
            let value = match &params["id"] {
                Value::Array(a) if a.len() == 1 => &a[0],
                Value::Array(_) | Value::Null => return Err("Expected one user".into()),
                v => v,
            };
            let user = match peer(value)? {
                e::InputPeer::PeerSelf => e::InputUser::UserSelf,
                e::InputPeer::User(u) => e::InputUser::User(t::InputUser {
                    user_id: u.user_id,
                    access_hash: u.access_hash,
                }),
                _ => return Err("Expected user".into()),
            };
            let users = read!(f::users::GetUsers { id: vec![user] });
            Ok(entities("Users", vec![], users)["users"].take())
        }
        "contacts.ResolveUsernameRequest" => {
            let e::contacts::ResolvedPeer::Peer(x) = read!(f::contacts::ResolveUsername {
                username: username(&params["username"])?.to_owned(),
                referer: None,
            });
            let mut result = entities("ResolvedPeer", x.chats, x.users);
            result["peer"] = match x.peer {
                e::Peer::User(u) => json!({"_type":"PeerUser","user_id":u.user_id}),
                e::Peer::Chat(c) => json!({"_type":"PeerChat","chat_id":c.chat_id}),
                e::Peer::Channel(c) => json!({"_type":"PeerChannel","channel_id":c.channel_id}),
            };
            Ok(result)
        }
        _ => Err(format!("Unsupported TL method: {method}")),
    }
}
