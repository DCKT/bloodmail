//! HTML for the pasteboard: a selection taken from a document whose links are `rm-link:N` tokens.

use crate::Link;

fn openable(url: &str) -> bool {
    let u = url.trim_start().to_ascii_lowercase();
    u.starts_with("http://") || u.starts_with("https://") || u.starts_with("mailto:")
}

/// Re-sanitizes selected markup (never string surgery on it). Only text structure survives: no
/// `<style>`, no `style` attributes, no images, and no URL-bearing attribute except `a href`, which
/// is exactly `rm-link:N` mapped to link N's canonical URL when that is http, https or mailto, and
/// dropped otherwise.
pub fn sanitize_copy(html: &str, links: &[Link]) -> String {
    let urls: Vec<String> = links.iter().map(|l| l.url.clone()).collect();
    let mut b = ammonia::Builder::default();
    b.rm_tags(["img"]);
    b.url_schemes(["http", "https", "mailto", "rm-link"].into());
    b.url_relative(ammonia::UrlRelative::Deny);
    b.link_rel(Some("noopener noreferrer"));
    b.attribute_filter(move |el, attr, val| match (el, attr) {
        ("a", "href") => {
            let digits = val.strip_prefix("rm-link:")?;
            if digits.is_empty()
                || !digits.bytes().all(|b| b.is_ascii_digit())
                || (digits.len() > 1 && digits.starts_with('0'))
            {
                return None;
            }
            let n = digits.parse::<usize>().ok()?;
            let url = urls.get(n).filter(|u| openable(u))?;
            Some(url.clone().into())
        }
        (_, "href" | "src" | "srcset" | "cite" | "background" | "poster" | "style" | "data") => {
            None
        }
        _ => Some(val.into()),
    });
    b.clean(html).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(url: &str) -> Link {
        Link {
            token: String::new(),
            url: url.into(),
            host: String::new(),
            registrable: String::new(),
            suspicious: None,
        }
    }

    #[test]
    fn links_get_canonical_urls_and_nothing_else_survives() {
        let links = vec![link("https://a.test/?x=1&y=2"), link("javascript:1")];
        let html = "<p><a href=\"rm-link:0\">a</a> <a href=\"rm-link:1\">b</a> <a href=\"rm-link:9\">c</a> \
            <a href=\"https://raw.test/\">d</a> <img src=\"https://r.test/i.png\">\
            <style>.x{background:urm-link:rl(H/a.png)} @rm-link:import \"H/b.css\";</style>\
            <span style=\"background-image:urm-link:rl(H/c.png)\" cite=\"rm-link:javascript:alert(1)\">e</span>\
            <blockquote cite=\"rm-link:javascript:alert(1)\">q</blockquote></p>";
        let out = sanitize_copy(html, &links);
        for odd in ["+0", "00", "01", " 0", "0x0"] {
            let h = format!("<a href=\"rm-link:{odd}\">z</a>");
            assert!(!sanitize_copy(&h, &links).contains("href"), "{odd}");
        }
        assert!(
            out.contains("href=\"https://a.test/?x=1&amp;y=2\""),
            "{out}"
        );
        for bad in [
            "url(",
            "@import",
            "javascript",
            "rm-link",
            "<style",
            "<img",
            "raw.test",
            "style=",
            "cite=",
        ] {
            assert!(!out.contains(bad), "{bad} in {out}");
        }
    }
}
