use grammers_client::tl::{enums, functions};
use serde_json::{Value, json};

pub(super) fn invoke(
    host: &super::HostState,
    method: &str,
    params: &Value,
) -> Result<Value, String> {
    let params = params.as_object().ok_or("Expected named TL parameters")?;
    macro_rules! param {
        ($name:literal, $default:expr) => {
            match params.get($name) {
                None | Some(Value::Null) => $default,
                Some(value) => serde::Deserialize::deserialize(value)
                    .map_err(|e| format!("Invalid {}: {e}", $name))?,
            }
        };
    }
    macro_rules! read {
        ($request:expr) => {{
            let request = $request;
            let handle = host.handle.as_ref().ok_or("Async runtime недоступен")?;
            let client = host.client.as_ref().ok_or("Telegram недоступен")?;
            handle
                .block_on(client.invoke(&request))
                .map(|response| response.into_json())
                .map_err(|e| e.to_string())
        }};
    }

    match method {
        "payments.GetSavedStarGiftsRequest" => {
            if !matches!(
                params.get("peer").and_then(Value::as_str),
                Some("me" | "self")
            ) {
                return Err("Only peer='me' or 'self' is supported".into());
            }
            let limit: i32 = param!("limit", 100);
            read!(functions::payments::GetSavedStarGifts {
                peer: enums::InputPeer::PeerSelf,
                offset: param!("offset", String::new()),
                limit: limit.clamp(1, 100),
                collection_id: param!("collection_id", None),
                exclude_unsaved: param!("exclude_unsaved", false),
                exclude_saved: param!("exclude_saved", false),
                exclude_unlimited: param!("exclude_unlimited", false),
                exclude_unique: param!("exclude_unique", false),
                sort_by_value: param!("sort_by_value", false),
                exclude_upgradable: param!("exclude_upgradable", false),
                exclude_unupgradable: param!("exclude_unupgradable", false),
                peer_color_available: param!("peer_color_available", false),
                exclude_hosted: param!("exclude_hosted", false),
            })
        }
        "payments.GetUniqueStarGiftRequest" => read!(functions::payments::GetUniqueStarGift {
            slug: param!("slug", return Err("Missing slug".into())),
        }),
        "help.GetPeerProfileColorsRequest" => read!(functions::help::GetPeerProfileColors {
            hash: param!("hash", 0),
        }),
        "messages.GetCustomEmojiDocumentsRequest" => {
            read!(functions::messages::GetCustomEmojiDocuments {
                document_id: param!("document_id", return Err("Missing document_id".into())),
            })
        }
        _ => Err(format!("Unsupported TL method: {method}")),
    }
}

trait IntoJson {
    fn into_json(self) -> Value;
}

impl<T: IntoJson> IntoJson for Option<T> {
    fn into_json(self) -> Value {
        self.map_or(Value::Null, IntoJson::into_json)
    }
}

impl<T: IntoJson> IntoJson for Vec<T> {
    fn into_json(self) -> Value {
        Value::Array(self.into_iter().map(IntoJson::into_json).collect())
    }
}

macro_rules! scalars {
    ($($ty:ty),*) => {$(
        impl IntoJson for $ty {
            fn into_json(self) -> Value { self.into() }
        }
    )*};
}
scalars!(bool, i32, i64, u8, f64, String);

// Use constructor names rather than grammers' abbreviated enum variants.
macro_rules! response {
    ($ty:path { $($variant:ident => $name:ident $(($value:ident: $($field:ident),*))?),* $(,)? }) => {
        impl IntoJson for $ty {
            fn into_json(self) -> Value {
                match self {
                    $(Self::$variant $(($value))? => {
                        let object = json!({"_type": stringify!($name)});
                        $(
                            let mut object = object;
                            $(object[stringify!($field).trim_start_matches("r#")] = $value.$field.into_json();)*
                        )?
                        object
                    }),*
                }
            }
        }
    };
}

response! { enums::payments::SavedStarGifts {
    Gifts => SavedStarGifts(x: count, chat_notifications_enabled, gifts, next_offset, chats, users),
} }

response! { enums::payments::UniqueStarGift {
    Gift => UniqueStarGift(x: gift, chats, users),
} }

response! { enums::help::PeerColors {
    NotModified => PeerColorsNotModified,
    Colors => PeerColors(x: hash, colors),
} }

response! { enums::Document {
    Empty => DocumentEmpty(x: id),
    Document => Document(x:
        id, access_hash, file_reference, date, mime_type, size, thumbs, video_thumbs, dc_id,
        attributes
    ),
} }

response! { enums::SavedStarGift {
    Gift => SavedStarGift(x:
        name_hidden, unsaved, refunded, can_upgrade, pinned_to_top, upgrade_separate, from_id, date,
        gift, message, msg_id, saved_id, convert_stars, upgrade_stars, can_export_at,
        transfer_stars, can_transfer_at, can_resell_at, collection_id, prepaid_upgrade_hash,
        drop_original_details_stars, gift_num, can_craft_at
    ),
} }

response! { enums::Chat {
    Empty => ChatEmpty(x: id),
    Chat => Chat(x:
        creator, left, deactivated, call_active, call_not_empty, noforwards, id, title, photo,
        participants_count, date, version, migrated_to, admin_rights, default_banned_rights
    ),
    Forbidden => ChatForbidden(x: id, title),
    Channel => Channel(x:
        creator, left, broadcast, verified, megagroup, restricted, signatures, min, scam, has_link,
        has_geo, slowmode_enabled, call_active, call_not_empty, fake, gigagroup, noforwards,
        join_to_send, join_request, forum, stories_hidden, stories_hidden_min, stories_unavailable,
        signature_profiles, autotranslation, broadcast_messages_allowed, monoforum, forum_tabs,
        in_news, forum_sidebar, id, access_hash, title, username, photo, date, restriction_reason,
        admin_rights, banned_rights, default_banned_rights, participants_count, usernames,
        stories_max_id, color, profile_color, emoji_status, level, subscription_until_date,
        bot_verification_icon, send_paid_messages_stars, linked_monoforum_id, linked_community_id,
        pinned_msg_id
    ),
    ChannelForbidden => ChannelForbidden(x:
        broadcast, megagroup, monoforum, id, access_hash, title, until_date
    ),
    CommunityForbidden => CommunityForbidden(x: id, access_hash, title),
    Community => Community(x:
        creator, left, min, collapsed_in_dialogs, id, access_hash, title, photo, date, admin_rights,
        default_banned_rights
    ),
} }

response! { enums::User {
    Empty => UserEmpty(x: id),
    User => User(x:
        is_self, contact, mutual_contact, deleted, bot, bot_chat_history, bot_nochats, verified,
        restricted, min, bot_inline_geo, support, scam, apply_min_photo, fake, bot_attach_menu,
        premium, attach_menu_enabled, bot_can_edit, close_friend, stories_hidden,
        stories_unavailable, contact_require_premium, bot_business, bot_has_main_app,
        bot_forum_view, bot_forum_can_manage_topics, bot_can_manage_bots, bot_guestchat, bot_guard,
        bot_forum_sidebar, id, access_hash, first_name, last_name, username, phone, photo, status,
        bot_info_version, restriction_reason, bot_inline_placeholder, lang_code, emoji_status,
        usernames, stories_max_id, color, profile_color, bot_active_users, bot_verification_icon,
        send_paid_messages_stars, linked_community_id
    ),
} }

response! { enums::StarGift {
    Gift => StarGift(x:
        limited, sold_out, birthday, require_premium, limited_per_user, peer_color_available,
        auction, id, sticker, stars, availability_remains, availability_total, availability_resale,
        convert_stars, first_sale_date, last_sale_date, upgrade_stars, resell_min_stars, title,
        released_by, per_user_total, per_user_remains, locked_until_date, auction_slug,
        gifts_per_round, auction_start_date, upgrade_variants, background
    ),
    Unique => StarGiftUnique(x:
        require_premium, resale_ton_only, theme_available, burned, crafted, id, gift_id, title,
        slug, num, owner_id, owner_name, owner_address, attributes, availability_issued,
        availability_total, gift_address, resell_amount, released_by, value_amount, value_currency,
        value_usd_amount, theme_peer, peer_color, host_id, offer_min_stars, craft_chance_permille
    ),
} }

response! { enums::help::PeerColorOption {
    Option => PeerColorOption(x:
        hidden, color_id, colors, dark_colors, channel_min_level, group_min_level
    ),
} }

response! { enums::PhotoSize {
    Empty => PhotoSizeEmpty(x: r#type),
    Size => PhotoSize(x: r#type, w, h, size),
    PhotoCachedSize => PhotoCachedSize(x: r#type, w, h, bytes),
    PhotoStrippedSize => PhotoStrippedSize(x: r#type, bytes),
    Progressive => PhotoSizeProgressive(x: r#type, w, h, sizes),
    PhotoPathSize => PhotoPathSize(x: r#type, bytes),
} }

response! { enums::VideoSize {
    Size => VideoSize(x: r#type, w, h, size, video_start_ts),
    EmojiMarkup => VideoSizeEmojiMarkup(x: emoji_id, background_colors),
    StickerMarkup => VideoSizeStickerMarkup(x: stickerset, sticker_id, background_colors),
} }

response! { enums::DocumentAttribute {
    ImageSize => DocumentAttributeImageSize(x: w, h),
    Animated => DocumentAttributeAnimated,
    Sticker => DocumentAttributeSticker(x: mask, alt, stickerset, mask_coords),
    Video => DocumentAttributeVideo(x:
        round_message, supports_streaming, nosound, duration, w, h, preload_prefix_size,
        video_start_ts, video_codec
    ),
    Audio => DocumentAttributeAudio(x: voice, duration, title, performer, waveform),
    Filename => DocumentAttributeFilename(x: file_name),
    HasStickers => DocumentAttributeHasStickers,
    CustomEmoji => DocumentAttributeCustomEmoji(x: free, text_color, alt, stickerset),
} }

response! { enums::Peer {
    User => PeerUser(x: user_id),
    Chat => PeerChat(x: chat_id),
    Channel => PeerChannel(x: channel_id),
} }

response! { enums::TextWithEntities {
    Entities => TextWithEntities(x: text, entities),
} }

response! { enums::ChatPhoto {
    Empty => ChatPhotoEmpty,
    Photo => ChatPhoto(x: has_video, photo_id, stripped_thumb, dc_id),
} }

response! { enums::InputChannel {
    Empty => InputChannelEmpty,
    Channel => InputChannel(x: channel_id, access_hash),
    FromMessage => InputChannelFromMessage(x: peer, msg_id, channel_id),
} }

response! { enums::ChatAdminRights {
    Rights => ChatAdminRights(x:
        change_info, post_messages, edit_messages, delete_messages, ban_users, invite_users,
        pin_messages, add_admins, anonymous, manage_call, other, manage_topics, post_stories,
        edit_stories, delete_stories, manage_direct_messages, manage_ranks, manage_linked_peers,
        manage_welcome_messages
    ),
} }

response! { enums::ChatBannedRights {
    Rights => ChatBannedRights(x:
        view_messages, send_messages, send_media, send_stickers, send_gifs, send_games, send_inline,
        embed_links, send_polls, change_info, invite_users, pin_messages, manage_topics,
        send_photos, send_videos, send_roundvideos, send_audios, send_voices, send_docs, send_plain,
        edit_rank, send_reactions, manage_linked_peers, until_date
    ),
} }

response! { enums::RestrictionReason {
    Reason => RestrictionReason(x: platform, reason, text),
} }

response! { enums::Username {
    Username => Username(x: editable, active, deletable, expired, username),
} }

response! { enums::RecentStory {
    Story => RecentStory(x: live, max_id),
} }

response! { enums::PeerColor {
    Color => PeerColor(x: color, background_emoji_id),
    Collectible => PeerColorCollectible(x:
        collectible_id, gift_emoji_id, background_emoji_id, accent_color, colors, dark_accent_color,
        dark_colors
    ),
    InputPeerColorCollectible => InputPeerColorCollectible(x: collectible_id),
} }

response! { enums::EmojiStatus {
    Empty => EmojiStatusEmpty,
    Status => EmojiStatus(x: document_id, until),
    Collectible => EmojiStatusCollectible(x:
        collectible_id, document_id, title, slug, pattern_document_id, center_color, edge_color,
        pattern_color, text_color, until
    ),
    InputEmojiStatusCollectible => InputEmojiStatusCollectible(x: collectible_id, until),
} }

response! { enums::UserProfilePhoto {
    Empty => UserProfilePhotoEmpty,
    Photo => UserProfilePhoto(x: has_video, personal, photo_id, stripped_thumb, dc_id),
} }

response! { enums::UserStatus {
    Empty => UserStatusEmpty,
    Online => UserStatusOnline(x: expires),
    Offline => UserStatusOffline(x: was_online),
    Recently => UserStatusRecently(x: by_me),
    LastWeek => UserStatusLastWeek(x: by_me),
    LastMonth => UserStatusLastMonth(x: by_me),
} }

response! { enums::StarGiftBackground {
    Background => StarGiftBackground(x: center_color, edge_color, text_color),
} }

response! { enums::StarGiftAttribute {
    Model => StarGiftAttributeModel(x: crafted, name, document, rarity),
    Pattern => StarGiftAttributePattern(x: name, document, rarity),
    Backdrop => StarGiftAttributeBackdrop(x:
        name, backdrop_id, center_color, edge_color, pattern_color, text_color, rarity
    ),
    OriginalDetails => StarGiftAttributeOriginalDetails(x: sender_id, recipient_id, date, message),
} }

response! { enums::StarsAmount {
    Amount => StarsAmount(x: amount, nanos),
    StarsTonAmount => StarsTonAmount(x: amount),
} }

response! { enums::help::PeerColorSet {
    Set => PeerColorSet(x: colors),
    PeerColorProfileSet => PeerColorProfileSet(x: palette_colors, bg_colors, story_colors),
} }

response! { enums::InputStickerSet {
    Empty => InputStickerSetEmpty,
    Id => InputStickerSetId(x: id, access_hash),
    ShortName => InputStickerSetShortName(x: short_name),
    AnimatedEmoji => InputStickerSetAnimatedEmoji,
    Dice => InputStickerSetDice(x: emoticon),
    AnimatedEmojiAnimations => InputStickerSetAnimatedEmojiAnimations,
    PremiumGifts => InputStickerSetPremiumGifts,
    EmojiGenericAnimations => InputStickerSetEmojiGenericAnimations,
    EmojiDefaultStatuses => InputStickerSetEmojiDefaultStatuses,
    EmojiDefaultTopicIcons => InputStickerSetEmojiDefaultTopicIcons,
    EmojiChannelDefaultStatuses => InputStickerSetEmojiChannelDefaultStatuses,
    TonGifts => InputStickerSetTonGifts,
} }

response! { enums::MaskCoords {
    Coords => MaskCoords(x: n, x, y, zoom),
} }

response! { enums::MessageEntity {
    Unknown => MessageEntityUnknown(x: offset, length),
    Mention => MessageEntityMention(x: offset, length),
    Hashtag => MessageEntityHashtag(x: offset, length),
    BotCommand => MessageEntityBotCommand(x: offset, length),
    Url => MessageEntityUrl(x: offset, length),
    Email => MessageEntityEmail(x: offset, length),
    Bold => MessageEntityBold(x: offset, length),
    Italic => MessageEntityItalic(x: offset, length),
    Code => MessageEntityCode(x: offset, length),
    Pre => MessageEntityPre(x: offset, length, language),
    TextUrl => MessageEntityTextUrl(x: offset, length, url),
    MentionName => MessageEntityMentionName(x: offset, length, user_id),
    InputMessageEntityMentionName => InputMessageEntityMentionName(x: offset, length, user_id),
    Phone => MessageEntityPhone(x: offset, length),
    Cashtag => MessageEntityCashtag(x: offset, length),
    Underline => MessageEntityUnderline(x: offset, length),
    Strike => MessageEntityStrike(x: offset, length),
    BankCard => MessageEntityBankCard(x: offset, length),
    Spoiler => MessageEntitySpoiler(x: offset, length),
    CustomEmoji => MessageEntityCustomEmoji(x: offset, length, document_id),
    Blockquote => MessageEntityBlockquote(x: collapsed, offset, length),
    FormattedDate => MessageEntityFormattedDate(x:
        relative, short_time, long_time, short_date, long_date, day_of_week, offset, length, date
    ),
    DiffInsert => MessageEntityDiffInsert(x: offset, length),
    DiffReplace => MessageEntityDiffReplace(x: offset, length, old_text),
    DiffDelete => MessageEntityDiffDelete(x: offset, length),
    TonAddress => MessageEntityTonAddress(x: offset, length),
} }

response! { enums::InputPeer {
    Empty => InputPeerEmpty,
    PeerSelf => InputPeerSelf,
    Chat => InputPeerChat(x: chat_id),
    User => InputPeerUser(x: user_id, access_hash),
    Channel => InputPeerChannel(x: channel_id, access_hash),
    UserFromMessage => InputPeerUserFromMessage(x: peer, msg_id, user_id),
    ChannelFromMessage => InputPeerChannelFromMessage(x: peer, msg_id, channel_id),
} }

response! { enums::StarGiftAttributeRarity {
    Rarity => StarGiftAttributeRarity(x: permille),
    Uncommon => StarGiftAttributeRarityUncommon,
    Rare => StarGiftAttributeRarityRare,
    Epic => StarGiftAttributeRarityEpic,
    Legendary => StarGiftAttributeRarityLegendary,
} }

response! { enums::InputUser {
    Empty => InputUserEmpty,
    UserSelf => InputUserSelf,
    User => InputUser(x: user_id, access_hash),
    FromMessage => InputUserFromMessage(x: peer, msg_id, user_id),
} }
