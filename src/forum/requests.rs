use super::*;

fn field<T: serde::de::DeserializeOwned>(v: &Value, k: &str) -> Result<T> {
    serde_json::from_value(v[k].clone()).map_err(|e| format!("{k}: {e}"))
}

fn positive(v: &Value, k: &str) -> Result<i32> {
    let id = field(v, k)?;
    if id <= 0 {
        return Err(format!("{k}: нужен положительный ID"));
    }
    Ok(id)
}

fn ids(v: &Value, k: &str) -> Result<Vec<i32>> {
    let list: Vec<i32> = field(v, k)?;
    if list.len() > 100 || list.iter().any(|&id| id <= 0) || (k == "topics" && list.is_empty()) {
        return Err(format!("Некорректный список {k}"));
    }
    Ok(list)
}

fn edit(peer: e::InputPeer, v: &Value) -> Result<f::messages::EditForumTopic> {
    let req = f::messages::EditForumTopic {
        peer,
        topic_id: positive(v, "topic_id")?,
        title: field(v, "title")?,
        icon_emoji_id: field(v, "icon_emoji_id")?,
        closed: field(v, "closed")?,
        hidden: field(v, "hidden")?,
    };
    if req
        .title
        .as_ref()
        .is_some_and(|s| s.trim().is_empty() || s.chars().count() > 128)
    {
        return Err("Недопустимое название топика".into());
    }
    if req.title.is_none()
        && req.icon_emoji_id.is_none()
        && req.closed.is_none()
        && req.hidden.is_none()
    {
        return Err("Нет изменений для топика".into());
    }
    Ok(req)
}

fn peer_json(p: e::Peer) -> Value {
    match p {
        e::Peer::Channel(c) => json!({"_type":"PeerChannel","channel_id":c.channel_id}),
        e::Peer::Chat(c) => json!({"_type":"PeerChat","chat_id":c.chat_id}),
        e::Peer::User(u) => json!({"_type":"PeerUser","user_id":u.user_id}),
    }
}

fn topic_json(t: e::ForumTopic) -> Value {
    match t {
        e::ForumTopic::Deleted(d) => json!({"_type":"ForumTopicDeleted","id":d.id}),
        e::ForumTopic::Topic(t) => json!({
            "_type":"ForumTopic","id":t.id,"title":t.title,"date":t.date,"icon_color":t.icon_color,
            "icon_emoji_id":t.icon_emoji_id,"top_message":t.top_message,"closed":t.closed,"hidden":t.hidden,
            "pinned":t.pinned,"my":t.my,"short":t.short,"title_missing":t.title_missing,
            "read_inbox_max_id":t.read_inbox_max_id,"read_outbox_max_id":t.read_outbox_max_id,
            "unread_count":t.unread_count,"unread_mentions_count":t.unread_mentions_count,
            "unread_reactions_count":t.unread_reactions_count,"from_id":peer_json(t.from_id),"peer":peer_json(t.peer)
        }),
    }
}

pub(crate) fn message_json(m: e::Message) -> Value {
    match m {
        e::Message::Empty(m) => json!({"_type":"MessageEmpty","id":m.id}),
        e::Message::Message(m) => {
            json!({"_type":"Message","id":m.id,"text":m.message,"message":m.message,
            "out":m.out,"date":m.date,"peer_id":peer_json(m.peer_id),"from_id":m.from_id.map(peer_json)})
        }
        e::Message::Service(m) => {
            let action = match m.action {
                e::MessageAction::TopicEdit(a) => {
                    json!({"_type":"MessageActionTopicEdit","title":a.title,"closed":a.closed,"hidden":a.hidden,"icon_emoji_id":a.icon_emoji_id})
                }
                e::MessageAction::TopicCreate(a) => {
                    json!({"_type":"MessageActionTopicCreate","title":a.title,"icon_color":a.icon_color,"icon_emoji_id":a.icon_emoji_id})
                }
                _ => Value::Null,
            };
            json!({"_type":"MessageService","id":m.id,"date":m.date,"action":action,"peer_id":peer_json(m.peer_id),"from_id":m.from_id.map(peer_json)})
        }
    }
}

pub(crate) fn page(
    kind: &str,
    count: i32,
    topics: Vec<e::ForumTopic>,
    messages: Vec<e::Message>,
    chats: Vec<e::Chat>,
    users: Vec<e::User>,
) -> Value {
    let users=users.into_iter().map(|user|match user{
        e::User::User(u)=>json!({"_type":"User","id":u.id,"first_name":u.first_name,"last_name":u.last_name,"username":u.username,"bot":u.bot}),
        e::User::Empty(u)=>json!({"_type":"UserEmpty","id":u.id})
    }).collect::<Vec<_>>();
    let chats=chats.into_iter().map(|chat|match chat{
        e::Chat::Channel(c)=>json!({"_type":"Channel","id":c.id,"title":c.title,"forum":c.forum,"username":c.username,"megagroup":c.megagroup}),
        e::Chat::Chat(c)=>json!({"_type":"Chat","id":c.id,"title":c.title}),
        other=>json!({"_type":"ChatEmpty","id":other.id()})
    }).collect::<Vec<_>>();
    json!({"_type":kind,"count":count,"topics":topics.into_iter().map(topic_json).collect::<Vec<_>>(),
        "messages":messages.into_iter().map(message_json).collect::<Vec<_>>(),"users":users,"chats":chats})
}

fn topics(e::messages::ForumTopics::Topics(t): e::messages::ForumTopics) -> Value {
    let mut result = page(
        "ForumTopics",
        t.count,
        t.topics,
        t.messages,
        t.chats,
        t.users,
    );
    result["pts"] = json!(t.pts);
    result["order_by_create_date"] = json!(t.order_by_create_date);
    result
}

pub(crate) fn replies(m: e::messages::Messages) -> Value {
    use e::messages::Messages::*;
    match m {
        Messages(v) => page(
            "Messages",
            v.messages.len() as i32,
            v.topics,
            v.messages,
            v.chats,
            v.users,
        ),
        Slice(v) => page(
            "MessagesSlice",
            v.count,
            v.topics,
            v.messages,
            v.chats,
            v.users,
        ),
        ChannelMessages(v) => page(
            "ChannelMessages",
            v.count,
            v.topics,
            v.messages,
            v.chats,
            v.users,
        ),
        NotModified(v) => json!({"_type":"MessagesNotModified","count":v.count}),
    }
}

fn updates(result: e::Updates) -> Result<Value> {
    let (chats, updates) = unpack(result)?;
    let mut data = page("Updates", 0, vec![], vec![], chats, vec![]);
    data["updates"]=Value::Array(updates.into_iter().filter_map(|update|Some(match update{
        e::Update::NewChannelMessage(m)=>json!({"_type":"UpdateNewChannelMessage","message":message_json(m.message)}),
        e::Update::EditChannelMessage(m)=>json!({"_type":"UpdateEditChannelMessage","message":message_json(m.message)}),
        e::Update::PinnedForumTopic(m)=>json!({"_type":"UpdatePinnedForumTopic","topic_id":m.topic_id,"pinned":m.pinned,"peer":peer_json(m.peer)}),
        e::Update::PinnedForumTopics(m)=>json!({"_type":"UpdatePinnedForumTopics","order":m.order,"peer":peer_json(m.peer)}),
        e::Update::MessageId(m)=>json!({"_type":"UpdateMessageID","id":m.id,"random_id":m.random_id}),
        _=>return None
    })).collect());
    Ok(data)
}

pub(super) async fn invoke(client: &Client, p: PeerRef, name: &str, v: &Value) -> Result<Value> {
    use f::messages as m;
    let peer: e::InputPeer = p.into();
    let channel = || match &peer {
        e::InputPeer::Channel(c) => Ok(e::InputChannel::Channel(t::InputChannel {
            channel_id: c.channel_id,
            access_hash: c.access_hash,
        })),
        _ => Err("Нужна супергруппа".to_owned()),
    };
    macro_rules! send {
        ($req:expr) => {
            client.invoke(&$req).await.map_err(|e| e.to_string())?
        };
    }
    let offset = |key| -> Result<i32> { Ok(field::<Option<i32>>(v, key)?.unwrap_or(0)) };
    let limit = || -> Result<i32> {
        Ok(field::<Option<i32>>(v, "limit")?
            .unwrap_or(100)
            .clamp(0, 100))
    };
    let response = match name {
        "EditForumTopicRequest" => send!(edit(peer, v)?),
        "GetForumTopicsRequest" => {
            return Ok(topics(send!(m::GetForumTopics {
                peer,
                q: field(v, "q")?,
                offset_date: offset("offset_date")?,
                offset_id: offset("offset_id")?,
                offset_topic: offset("offset_topic")?,
                limit: limit()?
            })));
        }
        "GetForumTopicsByIDRequest" | "GetForumTopicsByIdRequest" => {
            return Ok(topics(send!(m::GetForumTopicsById {
                peer,
                topics: ids(v, "topics")?
            })));
        }
        "UpdatePinnedForumTopicRequest" => send!(m::UpdatePinnedForumTopic {
            peer,
            topic_id: positive(v, "topic_id")?,
            pinned: field(v, "pinned")?
        }),
        "ReorderPinnedForumTopicsRequest" => send!(m::ReorderPinnedForumTopics {
            peer,
            order: ids(v, "order")?,
            force: field::<Option<bool>>(v, "force")?.unwrap_or(false)
        }),
        "ToggleForumRequest" => send!(f::channels::ToggleForum {
            channel: channel()?,
            enabled: field(v, "enabled")?,
            tabs: field::<Option<bool>>(v, "tabs")?.unwrap_or(false),
            sidebar: field::<Option<bool>>(v, "sidebar")?.unwrap_or(false)
        }),
        "ToggleViewForumAsMessagesRequest" => send!(f::channels::ToggleViewForumAsMessages {
            channel: channel()?,
            enabled: field(v, "enabled")?
        }),
        "DeleteTopicHistoryRequest" => {
            let e::messages::AffectedHistory::History(h) = send!(m::DeleteTopicHistory {
                peer,
                top_msg_id: positive(v, "top_msg_id")?
            });
            return Ok(
                json!({"_type":"AffectedHistory","pts":h.pts,"pts_count":h.pts_count,"offset":h.offset}),
            );
        }
        "ReadDiscussionRequest" => {
            return Ok(Value::Bool(send!(m::ReadDiscussion {
                peer,
                msg_id: positive(v, "msg_id")?,
                read_max_id: field(v, "read_max_id")?
            })));
        }
        "GetRepliesRequest" => {
            return Ok(replies(send!(m::GetReplies {
                peer,
                msg_id: positive(v, "msg_id")?,
                offset_date: offset("offset_date")?,
                offset_id: offset("offset_id")?,
                add_offset: offset("add_offset")?,
                limit: limit()?,
                max_id: offset("max_id")?,
                min_id: offset("min_id")?,
                hash: field::<Option<i64>>(v, "hash")?.unwrap_or(0)
            })));
        }
        _ => return Err(format!("Неизвестная операция форума: {name}")),
    };
    updates(response)
}

#[test]
fn edits_preserve_explicit_false_and_zero() {
    let req = edit(
        e::InputPeer::PeerSelf,
        &json!({"topic_id":1,"hidden":false,"icon_emoji_id":0}),
    )
    .unwrap();
    assert_eq!(req.hidden, Some(false));
    assert_eq!(req.icon_emoji_id, Some(0));
    assert_eq!(req.closed, None);
    assert!(edit(e::InputPeer::PeerSelf, &json!({"topic_id":1})).is_err());
    assert!(
        edit(
            e::InputPeer::PeerSelf,
            &json!({"topic_id":-1,"closed":true})
        )
        .is_err()
    );
}
