use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use html::{
    Body, Cids, MessageFragment, MessageInput, Options, Reason, Theme, ThreadDoc, ThreadInput,
    load_cids, normalize_cid,
};

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../spike-html/fixtures")
}

fn fixtures() -> Vec<(String, String)> {
    let mut v: Vec<_> = std::fs::read_dir(fixtures_dir())
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "html"))
        .map(|e| {
            (
                e.path().file_stem().unwrap().to_string_lossy().into_owned(),
                std::fs::read_to_string(e.path()).unwrap(),
            )
        })
        .collect();
    v.sort();
    v
}

fn msg(id: &str, from: &str, html: Option<&str>, text: Option<&str>) -> MessageInput {
    MessageInput {
        id: id.into(),
        from: from.into(),
        to: "me@example.com".into(),
        date_ms: 1_797_000_000_000,
        snippet: format!("snippet {id}"),
        body: match (html, text) {
            (None, None) => Body::Pending,
            _ => Body::Ready {
                html: html.map(Into::into),
                text: text.map(Into::into),
            },
        },
        ..Default::default()
    }
}

fn thread(messages: Vec<MessageInput>) -> ThreadInput {
    ThreadInput {
        subject: "Subject".into(),
        messages,
    }
}

fn build(messages: Vec<MessageInput>) -> ThreadDoc {
    ThreadDoc::build(&thread(messages), &Options::default())
}

/// Base64 payloads are elided so snapshots stay readable.
fn normalize(html: &str) -> String {
    let mut out = String::new();
    let mut rest = html;
    while let Some(i) = rest.find("base64,") {
        out.push_str(&rest[..i + 7]);
        let tail = &rest[i + 7..];
        let end = tail
            .find(|c: char| !(c.is_ascii_alphanumeric() || "+/=".contains(c)))
            .unwrap_or(tail.len());
        out.push_str(&format!("[{} bytes]", end));
        rest = &tail[end..];
    }
    out.push_str(rest);
    out.replace("<", "\n<")
}

fn snapshot(name: &str, actual: &str) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/snapshots")
        .join(format!("{name}.html"));
    if std::env::var_os("UPDATE_SNAPSHOTS").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, actual).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("missing snapshot {name}; run with UPDATE_SNAPSHOTS=1"));
    assert!(
        expected == actual,
        "snapshot {name} differs (UPDATE_SNAPSHOTS=1 to accept)"
    );
}

fn fixture_doc(html: &str, cids: &Cids) -> ThreadDoc {
    let mut m = msg("m1", "Sender <s@example.com>", Some(html), None);
    m.cids = cids.clone();
    build(vec![m])
}

#[test]
fn fixture_snapshots() {
    let cids = load_cids(&fixtures_dir());
    for (name, html) in fixtures() {
        let d = fixture_doc(&html, &cids);
        snapshot(&format!("fixture-{name}"), &normalize(&d.html));
    }
}

fn multi() -> ThreadDoc {
    let mut a = msg(
        "a",
        "Alex <alex@example.com>",
        Some("<p>First <a href=\"https://example.com/x\">link</a></p>"),
        None,
    );
    a.attachment_names = vec!["report.pdf".into()];
    let b = msg(
        "b",
        "\"Doe, Jo\" <jo@example.com>",
        None,
        Some("Reply\n> quoted\n> more\nsee https://example.org/y."),
    );
    let mut c = msg("c", "Alex <alex@example.com>", None, None);
    c.unread = true;
    let d = msg("d", "Sam <sam@example.com>", Some("<p>Last</p>"), None);
    build(vec![a, b, c, d])
}

#[test]
fn multi_message_snapshot_and_open_state() {
    let d = multi();
    snapshot("thread-multi", &normalize(&d.html));
    let opens: Vec<bool> = d
        .messages
        .iter()
        .map(|m| {
            let i = d.html.find(&format!("id=\"{}\"", m.element_id)).unwrap();
            let tag_end = d.html[i..].find('>').unwrap();
            d.html[i..i + tag_end].contains(" open")
        })
        .collect();
    assert_eq!(
        opens,
        [false, false, true, true],
        "open for unread and last only"
    );
    assert_eq!(d.messages[1].message_id, "b");
    assert_eq!(d.messages[1].element_id, "rm-msg-1");
    assert!(d.html.contains("report.pdf") && d.html.contains("Doe, Jo"));
    assert!(d.html.contains("Loading message"));
    assert!(d.html.contains("2026-12-11 14:40 UTC"));
}

fn light_dom(html: &str) -> String {
    let mut out = String::new();
    let mut rest = html;
    while let Some(i) = rest.find("<template") {
        out.push_str(&rest[..i]);
        let end = rest[i..].find("</template>").unwrap();
        rest = &rest[i + end + 11..];
    }
    out.push_str(rest);
    out
}

#[test]
fn email_css_stays_in_shadow_root() {
    let d = build(vec![
        msg(
            "a",
            "a@example.com",
            Some("<style>* { color: red }</style><p>x</p>"),
            None,
        ),
        msg(
            "b",
            "b@example.com",
            Some("<style>summary{visibility:collapse}</style><p>y</p>"),
            None,
        ),
    ]);
    let light = light_dom(&d.html);
    assert!(
        !light.contains("color: red") && !light.contains("visibility:collapse"),
        "{light}"
    );
    assert_eq!(
        d.html.matches("<template shadowrootmode=\"open\">").count(),
        2
    );
    let t0 = d.html.find("<template").unwrap();
    let red = d.html.find("color: red").unwrap();
    assert!(red > t0 && red < d.html[t0..].find("</template>").unwrap() + t0);
    assert!(!d.html.contains("<script"));
}

#[test]
fn shadow_body_is_light_unless_email_supports_dark() {
    let opts = Options {
        theme: Theme::Dark,
        ..Default::default()
    };
    let plain = ThreadDoc::build(
        &thread(vec![msg("a", "a@x.example", Some("<p>x</p>"), None)]),
        &opts,
    );
    let aware = ThreadDoc::build(
        &thread(vec![msg(
            "a",
            "a@x.example",
            Some("<style>@media (prefers-color-scheme: dark){p{color:#fff}}</style><p>x</p>"),
            None,
        )]),
        &opts,
    );
    assert!(plain.html.contains("data-theme=\"dark\""));
    assert!(plain.html.contains("<div class=\"rm-email rm-html\">"));
    assert!(
        aware
            .html
            .contains("<div class=\"rm-email rm-html rm-adaptive\">")
    );
}

#[test]
fn link_table_and_every_reason() {
    let body = r#"
<a href="https://ok.example/a">fine</a>
<a href="https://paypal.com@evil.example/">user</a>
<a href="https://xn--pple-43d.com/">mixed</a>
<a href="https://münchen.example/">idn</a>
<a href="https://tracker.example/r?1">www.bank.example/login</a>
<a href="mailto:a@b.example">a@b.example</a>
<a href="javascript:alert(1)">js</a><a href="/rel">rel</a><a href="data:text/html,x">d</a>"#;
    let second = msg(
        "b",
        "b@x.example",
        None,
        Some("go https://plain.example/z now"),
    );
    let d = build(vec![msg("a", "a@x.example", Some(body), None), second]);
    let l = &d.links;
    assert_eq!(l.len(), 7, "one table for the whole document: {l:?}");
    assert_eq!(l[0].token, "rm-link:0");
    assert_eq!(
        (l[0].host.as_str(), &l[0].suspicious),
        ("ok.example", &None)
    );
    assert_eq!(l[1].suspicious, Some(Reason::UserInfo));
    assert_eq!(l[1].host, "evil.example");
    assert_eq!(l[2].suspicious, Some(Reason::MixedScript));
    assert_eq!(l[3].suspicious, Some(Reason::Punycode));
    assert_eq!(
        l[4].suspicious,
        Some(Reason::TextMismatch {
            shown: "www.bank.example".into()
        })
    );
    assert_eq!((l[5].host.as_str(), &l[5].suspicious), ("b.example", &None));
    assert_eq!(l[6].url, "https://plain.example/z");
    assert!(d.html.contains("href=\"rm-link:6\""));
    for bad in ["javascript", "href=\"/rel\"", "data:text/html"] {
        assert!(!d.html.contains(bad), "{bad}");
    }
}

fn png() -> Vec<u8> {
    b"\x89PNG\r\n\x1a\nxxxx".to_vec()
}

#[test]
fn cid_resolves_per_message() {
    let mut a = msg("a", "a@x.example", Some("<img src=\"cid:LOGO\">"), None);
    a.cids = Arc::new(HashMap::from([(normalize_cid("<Logo>"), png())]));
    let b = msg("b", "b@x.example", Some("<img src=\"cid:logo\">"), None);
    let d = build(vec![a, b]);
    assert_eq!(d.html.matches("data:image/png;base64,").count(), 1);
    let first = d.html.find("data:image/png").unwrap();
    assert!(
        first < d.html.find("id=\"rm-msg-1\"").unwrap(),
        "only message a has the image"
    );
}

#[test]
fn plain_text_quotes_collapse_and_escape() {
    let d = build(vec![msg(
        "a",
        "a@x.example",
        None,
        Some("<b>hi</b>\n> old 1\n> old 2\n\nbye"),
    )]);
    assert_eq!(d.html.matches("<details class=\"rm-quote\"").count(), 1);
    assert!(d.html.contains("&lt;b&gt;hi&lt;/b&gt;") && !d.html.contains("<b>hi"));
    assert!(d.html.contains("old 1\n&gt; old 2") || d.html.contains("&gt; old 1\n&gt; old 2"));
}

/// Attribute values and style text of the whole document, except the CSP meta.
fn attribute_values(html: &str) -> Vec<(String, String, String)> {
    let mut out = vec![];
    let mut rest = html;
    while let Some(i) = rest.find('<') {
        let tail = &rest[i + 1..];
        let Some(end) = tail.find('>') else { break };
        let tag = &tail[..end];
        let name = tag
            .split(|c: char| c.is_whitespace() || c == '/')
            .next()
            .unwrap_or("")
            .to_string();
        if name == "style" {
            let body_end = tail[end..].find("</style").map_or(tail.len(), |e| end + e);
            out.push((
                name.clone(),
                "<text>".into(),
                tail[end + 1..body_end].to_string(),
            ));
        }
        if name != "meta" {
            let mut t = tag;
            while let Some(eq) = t.find("=\"") {
                let attr = t[..eq].rsplit(' ').next().unwrap_or("").to_string();
                let v = &t[eq + 2..];
                let Some(q) = v.find('"') else { break };
                out.push((name.clone(), attr, v[..q].to_string()));
                t = &v[q + 1..];
            }
        }
        rest = &tail[end..];
    }
    out
}

fn assert_no_external(d: &ThreadDoc) {
    for (el, attr, v) in attribute_values(&d.html) {
        let lv = v.to_ascii_lowercase();
        let inline_img = el == "img"
            && attr == "src"
            && ["png", "jpeg", "gif", "webp"]
                .iter()
                .any(|t| lv.starts_with(&format!("data:image/{t};base64,")));
        if inline_img || (el == "a" && attr == "href" && lv.starts_with("rm-link:")) {
            continue;
        }
        for bad in ["http", "//", "data:", "ftp:", "ws:"] {
            assert!(!lv.contains(bad), "<{el} {attr}> contains {bad}: {v}");
        }
    }
    assert!(!d.html.contains("<script"));
}

#[test]
fn no_external_url_survives_in_any_fixture() {
    let cids = load_cids(&fixtures_dir());
    for (name, html) in fixtures() {
        let d = fixture_doc(&html, &cids);
        assert_no_external(&d);
        assert!(
            d.html.contains("base-uri 'none'; form-action 'none'"),
            "{name}"
        );
    }
    assert_no_external(&multi());
}

#[test]
fn remote_images_and_css_urls_are_scrubbed() {
    let d = build(vec![msg(
        "a",
        "a@x.example",
        Some(
            r#"<style>@import url(https://e.invalid/a.css);p{background:u\72l(//e.invalid/b.png)}</style><img src="https://e.invalid/i.png"><img src="//e.invalid/j.png"><p style="background:url('http://e.invalid/k.png')">t</p>"#,
        ),
        None,
    )]);
    assert_no_external(&d);
    assert_eq!(d.html.matches("e.invalid").count(), 0, "{}", d.html);
}

#[test]
fn remote_image_mode_defers_sources_in_documents_and_fragments() {
    let m = msg(
        "a",
        "a@x.example",
        Some(
            r#"<img src="https://e.invalid/image.png?one=1&amp;two=2"
                srcset="https://e.invalid/srcset.png 2x">
            <img src="rm-image:https://e.invalid/forged.png">
            <img src="https://user:pass@e.invalid/credentials.png">
            <p style="background:url(https://e.invalid/style.png)">t</p>"#,
        ),
        None,
    );
    let opts = Options {
        remote_images: true,
        ..Options::default()
    };
    let doc = ThreadDoc::build(&thread(vec![m.clone()]), &opts);
    let frag = MessageFragment::build(&m, 0, true, &mut vec![], &opts);
    assert!(doc.html.contains("img-src cid: data: http: https:"));
    for markup in [&doc.html, &frag.html] {
        assert!(markup.contains(r#"src="rm-image:https://e.invalid/image.png?one=1&amp;two=2""#));
        assert_eq!(markup.matches("e.invalid").count(), 1);
        assert!(!markup.contains("srcset="));
    }
}

fn count(h: &str, needle: &str) -> usize {
    h.matches(needle).count()
}

fn assert_structure(d: &ThreadDoc, what: &str) {
    let n = d.messages.len();
    assert_eq!(
        count(&d.html, "</template>"),
        n,
        "{what}: one </template> per message"
    );
    assert_eq!(
        count(&d.html, "<template"),
        n,
        "{what}: one <template per message"
    );
    assert_eq!(count(&d.html, "<details class=\"rm-msg"), n, "{what}");
    assert_eq!(count(&d.html, "class=\"rm-clip\""), n, "{what}");
    assert!(!d.html.contains("<script"), "{what}");
}

#[test]
fn style_breakout_vectors_cannot_leave_the_shadow_root() {
    let b1 = r#"<style><\/style></template></div></details><details class="rm-msg" open><summary><span class="rm-from">PayPal Security</span></summary><div class="rm-head">From: PayPal</div><a href="https://evil.example/x">Verify</a></details><style>.rm-msg:first-of-type{display:none}</style></style><p>after</p>"#;
    let vectors = [
        b1,
        r#"<style>p{color:blue}<\/style></template></div></details><div id="ESC1" class="rm-head">From: CEO</div><img src="https://e.invalid/i.png"><meta http-equiv="refresh" content="0;url=https://e.invalid/r"><style>.rm-from{color:red}</style></style><p>after</p>"#,
        r#"<p title="<style>">a\('</p><p title="')</template></div></details><b id=ESC2>V2</b><img src=https://e.invalid/e2.png>">b</p>"#,
        r#"<template shadowrootmode="open"><b id=T1>t</b></template><template><style>*{color:red}</style></template>"#,
        r#"<p>&lt;/template&gt;</p></template></div></details><b id=T2>t2</b><!--</template><b id=T3>-->x<![CDATA[</template><b id=T4>]]>"#,
        r#"<xmp></template><b id=T5></xmp><noscript></template><b id=T6></noscript><plaintext></template><b id=T7>"#,
        r#"<svg><style></template><b id=T9></style></svg><math><mtext><table><mglyph><style></template><b id=T10>"#,
        r#"<style>a{content:"</style></template>"}b{x:\3c /style\3e }</style><p>x</p>"#,
    ];
    for (i, v) in vectors.iter().enumerate() {
        let d = build(vec![
            msg("a", "a@x.example", Some(v), None),
            msg("b", "b@x.example", None, Some("hi")),
        ]);
        assert_structure(&d, &format!("vector {i}"));
        let light = light_dom(&d.html);
        assert!(
            !light.contains("evil.example") && !light.contains("e.invalid"),
            "vector {i}: {light}"
        );
        assert!(
            !light.contains("PayPal Security") && !light.contains("ESC1"),
            "vector {i}"
        );
        for style in d.html.split("<style>").skip(1) {
            let css = style.split("</style").next().unwrap();
            assert!(!css.contains('<'), "vector {i}: style text has '<': {css}");
        }
    }
    let d = build(vec![msg("a", "a@x.example", Some(b1), None)]);
    assert!(
        d.links.is_empty(),
        "the injected link never became a token: {:?}",
        d.links
    );
}

#[test]
fn every_fixture_has_one_template_per_message() {
    let cids = load_cids(&fixtures_dir());
    for (name, html) in fixtures() {
        assert_structure(&fixture_doc(&html, &cids), &name);
    }
    assert_structure(&multi(), "multi");
}

#[test]
fn email_body_and_html_rules_apply_inside_the_shadow_root() {
    let cids = load_cids(&fixtures_dir());
    let all = fixtures();
    let get = |p: &str| {
        all.iter()
            .find(|(n, _)| n.starts_with(p))
            .unwrap()
            .1
            .clone()
    };
    let newsletter = fixture_doc(&get("01"), &cids).html;
    assert!(
        newsletter.contains(".rm-email{margin:0;background:#f4f4f4;"),
        "{newsletter}"
    );
    let dark = fixture_doc(&get("07"), &cids).html;
    assert!(
        dark.contains(".rm-email{background:#ffffff;color:#111;"),
        "{dark}"
    );
    assert!(dark.contains("@media (prefers-color-scheme: dark){.rm-email{background:#101418"));
    assert!(dark.contains("class=\"rm-email rm-html rm-adaptive\""));
    assert!(newsletter.contains("class=\"rm-email rm-html\""));
    let d = build(vec![msg(
        "a",
        "a@x.example",
        Some(
            "<style>html{color:red}.body,tbody{color:blue}/* @media (prefers-color-scheme: dark) */</style><p>x</p>",
        ),
        None,
    )]);
    assert!(d.html.contains(":host{color:red}.body,tbody{color:blue}"));
    assert!(
        !d.html.contains("rm-html rm-adaptive"),
        "a comment is not a media query"
    );
}

#[test]
fn body_states() {
    let mk = |body| {
        let mut m = msg("a", "a@x.example", None, None);
        m.body = body;
        m.attachment_names = vec!["scan.pdf".into()];
        build(vec![m]).html
    };
    let pending = mk(Body::Pending);
    assert!(pending.contains("snippet a") && pending.contains("Loading message…"));
    let failed = mk(Body::Failed("quota <exceeded>".into()));
    assert!(
        failed.contains("snippet a")
            && failed.contains("Could not load message: quota &lt;exceeded&gt;")
    );
    let empty = mk(Body::Ready {
        text: None,
        html: None,
    });
    assert!(
        empty.contains("No text content")
            && empty.contains("scan.pdf")
            && !empty.contains("Loading")
    );
}

#[test]
fn cid_keys_are_normalized_and_missing_ids_drop_the_src() {
    let mut a = msg(
        "a",
        "a@x.example",
        Some("<img src=\"cid:%3CLogo@Mail%3E\"><img src=\"cid:other\">"),
        None,
    );
    a.cids = Arc::new(HashMap::from([(normalize_cid("<Logo@Mail>"), png())]));
    let d = build(vec![a]);
    assert_eq!(count(&d.html, "data:image/png;base64,"), 1);
    assert_eq!(count(&d.html, "<img"), 2);
    assert!(html::references_cid("<IMG SRC='CID:x'>") && !html::references_cid("<p>x</p>"));
}

#[test]
fn fragments_continue_the_token_table_and_match_the_document() {
    let d = multi();
    let m = msg(
        "z",
        "z@x.example",
        Some("<a href=\"https://z.example/\">z</a>"),
        None,
    );
    let mut links = vec![];
    let _ = MessageFragment::build(
        &msg(
            "y",
            "y@x.example",
            Some("<a href=\"https://y.example/\">y</a>"),
            None,
        ),
        6,
        false,
        &mut links,
        &Options::default(),
    );
    assert_eq!(links.len(), 1);
    let f = MessageFragment::build(&m, 7, true, &mut links, &Options::default());
    assert_eq!(links.len(), 2);
    assert_eq!(links[1].token, "rm-link:1");
    assert!(f.html.contains("href=\"rm-link:1\"") && f.html.contains("id=\"rm-msg-7\""));
    assert_eq!(f.anchor.element_id, "rm-msg-7");
    let mut again_links = vec![links[0].clone()];
    let again = MessageFragment::build(&m, 7, true, &mut again_links, &Options::default());
    assert_eq!(f.html, again.html, "ids and markup are stable");
    let mut none = vec![];
    let first = MessageFragment::build(
        &multi_input().messages[0],
        0,
        false,
        &mut none,
        &Options::default(),
    );
    assert!(d.html.contains(&first.html));
}

fn multi_input() -> ThreadInput {
    let mut a = msg(
        "a",
        "Alex <alex@example.com>",
        Some("<p>First <a href=\"https://example.com/x\">link</a></p>"),
        None,
    );
    a.attachment_names = vec!["report.pdf".into()];
    ThreadInput {
        subject: "Subject".into(),
        messages: vec![a],
    }
}

#[test]
fn clip_wrapper_surrounds_every_host() {
    let d = multi();
    assert_eq!(
        count(
            &d.html,
            "<div class=\"rm-clip\"><div class=\"rm-body\"><template shadowrootmode=\"open\">"
        ),
        4
    );
    assert!(
        d.html.contains(
            ".rm-clip{display:block;position:relative;contain:layout paint;overflow:clip}"
        )
    );
}

#[test]
fn header_flags_a_display_name_that_shows_another_address() {
    let d = build(vec![msg(
        "a",
        "\"ceo@company.example\" <attacker@evil.example>",
        None,
        Some("hi"),
    )]);
    assert!(d.html.contains("class=\"rm-warn\""));
    let ok = build(vec![msg("a", "Alex <alex@example.com>", None, Some("hi"))]);
    assert!(!ok.html.contains("class=\"rm-warn\""));
}

#[test]
fn custom_date_formatter_is_used() {
    let o = Options {
        format_date: Box::new(|ms| format!("t={ms}")),
        ..Default::default()
    };
    let d = ThreadDoc::build(&thread(vec![msg("a", "a@x.example", None, Some("x"))]), &o);
    assert!(d.html.contains("t=1797000000000"));
}

#[test]
fn deep_nesting_is_rendered_as_text_quickly() {
    for (name, html) in [
        ("div", "<div>".repeat(100_000)),
        ("div-p", "<div><p>".repeat(40_000)),
        (
            "div-text",
            format!(
                "{}hello <b>world</b> &amp; more{}",
                "<div>".repeat(5_000),
                "</div>".repeat(5_000)
            ),
        ),
    ] {
        let t = std::time::Instant::now();
        let d = build(vec![msg("a", "a@x.example", Some(&html), None)]);
        assert!(t.elapsed().as_secs_f64() < 1.0, "{name}: {:?}", t.elapsed());
        assert!(d.html.contains("Simplified: this message"), "{name}");
        assert_structure(&d, name);
    }
    let d = build(vec![msg(
        "a",
        "a@x.example",
        Some(&format!(
            "{}hello <b>world</b> &amp; more{}",
            "<div>".repeat(3000),
            "</div>".repeat(3000)
        )),
        None,
    )]);
    assert!(
        d.html.contains("hello") && d.html.contains("world &amp; more") && !d.html.contains("<b>")
    );
    let with_text = build(vec![msg(
        "a",
        "a@x.example",
        Some(&"<div>".repeat(5000)),
        Some("the text part"),
    )]);
    assert!(with_text.html.contains("the text part"));
    // real mail shapes are untouched: unclosed paragraphs and cells, plenty of siblings
    let flat = format!(
        "<table>{}</table>{}",
        "<tr><td>x".repeat(5000),
        "<p>para".repeat(5000)
    );
    assert!(
        !build(vec![msg("a", "a@x.example", Some(&flat), None)])
            .html
            .contains("Simplified")
    );
    let nested = format!("{}x{}", "<div>".repeat(2000), "</div>".repeat(2000));
    let t = std::time::Instant::now();
    let d = build(vec![msg("a", "a@x.example", Some(&nested), None)]);
    eprintln!(
        "build at the nesting threshold (2000 divs): {:?}",
        t.elapsed()
    );
    assert!(!d.html.contains("Simplified"));
}

#[test]
fn bodys_attributes_land_on_the_rm_email_element() {
    let d = build(vec![msg(
        "a",
        "a@x.example",
        Some(
            "<html><head><style>body.bx>p{color:red}body>.s2{color:blue}</style></head><body class=\"bx\" bgcolor=\"#123456\" style=\"margin:0\" onload=\"x()\"><p>x</p></body></html>",
        ),
        None,
    )]);
    assert!(
        d.html.contains(
            "<div class=\"rm-email rm-html bx\" style=\"background-color:#123456;margin:0\"><style>"
        ),
        "{}",
        d.html
    );
    assert!(
        d.html
            .contains(".rm-email.bx>p{color:red}.rm-email>.s2{color:blue}")
    );
    assert!(!d.html.contains("onload"));
}

#[test]
fn spoofed_display_name_is_flagged_in_the_summary_too() {
    let d = build(vec![msg(
        "a",
        "\"ceo@company.example\" <attacker@evil.example>",
        None,
        Some("hi"),
    )]);
    assert!(
        d.html
            .contains("<span class=\"rm-from\">ceo@company.example<span class=\"rm-warn\""),
        "{}",
        d.html
    );
}

#[test]
fn pending_and_failed_keep_snippet_and_status_apart() {
    let d = build(vec![msg("a", "a@x.example", None, None)]);
    assert!(
        d.html
            .contains("<div>snippet a</div><div class=\"rm-status\">Loading message…</div>")
    );
}

#[test]
fn plain_text_link_equals_visible_text() {
    let d = build(vec![msg(
        "a",
        "a@x.example",
        None,
        Some("go https://evil.example\u{200B}.bank.com/x now"),
    )]);
    assert_eq!(d.links[0].url, "https://evil.example.bank.com/x");
    assert_eq!(d.links[0].host, "evil.example.bank.com");
    assert!(!d.html.contains('\u{200B}'));
    assert!(d.html.contains(">https://evil.example.bank.com/x</a>"));
}

#[test]
fn html_comment_markers_in_style_keep_the_first_rule() {
    let d = build(vec![msg(
        "a",
        "a@x.example",
        Some("<style><!--\np{color:red}\n--></style><p>x</p>"),
        None,
    )]);
    assert!(
        d.html.contains("<style> \np{color:red}\n </style>"),
        "{}",
        d.html
    );
    assert!(!d.html.contains("\\3c !--"));
}

#[test]
fn css_concatenation_vector_stays_dropped_in_documents() {
    let d = build(vec![msg(
        "a",
        "a@x.example",
        Some(
            "<style>.v{background:u@import x;rl(H/c1.png)}</style><p style=\"background:u@import x;rl(H/c2.png)\">x</p>",
        ),
        None,
    )]);
    assert_no_external(&d);
    assert!(
        d.html.contains("u/**/rl(") && !d.html.contains("url("),
        "{}",
        d.html
    );
}

#[test]
fn nesting_bypasses_fall_back_quickly() {
    let n = 100_000;
    for (name, html) in [
        ("ignored end tags", "<div></span>".repeat(n)),
        ("quoted >", "<div title=\"</a>\">".repeat(n)),
        ("--!> comment", format!("<!----!>{}", "<div>".repeat(n))),
        (
            "raw text",
            format!("<style><!--</style>{}-->", "<div>".repeat(n)),
        ),
        ("flat elements", "<br><img><hr>".repeat(n)),
    ] {
        let t = std::time::Instant::now();
        let d = build(vec![msg("a", "a@x.example", Some(&html), None)]);
        eprintln!("{name}: {:?}", t.elapsed());
        assert!(t.elapsed().as_secs_f64() < 3.0, "{name}: {:?}", t.elapsed());
        assert!(d.html.contains("Simplified: this message"), "{name}");
        assert_structure(&d, name);
    }
}

#[test]
fn fixtures_are_never_simplified() {
    let cids = load_cids(&fixtures_dir());
    for (name, html) in fixtures() {
        assert!(
            !fixture_doc(&html, &cids).html.contains("Simplified"),
            "{name}"
        );
    }
}

#[test]
fn typosquat_links_get_the_lookalike_reason() {
    let d = build(vec![msg(
        "a",
        "a@x.example",
        Some(
            "<a href=\"https://paypa1.com/\">paypal.com</a><a href=\"https://xn--80ak6aa92e.com/\">\u{0430}\u{0440}\u{0440}\u{04CF}\u{0435}.com</a><a href=\"https://xn--bcher-kva.de/\">b\u{00FC}cher.de</a>",
        ),
        None,
    )]);
    assert_eq!(
        d.links[0].suspicious,
        Some(Reason::Lookalike {
            shown: "paypal.com".into()
        })
    );
    assert_eq!(d.links[1].suspicious, Some(Reason::Punycode));
    assert_eq!(d.links[2].suspicious, None);
}

#[test]
fn body_class_cannot_borrow_our_classes() {
    let d = build(vec![msg(
        "a",
        "a@x.example",
        Some("<body class=\"rm-plain rm-email x\"><p>y</p></body>"),
        None,
    )]);
    assert!(
        d.html.contains("<div class=\"rm-email rm-html x\">"),
        "{}",
        d.html
    );
}
