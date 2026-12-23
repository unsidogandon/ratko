#[path = "../sdk/ratko.rs"]
mod ratko;

const MANIFEST: &str = r#"{
    "name": "Hello",
    "watch_prefix":"Привет, Ratko!",
    "options": {"greeting":"Привет"},
    "commands": {
        "hello": "[имя] — поздороваться",
        "reverse": "[текст] — развернуть строку"
    }
}"#;

fn run(command: &str, args: &str, options: &std::collections::BTreeMap<&str, &str>) -> String {
    match command {
        "__watch" => "Привет! 👋".into(),
        "hello" => format!(
            "{}, {}!",
            options["greeting"],
            if args.is_empty() { "мир" } else { args }
        ),
        "reverse" => args.chars().rev().collect(),
        _ => String::new(),
    }
}
