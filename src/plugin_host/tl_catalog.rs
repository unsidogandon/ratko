//! TL bridge for data queries. Only identifiers from the bundled schema go
//! onto the wire; plugins cannot supply a constructor ID or an encoded RPC.
use super::HostState;
use grammers_client::tl::{self, Serializable};
use serde_json::Value;
use std::{collections::HashMap, sync::LazyLock};

type Result<T> = std::result::Result<T, String>;
const QUERIES:&str="
help.getAppUpdate help.getInviteText help.getSupportName help.getDeepLinkInfo help.getAppConfig
help.getCountriesList help.getPremiumPromo help.getPeerColors help.getTimezonesList
langpack.getLangPack langpack.getStrings langpack.getDifference langpack.getLanguages langpack.getLanguage
account.getWallPapers account.getWallPaper account.getMultiWallPapers account.getTheme account.getThemes
account.getChatThemes account.getDefaultEmojiStatuses account.getRecentEmojiStatuses account.getDefaultProfilePhotoEmojis
account.getDefaultGroupPhotoEmojis account.getDefaultBackgroundEmojis account.getChannelDefaultEmojiStatuses
account.getChannelRestrictedStatusEmojis account.getCollectibleEmojiStatuses account.getUniqueGiftChatThemes
account.getAutoDownloadSettings account.getContentSettings account.getAutoSaveSettings account.getReactionsNotifySettings
messages.getStickers messages.getAllStickers messages.getStickerSet messages.getFeaturedStickers
messages.getRecentStickers messages.getArchivedStickers messages.getMaskStickers messages.getAttachedStickers
messages.getFavedStickers messages.searchStickerSets messages.getEmojiKeywords messages.getEmojiKeywordsDifference
messages.getEmojiKeywordsLanguages messages.getOldFeaturedStickers messages.getAvailableReactions
messages.translateText messages.getEmojiStickers messages.getFeaturedEmojiStickers messages.getTopReactions
messages.getRecentReactions messages.getDefaultHistoryTTL messages.getEmojiGroups messages.getEmojiStatusGroups
messages.getEmojiProfilePhotoGroups messages.searchCustomEmoji messages.searchEmojiStickerSets
messages.getDefaultTagReactions messages.getMyStickers messages.getEmojiStickerGroups messages.getAvailableEffects
messages.searchStickers messages.getEmojiGameInfo messages.getPollResults messages.getOnlines
messages.getMessagesReactions messages.getFactCheck messages.getUnreadMentions messages.getUnreadReactions
messages.getScheduledHistory messages.getScheduledMessages messages.getSearchCounters messages.getSavedGifs
messages.getGameHighScores messages.getBotApp messages.getSuggestedDialogFilters messages.getQuickReplies
messages.getQuickReplyMessages messages.getPinnedSavedDialogs messages.getSavedReactionTags
messages.getPeerSettings messages.getMessageEditData messages.getOutboxReadDate messages.getPaidReactionPrivacy
channels.getChannels channels.getChannelRecommendations channels.getSendAs
photos.getUserPhotos users.getSavedMusic users.getSavedMusicByID
premium.getBoostsStatus stats.getBroadcastStats stats.getMegagroupStats stats.getMessageStats stats.getStoryStats
payments.getStarGifts payments.getStarGiftUpgradePreview payments.getResaleStarGifts
payments.getStarGiftCollections payments.getUniqueStarGiftValueInfo payments.getStarGiftAuctionState
payments.getStarGiftActiveAuctions payments.getStarGiftUpgradeAttributes payments.getCurrencyRates
payments.getPremiumGiftCodeOptions payments.getStarsTopupOptions payments.getStarsGiftOptions payments.getStarsGiveawayOptions
stories.getPinnedStories stories.getStoriesByID stories.getPeerStories stories.getAlbums stories.getAlbumStories
";

struct Def {
    id: u32,
    args: Vec<(&'static str, &'static str)>,
    result: &'static str,
}
struct Schema {
    calls: HashMap<String, Def>,
    objects: HashMap<(String, &'static str), Def>,
}
static SCHEMA: LazyLock<Schema> = LazyLock::new(|| {
    let mut schema = Schema {
        calls: HashMap::new(),
        objects: HashMap::new(),
    };
    let mut methods = false;
    for line in include_str!("../../sdk/api.tl").lines() {
        let line = line.split("//").next().unwrap().trim();
        if line == "---functions---" {
            methods = true;
            continue;
        }
        if line == "---types---" {
            methods = false;
            continue;
        }
        let Some((left, right)) = line.split_once(" = ") else {
            continue;
        };
        let mut tokens = left.split_ascii_whitespace();
        let Some((name, hex)) = tokens.next().and_then(|s| s.split_once('#')) else {
            continue;
        };
        if name == "vector" || methods && !QUERIES.split_whitespace().any(|s| s == name) {
            continue;
        }
        let result = right.trim_end_matches(';');
        let args = tokens.filter_map(|s| s.split_once(':')).collect();
        let def = Def {
            id: u32::from_str_radix(hex, 16).unwrap(),
            args,
            result,
        };
        if methods {
            schema.calls.insert(name.to_ascii_lowercase(), def);
        } else {
            schema.objects.insert(
                (
                    name.rsplit('.').next().unwrap().to_ascii_lowercase(),
                    result,
                ),
                def,
            );
        }
    }
    schema
});

pub(crate) fn count() -> usize {
    SCHEMA.calls.len()
}
pub(crate) async fn check(client: &grammers_client::Client) -> Result<usize> {
    let host = HostState::empty(wasmi::StoreLimitsBuilder::new().build());
    let (q, ty) = encode(
        &host,
        "help.GetCountriesListRequest",
        &serde_json::json!({"lang_code":"ru","hash":0}),
    )?;
    let response = client.invoke(&q).await.map_err(|e| e.to_string())?;
    let result = super::tl_decode::decode(&response.0, ty)?;
    result["countries"]
        .as_array()
        .filter(|v| !v.is_empty())
        .map(Vec::len)
        .ok_or_else(|| "Ответ не содержит countries".into())
}
struct Query(Vec<u8>);
struct Response(Vec<u8>);
impl tl::RemoteCall for Query {
    type Return = Response;
}
impl Serializable for Query {
    fn serialize(&self, sink: &mut impl FnMut(&[u8])) {
        sink(&self.0)
    }
}
impl tl::Deserializable for Response {
    fn deserialize(buf: &mut tl::Cursor<'_>) -> tl::deserialize::Result<Self> {
        let mut bytes = vec![];
        buf.read_to_end(&mut bytes)?;
        Ok(Self(bytes))
    }
}

struct Writer<'a> {
    host: &'a HostState,
    bytes: Vec<u8>,
}
impl Writer<'_> {
    fn put(&mut self, v: impl Serializable) {
        v.serialize(&mut |b| self.bytes.extend_from_slice(b))
    }
    fn object(&mut self, def: &Def, data: &Value, depth: u8) -> Result<()> {
        if depth > 16 || !data.is_object() {
            return Err("Invalid nested TL object".into());
        }
        self.put(def.id);
        let mut flags = HashMap::<&str, u32>::new();
        let mut groups = HashMap::new();
        for &(name, ty) in &def.args {
            if let Some((flag, inner)) = ty.split_once('?') {
                let (key, n) = flag.split_once('.').ok_or("Invalid TL flag")?;
                let present = if inner == "true" {
                    if data[name].is_null() {
                        false
                    } else {
                        data[name]
                            .as_bool()
                            .ok_or_else(|| format!("{name}: expected bool"))?
                    }
                } else {
                    !data[name].is_null()
                };
                if groups
                    .insert(flag, present)
                    .is_some_and(|prev| prev != present)
                {
                    return Err(format!("Incomplete TL field group: {name}"));
                }
                if present {
                    *flags.entry(key).or_default() |=
                        1u32 << n.parse::<u32>().map_err(|_| "Invalid flag")?
                }
            }
        }
        for &(name, ty) in &def.args {
            if ty == "#" {
                self.put(flags.get(name).copied().unwrap_or_default());
                continue;
            }
            let ty = if let Some((flag, inner)) = ty.split_once('?') {
                if !groups[flag] || inner == "true" {
                    continue;
                }
                inner
            } else {
                ty
            };
            let v = &data[match name {
                "self" => "is_self",
                "from" => "from_",
                s => s,
            }];
            if name == "limit" && !v.as_i64().is_some_and(|n| (0..=100).contains(&n)) {
                return Err("limit: 0..100".into());
            }
            self.value(ty, v, depth + 1)
                .map_err(|e| format!("{name}: {e}"))?;
        }
        Ok(())
    }
    fn value(&mut self, ty: &str, v: &Value, depth: u8) -> Result<()> {
        if depth > 16 || self.bytes.len() > 256 * 1024 {
            return Err("TL request limit".into());
        }
        if let Some(inner) = ty.strip_prefix("Vector<").and_then(|s| s.strip_suffix('>')) {
            let list = v.as_array().ok_or("Expected list")?;
            if list.len() > 100 {
                return Err("At most 100 items".into());
            }
            self.put(0x1cb5c415u32);
            self.put(list.len() as i32);
            for item in list {
                self.value(inner, item, depth + 1)?
            }
            return Ok(());
        }
        match ty {
            "int" => self.put(
                v.as_i64()
                    .and_then(|n| i32::try_from(n).ok())
                    .ok_or("Expected int")?,
            ),
            "long" => self.put(v.as_i64().ok_or("Expected long")?),
            "double" => self.put(v.as_f64().ok_or("Expected double")?),
            "Bool" => self.put(v.as_bool().ok_or("Expected bool")?),
            "string" => self.put(
                v.as_str()
                    .filter(|s| s.len() <= 65536)
                    .ok_or("Expected string")?
                    .to_owned(),
            ),
            "InputPeer" | "InputChannel" | "InputUser" => {
                let id = v
                    .get("id")
                    .or_else(|| v.get("user_id"))
                    .or_else(|| v.get("channel_id"))
                    .unwrap_or(v);
                let me = matches!(id.as_str(), Some("me" | "self"))
                    || id.as_i64() == Some(self.host.me_id) && self.host.me_id != 0;
                let p = if me {
                    tl::enums::InputPeer::PeerSelf
                } else {
                    let peer = self.host.peer.ok_or("No current peer")?;
                    if id.as_str() != Some("current")
                        && !id.as_i64().is_some_and(|n| {
                            Some(n) == peer.id.bare_id() || Some(n) == peer.id.bot_api_dialog_id()
                        })
                    {
                        return Err("Expected current peer or self".into());
                    }
                    peer.into()
                };
                use tl::enums::InputPeer;
                match (ty, p) {
                    ("InputPeer", peer) => self.put(peer),
                    ("InputUser", InputPeer::PeerSelf) => self.put(tl::enums::InputUser::UserSelf),
                    ("InputUser", InputPeer::User(u)) => {
                        self.put(tl::enums::InputUser::User(tl::types::InputUser {
                            user_id: u.user_id,
                            access_hash: u.access_hash,
                        }))
                    }
                    ("InputChannel", InputPeer::Channel(c)) => {
                        self.put(tl::enums::InputChannel::Channel(tl::types::InputChannel {
                            channel_id: c.channel_id,
                            access_hash: c.access_hash,
                        }))
                    }
                    _ => return Err(format!("Expected {ty}")),
                }
            }
            _ => {
                let tag = v["_type"]
                    .as_str()
                    .ok_or_else(|| format!("Expected {ty}"))?;
                let def = SCHEMA
                    .objects
                    .get(&(tag.to_ascii_lowercase(), ty))
                    .ok_or_else(|| format!("Invalid {ty} constructor"))?;
                self.object(def, v, depth)?;
            }
        }
        Ok(())
    }
}

fn encode(host: &HostState, method: &str, params: &Value) -> Result<(Query, &'static str)> {
    let name = method
        .strip_suffix("Request")
        .unwrap_or(method)
        .to_ascii_lowercase();
    let def = SCHEMA
        .calls
        .get(&name)
        .ok_or_else(|| format!("Telegram API: вызов `{method}` недоступен в WASM"))?;
    let mut w = Writer {
        host,
        bytes: Vec::new(),
    };
    w.object(def, params, 0)?;
    Ok((Query(w.bytes), def.result))
}

pub(super) fn invoke(host: &HostState, method: &str, params: &Value) -> Result<Value> {
    let (q, ty) = encode(host, method, params)?;
    let (handle, client, _) = host.require_tg()?;
    let response = handle
        .block_on(client.invoke(&q))
        .map_err(|e| e.to_string())?;
    super::tl_decode::decode(&response.0, ty)
}

#[test]
fn schema_wire_matches_grammers() {
    use serde_json::json;
    let host = HostState::empty(wasmi::StoreLimitsBuilder::new().build());
    let q = encode(
        &host,
        "messages.GetStickerSetRequest",
        &json!({"stickerset":{"_type":"InputStickerSetShortName","short_name":"demo"},"hash":42}),
    )
    .unwrap();
    let typed = tl::functions::messages::GetStickerSet {
        stickerset: tl::enums::InputStickerSet::ShortName(tl::types::InputStickerSetShortName {
            short_name: "demo".into(),
        }),
        hash: 42,
    };
    assert_eq!(q.0.0, typed.to_bytes());
    let q = encode(
        &host,
        "messages.SearchStickerSetsRequest",
        &json!({"q":"тест","hash":0,"exclude_featured":true}),
    )
    .unwrap();
    assert_eq!(
        q.0.0,
        tl::functions::messages::SearchStickerSets {
            q: "тест".into(),
            hash: 0,
            exclude_featured: true
        }
        .to_bytes()
    );
    assert!(
        encode(
            &host,
            "messages.GetStickerSetRequest",
            &json!({"stickerset":{"_type":"InputUserSelf"},"hash":0})
        )
        .is_err()
    );
    assert!(encode(&host, "account.GetAuthorizationsRequest", &json!({})).is_err());
}
