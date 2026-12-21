//! Strict-mode CSS handling on a small CSS Syntax Level 3 tokenizer.
//!
//! Kept tokens are re-emitted as their exact source slices, so nothing is ever deleted from the middle of a token
//! and nothing the tokenizer did not understand can change meaning. Dropped: every fetching construct (url
//! tokens, `url()`/`src()`/`image-set()`/... functions, `@import`, `@namespace`). Rewritten: the `html` and `body`
//! type selectors, because inside the shadow root the email's `<body>` is `.rm-email` and its `<html>` is the host.
//! The output contains no `<`, so text that was a closing tag in the source can never end the surrounding
//! `<style>` element.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum K {
    Ws,
    Comment,
    Ident,
    Func,
    At,
    Hash,
    Str,
    Url,
    Num,
    Delim,
    Open,
    Close,
    Colon,
    Semi,
    Other,
}

#[derive(Clone, Copy, Debug)]
struct Tok {
    k: K,
    s: usize,
    e: usize,
}

struct Lexer<'a> {
    src: &'a str,
    i: usize,
}

/// CSS whitespace after preprocessing: not `char::is_whitespace` (NBSP and friends are ident characters).
fn ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c')
}

fn is_name_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || !c.is_ascii()
}

fn is_name(c: char) -> bool {
    is_name_start(c) || c.is_ascii_digit() || c == '-'
}

impl<'a> Lexer<'a> {
    fn at(&self, at: usize) -> Option<char> {
        self.src.get(at..)?.chars().next()
    }

    fn valid_escape(&self, at: usize) -> bool {
        self.at(at) == Some('\\') && self.at(at + 1).is_some_and(|c| c != '\n')
    }

    fn escape(&mut self) {
        // positioned on the backslash
        self.i += 1;
        let Some(c) = self.at(self.i) else { return };
        if c.is_ascii_hexdigit() {
            let mut n = 0;
            while n < 6 && self.at(self.i).is_some_and(|c| c.is_ascii_hexdigit()) {
                self.i += 1;
                n += 1;
            }
            if self.at(self.i).is_some_and(ws) {
                self.i += self.at(self.i).unwrap().len_utf8();
            }
        } else {
            self.i += c.len_utf8();
        }
    }

    fn ident_start_at(&self, at: usize) -> bool {
        match self.at(at) {
            Some('-') => {
                self.at(at + 1)
                    .is_some_and(|c| is_name_start(c) || c == '-')
                    || self.valid_escape(at + 1)
            }
            Some('\\') => self.valid_escape(at),
            Some(c) => is_name_start(c),
            None => false,
        }
    }

    fn name(&mut self) {
        while let Some(c) = self.at(self.i) {
            if is_name(c) {
                self.i += c.len_utf8();
            } else if self.valid_escape(self.i) {
                self.escape();
            } else {
                break;
            }
        }
    }

    fn number(&mut self) {
        if matches!(self.at(self.i), Some('+' | '-')) {
            self.i += 1;
        }
        while self.at(self.i).is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
        if self.at(self.i) == Some('.') && self.at(self.i + 1).is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
            while self.at(self.i).is_some_and(|c| c.is_ascii_digit()) {
                self.i += 1;
            }
        }
        if matches!(self.at(self.i), Some('e' | 'E')) {
            let sign = matches!(self.at(self.i + 1), Some('+' | '-'));
            if self
                .at(self.i + 1 + usize::from(sign))
                .is_some_and(|c| c.is_ascii_digit())
            {
                self.i += 1 + usize::from(sign);
                while self.at(self.i).is_some_and(|c| c.is_ascii_digit()) {
                    self.i += 1;
                }
            }
        }
        if self.ident_start_at(self.i) {
            self.name();
        } else if self.at(self.i) == Some('%') {
            self.i += 1;
        }
    }

    fn string(&mut self, q: char) {
        self.i += 1;
        while let Some(c) = self.at(self.i) {
            if c == q {
                self.i += 1;
                return;
            }
            match c {
                '\n' => return, // bad string: ends before the newline
                '\\' => {
                    if self.at(self.i + 1).is_some() {
                        self.i += 1;
                        self.i += self.at(self.i).unwrap().len_utf8();
                    } else {
                        self.i += 1;
                    }
                }
                _ => self.i += c.len_utf8(),
            }
        }
    }

    /// After `url(` with no quote: consumes to the closing parenthesis (a bad url consumes to it as well).
    fn unquoted_url(&mut self) {
        while let Some(c) = self.at(self.i) {
            match c {
                ')' => {
                    self.i += 1;
                    return;
                }
                '\\' if self.valid_escape(self.i) => self.escape(),
                _ => self.i += c.len_utf8(),
            }
        }
    }

    fn next(&mut self) -> Option<Tok> {
        let s = self.i;
        let c = self.at(s)?;
        let k = if ws(c) {
            while self.at(self.i).is_some_and(ws) {
                self.i += self.at(self.i).unwrap().len_utf8();
            }
            K::Ws
        } else if c == '/' && self.at(s + 1) == Some('*') {
            self.i += 2;
            match self.src[self.i..].find("*/") {
                Some(e) => self.i += e + 2,
                None => self.i = self.src.len(),
            }
            K::Comment
        } else if c == '"' || c == '\'' {
            self.string(c);
            K::Str
        } else if c == '#' && (self.at(s + 1).is_some_and(is_name) || self.valid_escape(s + 1)) {
            self.i += 1;
            self.name();
            K::Hash
        } else if c == '@' && self.ident_start_at(s + 1) {
            self.i += 1;
            self.name();
            K::At
        } else if c == '-' && self.src[s..].starts_with("-->") {
            self.i += 3;
            K::Other
        } else if c.is_ascii_digit()
            || (matches!(c, '+' | '-' | '.')
                && (self.at(s + 1).is_some_and(|d| d.is_ascii_digit())
                    || (self.at(s + 1) == Some('.')
                        && self.at(s + 2).is_some_and(|d| d.is_ascii_digit()))))
        {
            self.number();
            K::Num
        } else if self.ident_start_at(s) {
            self.name();
            if self.at(self.i) == Some('(') {
                let is_url = decode(&self.src[s..self.i]) == "url";
                self.i += 1;
                if is_url {
                    let mut j = self.i;
                    while self.at(j).is_some_and(ws) {
                        j += self.at(j).unwrap().len_utf8();
                    }
                    if !matches!(self.at(j), Some('"' | '\'')) {
                        self.i = j;
                        self.unquoted_url();
                        return Some(Tok {
                            k: K::Url,
                            s,
                            e: self.i,
                        });
                    }
                }
                K::Func
            } else {
                K::Ident
            }
        } else if c == '<' && self.src[s..].starts_with("<!--") {
            self.i += 4;
            K::Other
        } else {
            self.i += c.len_utf8();
            match c {
                '(' | '[' | '{' => K::Open,
                ')' | ']' | '}' => K::Close,
                ':' => K::Colon,
                ';' => K::Semi,
                ',' => K::Other,
                _ => K::Delim,
            }
        };
        Some(Tok { k, s, e: self.i })
    }
}

/// Decodes escapes and lowercases; used for matching only, never for output.
fn decode(name: &str) -> String {
    let mut out = String::new();
    let cs: Vec<char> = name.chars().collect();
    let mut i = 0;
    while i < cs.len() {
        if cs[i] == '\\' && i + 1 < cs.len() {
            i += 1;
            if cs[i].is_ascii_hexdigit() {
                let mut v = 0u32;
                let mut n = 0;
                while n < 6 && i < cs.len() && cs[i].is_ascii_hexdigit() {
                    v = v * 16 + cs[i].to_digit(16).unwrap();
                    i += 1;
                    n += 1;
                }
                if i < cs.len() && ws(cs[i]) {
                    i += 1;
                }
                out.push(
                    char::from_u32(v)
                        .filter(|c| *c != '\0')
                        .unwrap_or('\u{FFFD}'),
                );
            } else {
                out.push(cs[i]);
                i += 1;
            }
        } else {
            out.push(cs[i]);
            i += 1;
        }
    }
    out.to_ascii_lowercase()
}

/// CSS Syntax 3 section 3.3: CR, CRLF and FF are newlines, NUL is U+FFFD. The browser does this before
/// tokenizing, so the lexer must see the same text.
fn preprocess(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut cs = src.chars().peekable();
    while let Some(c) = cs.next() {
        match c {
            '\r' => {
                if cs.peek() == Some(&'\n') {
                    cs.next();
                }
                out.push('\n');
            }
            '\x0c' => out.push('\n'),
            '\0' => out.push('\u{FFFD}'),
            c => out.push(c),
        }
    }
    out
}

fn tokenize(src: &str) -> Vec<Tok> {
    let mut l = Lexer { src, i: 0 };
    let mut v = vec![];
    while let Some(t) = l.next() {
        v.push(t);
    }
    v
}

fn text<'a>(src: &'a str, t: &Tok) -> &'a str {
    &src[t.s..t.e]
}

fn func_name(src: &str, t: &Tok) -> String {
    decode(&src[t.s..t.e - 1])
}

const FETCH_FUNCS: [&str; 9] = [
    "url",
    "src",
    "image",
    "image-set",
    "-webkit-image-set",
    "cross-fade",
    "-webkit-cross-fade",
    "element",
    "paint",
];

/// At-rules whose block holds more rules.
const RULE_BLOCKS: [&str; 7] = [
    "media",
    "supports",
    "layer",
    "container",
    "document",
    "-moz-document",
    "scope",
];

/// Index just past the construct that opens at `i` (a function or bracket), or the end of input.
fn skip_group(toks: &[Tok], i: usize) -> usize {
    let mut depth = 0usize;
    let mut j = i;
    while j < toks.len() {
        match toks[j].k {
            K::Open | K::Func => depth += 1,
            K::Close => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return j + 1;
                }
            }
            _ => {}
        }
        j += 1;
    }
    j
}

/// Index just past an at-rule that starts at `i`: through `;` at depth 0 or through its block.
fn skip_at_rule(src: &str, toks: &[Tok], i: usize) -> usize {
    let mut j = i + 1;
    while j < toks.len() {
        match toks[j].k {
            K::Semi => return j + 1,
            K::Open if text(src, &toks[j]) == "{" => return skip_group(toks, j),
            K::Func => j = skip_group(toks, j) - 1,
            _ => {}
        }
        j += 1;
    }
    j
}

#[derive(Clone, Copy, PartialEq)]
enum Ctx {
    Rules,
    Decls,
}

/// For each token: true when it is a type-selector candidate position inside a style rule prelude.
fn selector_flags(src: &str, toks: &[Tok], start: Ctx) -> Vec<bool> {
    let mut flags = vec![false; toks.len()];
    let mut stack = vec![start];
    let mut prelude_start = 0usize;
    let mut i = 0;
    while i < toks.len() {
        let t = toks[i];
        let ctx = *stack.last().unwrap();
        match t.k {
            K::Open if text(src, &t) == "{" => {
                if ctx == Ctx::Rules {
                    let prelude = &toks[prelude_start..i];
                    let first = prelude.iter().find(|p| !matches!(p.k, K::Ws | K::Comment));
                    match first {
                        Some(f) if f.k == K::At => {
                            let n = decode(&text(src, f)[1..]);
                            stack.push(if RULE_BLOCKS.contains(&n.as_str()) {
                                Ctx::Rules
                            } else {
                                Ctx::Decls
                            });
                        }
                        _ => {
                            mark_selectors(src, prelude, &mut flags[prelude_start..i]);
                            stack.push(Ctx::Decls);
                        }
                    }
                } else {
                    stack.push(Ctx::Decls);
                }
                prelude_start = i + 1;
            }
            K::Close if text(src, &t) == "}" => {
                if stack.len() > 1 {
                    stack.pop();
                }
                prelude_start = i + 1;
            }
            K::Semi if ctx == Ctx::Rules => prelude_start = i + 1,
            // a paren or bracket group never contains the block opener; step over it whole
            K::Open | K::Func if t.k == K::Func || text(src, &t) != "{" => {
                i = skip_group(toks, i);
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    flags
}

fn mark_selectors(src: &str, prelude: &[Tok], out: &mut [bool]) {
    let mut bracket = 0usize;
    let mut funcs: Vec<bool> = vec![]; // per open paren: selectors inside are off-limits
    let mut prev: Option<Tok> = None;
    for (n, t) in prelude.iter().enumerate() {
        match t.k {
            K::Open if text(src, t) == "[" => bracket += 1,
            K::Close if text(src, t) == "]" => bracket = bracket.saturating_sub(1),
            K::Func => {
                let name = func_name(src, t);
                funcs.push(matches!(
                    name.as_str(),
                    "part"
                        | "lang"
                        | "dir"
                        | "host"
                        | "host-context"
                        | "slotted"
                        | "nth-child"
                        | "nth-last-child"
                ));
            }
            K::Open if text(src, t) == "(" => funcs.push(true),
            K::Close if text(src, t) == ")" => {
                funcs.pop();
            }
            K::Ident if bracket == 0 && !funcs.iter().any(|f| *f) => {
                let after_dot_colon = prev.is_some_and(|p| {
                    p.k == K::Colon || (p.k == K::Delim && matches!(text(src, &p), "." | "|" | "&"))
                });
                let name = decode(text(src, t));
                if !after_dot_colon && (name == "html" || name == "body") {
                    out[n] = true;
                }
            }
            _ => {}
        }
        if !matches!(t.k, K::Comment) {
            prev = Some(*t);
        }
    }
}

fn emit(out: &mut String, s: &str) {
    // `\X` is one unit: an escaped `<` must not leave a lone backslash that would swallow our replacement.
    let mut cs = s.chars();
    while let Some(c) = cs.next() {
        match c {
            '<' => out.push_str("\\3c "),
            '\\' => match cs.next() {
                Some('<') => out.push_str("\\3c "),
                Some(n) => {
                    out.push('\\');
                    out.push(n);
                }
                None => out.push('\\'),
            },
            c => out.push(c),
        }
    }
}

/// `declarations` for a `style` attribute (no rules), otherwise a stylesheet.
pub(crate) fn scrub(src: &str, declarations: bool) -> String {
    let pre = preprocess(src);
    let src = pre.as_str();
    let toks = tokenize(src);
    let flags = if declarations {
        vec![false; toks.len()]
    } else {
        selector_flags(src, &toks, Ctx::Rules)
    };
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < toks.len() {
        let t = toks[i];
        match t.k {
            // A comment stands where a construct was dropped: neighbours must never fuse into a new token
            // (`u@import x;rl(` must not become `url(`).
            K::Url => {
                out.push_str("/**/");
                i += 1;
            }
            K::Func if FETCH_FUNCS.contains(&func_name(src, &t).as_str()) => {
                out.push_str("/**/");
                i = skip_group(&toks, i);
            }
            K::At if matches!(decode(&text(src, &t)[1..]).as_str(), "import" | "namespace") => {
                out.push_str("/**/");
                i = skip_at_rule(src, &toks, i);
            }
            // CDO/CDC are ignored at the top level of a stylesheet; the `<` of `<!--` must not survive as text.
            K::Other if text(src, &t) == "<!--" || text(src, &t) == "-->" => {
                out.push(' ');
                i += 1;
            }
            K::Ident if flags[i] => {
                out.push_str(if decode(text(src, &t)) == "html" {
                    ":host"
                } else {
                    ".rm-email"
                });
                i += 1;
            }
            _ => {
                emit(&mut out, text(src, &t));
                i += 1;
            }
        }
    }
    out
}

/// Visits the text of every `<style>` element of already-serialized markup (ammonia lowercases tag names).
fn map_style_elements(html: &str, mut f: impl FnMut(&str) -> String) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(open) = rest.find("<style") {
        let Some(gt) = rest[open..].find('>') else {
            break;
        };
        let start = open + gt + 1;
        let end = rest[start..]
            .find("</style")
            .map_or(rest.len(), |e| start + e);
        out.push_str(&rest[..start]);
        out.push_str(&f(&rest[start..end]));
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

pub(crate) fn scrub_style_elements(html: &str) -> String {
    map_style_elements(html, |css| scrub(css, false))
}

/// True when a `<style>` element has an `@media` rule whose prelude mentions `prefers-color-scheme`.
pub(crate) fn declares_dark_support(html: &str) -> bool {
    let mut found = false;
    map_style_elements(html, |css| {
        let pre = preprocess(css);
        let css = pre.as_str();
        let toks = tokenize(css);
        let mut i = 0;
        while i < toks.len() {
            if toks[i].k == K::At && decode(&text(css, &toks[i])[1..]) == "media" {
                let mut j = i + 1;
                while j < toks.len()
                    && !(toks[j].k == K::Open && text(css, &toks[j]) == "{")
                    && toks[j].k != K::Semi
                {
                    if toks[j].k == K::Ident
                        && decode(text(css, &toks[j])) == "prefers-color-scheme"
                    {
                        found = true;
                    }
                    j += 1;
                }
                i = j;
            }
            i += 1;
        }
        String::new()
    });
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(css: &str) -> String {
        scrub(css, false)
    }

    #[test]
    fn fetchers_dropped_even_when_escaped() {
        for css in [
            "a{background:URL(http://x/y)}",
            "a{background:u\\72l(//q)}",
            "a{background:url( 'http://x' )}",
            "a{background:\\75 rl(\"//q\")}",
            "a{background:image-set(\"http://x\" 1x)}",
            "a{background:-webkit-image-set(url(http://x) 1x)}",
            "a{background:cross-fade(url(a),url(b))}",
            "a{cursor:image(\"http://x\")}",
            "@import 'http://x';a{color:red}",
            "@import url(http://x) screen;a{color:red}",
            "@namespace url(http://x);a{color:red}",
            "@font-face{font-family:F;src:url(http://x/f.woff) format('woff')}",
            "a{background:element(#x)}a{background:paint(x)}",
        ] {
            let o = s(css);
            assert!(
                !o.contains("http") && !o.contains("//q") && !o.to_lowercase().contains("url"),
                "{css} -> {o}"
            );
        }
    }

    #[test]
    fn everything_else_survives_verbatim() {
        let css = "@media (max-width:600px){.a:nth-child(2n+1):not(.b){width:calc(100% - 4px);color:rgb(1,2,3)}}a::before{content:\"\\201C\"}";
        assert_eq!(s(css), css);
        let with_escape = format!("{css}p{{margin:\\31 0px}}");
        assert_eq!(s(&with_escape), with_escape);
        let strings = "a::after{content:\"@import url(x)\"}/* @import 'x'; url(y) */b{color:red}";
        assert_eq!(s(strings), strings);
        assert_eq!(
            s("a{background:#fff url(x) no-repeat}"),
            "a{background:#fff /**/ no-repeat}"
        );
    }

    #[test]
    fn never_emits_a_less_than_sign() {
        let o = s("a{x:<\\/style></template><b>}/* </style> */\"</style>\"");
        assert!(!o.contains('<'), "{o}");
        assert!(o.contains("\\3c "));
        assert!(!scrub("color:red;/* < */", true).contains('<'));
    }

    #[test]
    fn body_and_html_selectors_are_rewritten_only_as_type_selectors() {
        let o = s(
            "body{margin:0}html body p,BODY>td{x:y}.body,#body,tbody,body-x,[body],a:not(body),.x .body{c:d}",
        );
        assert!(
            o.starts_with(".rm-email{margin:0}:host .rm-email p,.rm-email>td{x:y}"),
            "{o}"
        );
        assert!(
            o.contains(".body,#body,tbody,body-x,[body],a:not(.rm-email),.x .body{c:d}"),
            "{o}"
        );
        let m = s(
            "@media screen{body{a:b}}@font-face{font-family:body}@keyframes body{from{a:b}}p{content:\"body\"}",
        );
        assert!(
            m.starts_with(
                "@media screen{.rm-email{a:b}}@font-face{font-family:body}@keyframes body{"
            ),
            "{m}"
        );
        assert!(m.contains("content:\"body\""));
        assert_eq!(scrub("body{x:y}", true), "body{x:y}");
    }

    #[test]
    fn dark_support_needs_a_real_media_prelude() {
        let yes = "<style>@media (prefers-color-scheme: dark){p{color:#fff}}</style>";
        let no = "<style>/* @media (prefers-color-scheme: dark) */ a::after{content:\"@media (prefers-color-scheme\"}</style>";
        assert!(declares_dark_support(yes));
        assert!(!declares_dark_support(no));
        assert!(!declares_dark_support("<p>prefers-color-scheme</p>"));
    }

    #[test]
    fn only_style_elements_are_touched() {
        let h = "<p>url(x)</p><style>a{b:url(x)}</style><p>@import</p>";
        assert_eq!(
            scrub_style_elements(h),
            "<p>url(x)</p><style>a{b:/**/}</style><p>@import</p>"
        );
    }

    /// What the browser would find in `out`: no url token, no fetching function, no import/namespace.
    fn assert_inert(out: &str, what: &str) {
        let pre = preprocess(out);
        for t in tokenize(&pre) {
            match t.k {
                K::Url => panic!("{what}: url token survives in {out:?}"),
                K::Func => assert!(
                    !FETCH_FUNCS.contains(&func_name(&pre, &t).as_str()),
                    "{what}: {out:?}"
                ),
                K::At => assert!(
                    !matches!(
                        decode(&text(&pre, &t)[1..]).as_str(),
                        "import" | "namespace"
                    ),
                    "{what}: {out:?}"
                ),
                _ => {}
            }
        }
        assert!(!out.contains('<'), "{what}");
    }

    #[test]
    fn dropped_constructs_never_fuse_their_neighbours() {
        for css in [
            ".v{background:u@import x;rl(H/c1.png)}",
            "\\75 @import x;rl(",
            "@@import x;import \"H/c3.css\";",
            "@@namespace x;import \"H/c3.css\";",
            "a{b:u url(x) rl(y)}",
            "a{b:ur-webkit-image-set(1)l(//x)}",
            "u/**/rl(//x) @@import ;mport 'x';",
        ] {
            let once = scrub(css, false);
            assert_inert(&once, css);
            assert_eq!(scrub(&once, false), once, "fixed point: {css}");
            let attr = scrub(css, true);
            assert_inert(&attr, css);
        }
    }

    #[test]
    fn random_fragment_soup_is_inert_and_a_fixed_point() {
        let frags = [
            "u",
            "rl(",
            "url(",
            "@",
            "import",
            "@import",
            " x;",
            "'",
            "\"",
            "\\",
            "\\75 ",
            "/*",
            "*/",
            "(",
            ")",
            ";",
            "{",
            "}",
            "src",
            "image-set(",
            "-webkit-",
            "H/c.png",
            "\n",
            "\r",
            "\x0c",
            "<",
            "</style>",
            "<!--",
            "-->",
            "body",
            "html",
            ":",
            ",",
            "a",
            "namespace",
            "\u{a0}",
            "\0",
        ];
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for n in 0..3000 {
            let len = 3 + (next() % 14) as usize;
            let css: String = (0..len)
                .map(|_| frags[(next() % frags.len() as u64) as usize])
                .collect();
            let once = scrub(&css, false);
            assert_inert(&once, &format!("#{n} {css:?}"));
            assert_eq!(scrub(&once, false), once, "fixed point #{n} {css:?}");
            assert_inert(&scrub(&css, true), &format!("attr #{n} {css:?}"));
        }
    }

    #[test]
    fn css_newlines_nul_and_nbsp_follow_the_spec() {
        // FF and CR end a bad string like LF does, so the url after it is a real token and is dropped.
        for nl in ["\x0c", "\r", "\r\n", "\n"] {
            let o = scrub(&format!("a{{content:\"x{nl}b:url(H/c.png)}}"), false);
            assert_inert(&o, "newline kind");
            assert!(!o.contains("H/c.png"), "{nl:?}: {o}");
        }
        let o = scrub("a{content:\"x\\\x0c\";b:url(H/d.png)}", false);
        assert!(!o.contains("H/d.png"), "{o}");
        assert!(scrub("a{b:\0c}", true).contains('\u{FFFD}'));
        // NBSP is an ident character, so `bodyX` is one identifier and `body\u{a0}x` is not the body selector
        let nb = scrub("body\u{a0}x{a:b}", false);
        assert!(nb.starts_with("body\u{a0}x"), "{nb}");
        assert_eq!(
            scrub("a{content:\"\u{a0}@import\"}", false),
            "a{content:\"\u{a0}@import\"}"
        );
    }

    #[test]
    fn html_comment_markers_become_spaces() {
        assert_eq!(scrub("<!-- p{color:red} -->", false), "  p{color:red}  ");
        assert_eq!(scrub("<!--\np{a:b}\n-->", false), " \np{a:b}\n ");
    }
}
