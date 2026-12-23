use rustpython_parser::{Mode, Tok, lexer};
use std::collections::BTreeSet;

pub(super) fn packages(src: &str) -> BTreeSet<String> {
    let mut result = BTreeSet::new();
    let mut strings = Vec::new();
    let mut subprocess = false;
    let mut tool = false;
    let mut importing = false;
    for (tok, span) in lexer::lex(src, Mode::Module).flatten() {
        match tok {
            Tok::Import | Tok::From => importing = true,
            Tok::Newline | Tok::Semi => importing = false,
            Tok::Name { name } if importing => {
                if matches!(name.as_str(), "imageio_ffmpeg" | "ffmpeg" | "ffprobe") {
                    result.insert("ffmpeg".into());
                }
                if name.as_str() == "pytesseract" {
                    result.insert("tesseract-ocr".into());
                }
                subprocess |= matches!(name.as_str(), "subprocess" | "asyncio" | "shutil");
            }
            Tok::String { value, .. } => {
                strings.push(span);
                tool |= matches!(value.as_str(), "ffmpeg" | "ffprobe");
            }
            _ => (),
        }
    }
    if subprocess && tool {
        result.insert("ffmpeg".into());
    }
    let mut start = 0;
    for line in src.split_inclusive('\n') {
        let offset = start;
        start += line.len();
        let Some((key, values)) = line
            .trim_start()
            .strip_prefix('#')
            .and_then(|s| s.split_once(':'))
        else {
            continue;
        };
        let idx = strings.partition_point(|span| span.end().to_usize() <= offset);
        if strings
            .get(idx)
            .is_some_and(|span| span.start().to_usize() <= offset)
        {
            continue;
        }
        let key = key.trim().to_ascii_lowercase();
        let values = values.trim().strip_prefix("requires:").unwrap_or(values);
        for word in values
            .split('#')
            .next()
            .unwrap_or("")
            .split(|c: char| c.is_whitespace() || c == ',')
        {
            let pkg = word
                .split(['=', '<', '>', '~', '['])
                .next()
                .unwrap_or("")
                .to_ascii_lowercase()
                .replace('_', "-");
            match key.as_str() {
                "packages" if !pkg.is_empty() => {
                    result.insert(pkg);
                }
                "scope" | "requires"
                    if matches!(
                        pkg.as_str(),
                        "ffmpeg"
                            | "ffprobe"
                            | "ffmpeg-python"
                            | "python-ffmpeg"
                            | "imageio-ffmpeg"
                            | "pydub"
                    ) =>
                {
                    result.insert("ffmpeg".into());
                }
                "requires" if pkg == "pytesseract" => {
                    result.insert("tesseract-ocr".into());
                }
                "requires" if pkg == "pdf2image" => {
                    result.insert("poppler-utils".into());
                }
                "requires" if pkg == "wand" => {
                    result.insert("imagemagick".into());
                }
                "requires" if pkg == "pymediainfo" => {
                    result.insert("mediainfo".into());
                }
                _ => (),
            }
        }
    }
    result
}

#[test]
fn metadata_and_imports() {
    let src = "'''doc\n# packages: bad\n'''\n# requires: requests ffmpeg-python>=1\n# scope: ffmpeg\n# packages: sox\nimport imageio_ffmpeg as ff\n";
    assert_eq!(
        packages(src),
        BTreeSet::from(["ffmpeg".into(), "sox".into()])
    );
    assert!(packages("import subprocess as sp\nsp.run(['ffmpeg','-version'])").contains("ffmpeg"));
}
