// Shared by the AST validator and the generated module. Never resolve arbitrary
// Telegram function names on the host.
pub fn path(name: &str) -> Option<&str> {
    let (root, rest) = name.split_once('.')?;
    if !matches!(root, "herokutl" | "hikkatl" | "telethon") {
        return None;
    }
    Some(rest.strip_prefix("tl.").unwrap_or(rest))
}

pub fn request(name: &str) -> Option<&str> {
    path(name)?.strip_prefix("functions.")
}

type Signature = (&'static [&'static str], usize);

pub fn forum_signature(method: &str) -> Option<Signature> {
    let (ns, name) = method.split_once('.')?;
    if !matches!(ns, "messages" | "channels") {
        return None;
    }
    macro_rules! args {
        ($n:literal,$($key:literal),*)=>{
            (if ns=="channels"{&["channel",$($key),*]}else{&["peer",$($key),*]},$n)
        }
    }
    Some(match name {
        "CreateForumTopicRequest" => args!(
            2,
            "title",
            "icon_color",
            "icon_emoji_id",
            "random_id",
            "send_as"
        ),
        "EditForumTopicRequest" => {
            args!(2, "topic_id", "title", "icon_emoji_id", "closed", "hidden")
        }
        "GetForumTopicsRequest" => {
            args!(1, "offset_date", "offset_id", "offset_topic", "limit", "q")
        }
        "GetForumTopicsByIDRequest" | "GetForumTopicsByIdRequest" => args!(2, "topics"),
        "DeleteTopicHistoryRequest" => args!(2, "top_msg_id"),
        "UpdatePinnedForumTopicRequest" => args!(3, "topic_id", "pinned"),
        "ReorderPinnedForumTopicsRequest" => args!(2, "order", "force"),
        "ToggleForumRequest" => args!(2, "enabled", "tabs", "sidebar"),
        "ToggleViewForumAsMessagesRequest" => args!(2, "enabled"),
        "ReadDiscussionRequest" => args!(3, "msg_id", "read_max_id"),
        "GetRepliesRequest" => args!(
            2,
            "msg_id",
            "offset_id",
            "offset_date",
            "add_offset",
            "limit",
            "max_id",
            "min_id",
            "hash"
        ),
        _ => return None,
    })
}

pub fn signature(method: &str) -> Option<Signature> {
    if let Some(sig) = forum_signature(method) {
        return Some(sig);
    }
    Some(match method {
        "payments.GetSavedStarGiftsRequest" => (
            &[
                "peer",
                "offset",
                "limit",
                "exclude_unsaved",
                "exclude_saved",
                "exclude_unlimited",
                "exclude_unique",
                "sort_by_value",
                "exclude_upgradable",
                "exclude_unupgradable",
                "peer_color_available",
                "exclude_hosted",
                "collection_id",
            ],
            3,
        ),
        "payments.GetUniqueStarGiftRequest" => (&["slug"], 1),
        "payments.SaveStarGiftRequest" => (&["stargift", "unsave"], 1),
        "messages.GetCustomEmojiDocumentsRequest" => (&["document_id"], 1),
        "help.GetPeerProfileColorsRequest" => (&["hash"], 1),
        "users.GetFullUserRequest" => (&["id"], 1),
        "types.InputSavedStarGiftUser" => (&["msg_id"], 1),
        "types.InputPeerChannel" | "types.InputChannel" => (&["channel_id", "access_hash"], 2),
        "types.PeerChannel" => (&["channel_id"], 1),
        "types.InputPeerSelf" | "types.InputUserSelf" => (&[], 0),
        _ => return None,
    })
}
