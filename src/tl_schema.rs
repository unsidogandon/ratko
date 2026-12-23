#![cfg(not(target_family = "wasm"))]

use std::{collections::HashMap, sync::LazyLock};

type Entries = HashMap<String, (Vec<&'static str>, usize)>;

struct Registry {
    methods: Entries,
    constructors: Entries,
}

static REGISTRY: LazyLock<Registry> = LazyLock::new(|| {
    let mut methods = Entries::new();
    let mut constructors = Entries::new();
    let mut entries = &mut constructors;
    for line in include_str!("../sdk/api.tl").lines() {
        let line = line.split("//").next().unwrap().trim();
        match line {
            "" => continue,
            "---functions---" => {
                entries = &mut methods;
                continue;
            }
            "---types---" => {
                entries = &mut constructors;
                continue;
            }
            _ => {}
        }
        let (declaration, _) = line.split_once('=').expect("TL result type");
        let mut tokens = declaration.split_ascii_whitespace();
        let (name, _) = tokens.next().unwrap().split_once('#').expect("TL id");
        // Vector is a built-in collection, not a Telethon class.
        if name == "vector" {
            continue;
        }
        let mut args = Vec::new();
        let mut optional = Vec::new();
        for token in tokens {
            if token.starts_with('{') {
                continue;
            }
            let (arg, ty) = token.split_once(':').expect("TL parameter");
            if ty == "#" {
                continue;
            }
            let arg = match arg {
                "self" => "is_self",
                "from" => "from_",
                other => other,
            };
            // Telethon can generate random_id even without a TL flag.
            if ty.contains('?') || arg == "random_id" {
                optional.push(arg);
            } else {
                args.push(arg);
            }
        }
        let required = args.len();
        args.extend(optional);
        let previous = entries.insert(name.to_ascii_lowercase(), (args, required));
        assert!(previous.is_none(), "duplicate TL name: {name}");
    }
    Registry {
        methods,
        constructors,
    }
});

/// Parameter names in Telethon order and the length of the required prefix.
pub fn signature(method: &str) -> Option<(&'static [&'static str], usize)> {
    let entry = if let Some(name) = method.strip_prefix("types.") {
        REGISTRY.constructors.get(&name.to_ascii_lowercase())
    } else {
        let name = method.strip_prefix("functions.").unwrap_or(method);
        let methods = &REGISTRY.methods;
        name.strip_suffix("Request")
            .and_then(|base| methods.get(&base.to_ascii_lowercase()))
            .or_else(|| methods.get(&name.to_ascii_lowercase()))
    }?;
    Some((&entry.0, entry.1))
}

/// Number of methods and constructors, respectively.
pub fn counts() -> (usize, usize) {
    (REGISTRY.methods.len(), REGISTRY.constructors.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_schema() {
        assert_eq!(counts(), (867, 1738));
        let (args, required) = signature("messages.GetHistoryRequest").unwrap();
        assert_eq!(
            args,
            [
                "peer",
                "offset_id",
                "offset_date",
                "add_offset",
                "limit",
                "max_id",
                "min_id",
                "hash"
            ]
        );
        assert_eq!(required, 8);
        assert_eq!(
            signature("InvokeAfterMsgRequest"),
            Some((&["msg_id", "query"][..], 2))
        );
        assert_eq!(signature("types.InputPeerSelf"), Some((&[][..], 0)));
        assert_eq!(
            signature("types.InputPeerChannel"),
            Some((&["channel_id", "access_hash"][..], 2))
        );
        assert_eq!(
            signature("types.messages.Messages"),
            Some((&["messages", "topics", "chats", "users"][..], 4))
        );
        assert_eq!(signature("types.messages.GetHistoryRequest"), None);
    }

    #[test]
    fn telethon_order() {
        let (args, required) = signature("messages.SendMessageRequest").unwrap();
        assert_eq!(&args[..required], ["peer", "message"]);
        assert_eq!(&args[required..4], ["no_webpage", "silent"]);
        assert!(
            args.windows(3)
                .any(|w| w == ["reply_to", "random_id", "reply_markup"])
        );
        let (args, required) = signature("types.User").unwrap();
        assert_eq!(required, 1);
        assert_eq!(&args[..2], ["id", "is_self"]);
        assert!(!args.contains(&"flags2"));
    }

    #[test]
    fn aliases_and_request_suffix() {
        assert_eq!(
            signature("functions.messages.GetEmojiUrlRequest"),
            Some((&["lang_code"][..], 1))
        );
        assert_eq!(
            signature("types.UpdateMessageId"),
            Some((&["id", "random_id"][..], 1))
        );
        let path = "messages.HideChatJoinRequest";
        assert!(signature(path).is_some());
        assert_eq!(
            signature(path),
            signature("messages.HideChatJoinRequestRequest")
        );
    }
}
