use crate::rich::escape;
use grammers_client::tl::enums::{
    PageBlock as B, PageListItem as L, PageListOrderedItem as O, PageTableCell, PageTableRow,
    RichText as T,
};

fn wrap(tag: &str, t: &T) -> String {
    format!("<{tag}>{}</{tag}>", inline(t))
}
fn inline(t: &T) -> String {
    match t {
        T::TextEmpty | T::TextImage(_) => String::new(),
        T::TextPlain(x) => escape(&x.text),
        T::TextConcat(x) => x.texts.iter().map(inline).collect(),
        T::TextBold(x) => wrap("b", &x.text),
        T::TextItalic(x) => wrap("i", &x.text),
        T::TextUnderline(x) => wrap("u", &x.text),
        T::TextStrike(x) => wrap("s", &x.text),
        T::TextFixed(x) => wrap("code", &x.text),
        T::TextSpoiler(x) => wrap("tg-spoiler", &x.text),
        T::TextSubscript(x) => wrap("sub", &x.text),
        T::TextSuperscript(x) => wrap("sup", &x.text),
        T::TextMarked(x) => wrap("mark", &x.text),
        T::TextUrl(x) if x.url.starts_with("https://") || x.url.starts_with("http://") => format!(
            "<a href=\"{}\">{}</a>",
            escape(&x.url).replace('"', "&quot;"),
            inline(&x.text)
        ),
        T::TextCustomEmoji(x) => format!(
            "<tg-emoji emoji-id={}>{}</tg-emoji>",
            x.document_id,
            escape(&x.alt)
        ),
        T::TextMath(x) => escape(&x.source),
        T::TextUrl(x) => inline(&x.text),
        T::TextEmail(x) => inline(&x.text),
        T::TextPhone(x) => inline(&x.text),
        T::TextAnchor(x) => inline(&x.text),
        T::TextMention(x) => inline(&x.text),
        T::TextHashtag(x) => inline(&x.text),
        T::TextBotCommand(x) => inline(&x.text),
        T::TextCashtag(x) => inline(&x.text),
        T::TextAutoUrl(x) => inline(&x.text),
        T::TextAutoEmail(x) => inline(&x.text),
        T::TextAutoPhone(x) => inline(&x.text),
        T::TextBankCard(x) => inline(&x.text),
        T::TextMentionName(x) => inline(&x.text),
        T::TextDate(x) => inline(&x.text),
        T::TextDiff(x) => inline(&x.text),
        T::TextButton(x) => inline(&x.text),
        T::TextTonAddress(x) => inline(&x.text),
    }
}
fn caption(
    grammers_client::tl::enums::PageCaption::Caption(c): &grammers_client::tl::enums::PageCaption,
) -> String {
    [&c.text, &c.credit]
        .into_iter()
        .map(inline)
        .filter(|v| !v.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}
fn block(b: &B) -> String {
    match b {
        B::Title(x) => wrap("h1", &x.text),
        B::Subtitle(x) => wrap("h2", &x.text),
        B::Header(x) => wrap("h2", &x.text),
        B::Subheader(x) => wrap("h3", &x.text),
        B::Heading1(x) => wrap("h1", &x.text),
        B::Heading2(x) => wrap("h2", &x.text),
        B::Heading3(x) => wrap("h3", &x.text),
        B::Heading4(x) => wrap("h4", &x.text),
        B::Heading5(x) => wrap("h5", &x.text),
        B::Heading6(x) => wrap("h6", &x.text),
        B::Paragraph(x) => wrap("p", &x.text),
        B::Preformatted(x) => wrap("pre", &x.text),
        B::Footer(x) => wrap("p", &x.text),
        B::Kicker(x) => wrap("p", &x.text),
        B::Divider => "<hr>".into(),
        B::Blockquote(x) => wrap("blockquote", &x.text),
        B::Pullquote(x) => wrap("blockquote", &x.text),
        B::Math(x) => escape(&x.source),
        B::Cover(x) => block(&x.cover),
        B::Photo(x) => caption(&x.caption),
        B::Video(x) => caption(&x.caption),
        B::Audio(x) => caption(&x.caption),
        B::Collage(x) => format!("{}\n{}", render(&x.items), caption(&x.caption)),
        B::Slideshow(x) => format!("{}\n{}", render(&x.items), caption(&x.caption)),
        B::Details(x) => format!(
            "<details{}><summary>{}</summary>{}</details>",
            if x.open { " open" } else { "" },
            inline(&x.title),
            render(&x.blocks)
        ),
        B::List(x) => {
            let items = x
                .items
                .iter()
                .map(|v| match v {
                    L::Text(t) => wrap("li", &t.text),
                    L::Blocks(t) => format!("<li>{}</li>", render(&t.blocks)),
                })
                .collect::<String>();
            format!("<ul>{items}</ul>")
        }
        B::OrderedList(x) => {
            let items = x
                .items
                .iter()
                .map(|v| match v {
                    O::Text(t) => wrap("li", &t.text),
                    O::Blocks(t) => format!("<li>{}</li>", render(&t.blocks)),
                })
                .collect::<String>();
            format!("<ol>{items}</ol>")
        }
        B::Table(x) => {
            let mut out = inline(&x.title);
            out.push_str("<table>");
            for PageTableRow::Row(row) in &x.rows {
                out.push_str("<tr>");
                for PageTableCell::Cell(c) in &row.cells {
                    let tag = if c.header { "th" } else { "td" };
                    let text = c.text.as_ref().map(inline).unwrap_or_default();
                    out.push_str(&format!("<{tag}>{text}</{tag}>"));
                }
                out.push_str("</tr>");
            }
            out.push_str("</table>");
            out
        }
        _ => String::new(),
    }
}
pub(super) fn render(blocks: &[B]) -> String {
    blocks
        .iter()
        .map(block)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn plain(html: &str) -> String {
    let separated = html
        .replace("</summary>", "</summary>\n")
        .replace("</li>", "</li>\n")
        .replace("</tr>", "</tr>\n")
        .replace("</td>", "</td>\t")
        .replace("</th>", "</th>\t");
    crate::rich::plain(&separated)
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
}
#[test]
fn nested_translation_escapes_markup() {
    use grammers_client::tl::types::*;
    let doc = PageBlockDetails {
        open: false,
        title: TextPlain {
            text: "A & B".into(),
        }
        .into(),
        blocks: vec![
            PageBlockParagraph {
                text: TextBold {
                    text: TextPlain {
                        text: "<test>".into(),
                    }
                    .into(),
                }
                .into(),
            }
            .into(),
        ],
    };
    let html = render(&[doc.into()]);
    assert_eq!(plain(&html), "A & B\n<test>");
    assert_eq!(
        html,
        "<details><summary>A &amp; B</summary><p><b>&lt;test&gt;</b></p></details>"
    );
}
