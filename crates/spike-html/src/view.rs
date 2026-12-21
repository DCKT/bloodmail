use rune::tok::{self, type_};
use rune::{Color, Cx, El, ScrollSpec, col, el, row, text};

use crate::state::{Mode, Pane, State};

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok::theme(true);
    if let Some(r) = cx.layout("reader-viewport") {
        s.reader_rect.set([r[0], r[1], r[2], r[3]]);
    }
    let fr = crate::pool::current()
        .map(|p| p.first_responder_name())
        .unwrap_or_default();
    let status = format!(
        "{} | {} | sel={} | pend='{}' | keys={} last={} | resp={} | shown={}",
        match s.mode {
            Mode::Normal => "NORMAL",
            Mode::Hint => "HINT",
        },
        if s.pane == Pane::List {
            "list"
        } else {
            "reader"
        },
        s.selected,
        s.pending,
        s.keys_seen,
        s.last_key,
        fr,
        s.shown_n,
    );
    let top = row()
        .w_full()
        .h(32.0)
        .px(12.0)
        .center_y()
        .fill(t.card)
        .child(
            text(status)
                .key("status")
                .font(type_::LABEL)
                .color(t.text_secondary),
        );
    let mut root = col().w_full().h_full().fill(t.bg).child(top).child(
        row()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .child(list(s))
            .child(reader(s)),
    );
    if s.palette {
        root = root.child(palette());
    }
    if let Some(msg) = &s.toast {
        root = root.child(toast(msg));
    }
    root
}

fn list(s: &State) -> El {
    let t = tok::theme(true);
    let mut rows = col().w_full();
    for (i, n) in s.names.iter().enumerate() {
        rows = rows.child(
            row()
                .key(format!("row-{i}"))
                .w_full()
                .h(32.0)
                .px(12.0)
                .center_y()
                .fill(if i == s.selected { t.control_off } else { t.bg })
                .child(text(n.clone()).font(type_::BODY).color(t.text)),
        );
    }
    el().key("list").w(300.0).h_full().child(
        rows.scroll(ScrollSpec::default())
            .key("list-scroll")
            .h_full(),
    )
}

fn reader(s: &State) -> El {
    let t = tok::theme(true);
    let title = s.open.map_or("Press l or Enter to open".to_string(), |i| {
        s.names[i].clone()
    });
    let head = row()
        .w_full()
        .h(36.0)
        .px(16.0)
        .center_y()
        .fill(t.card)
        .child(text(title).font(type_::TITLE).color(t.text));
    let mut body = el()
        .key("reader-viewport")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .native_view_under(&s.slot);
    if !s.tiles.is_empty() {
        // Option A: tiles stacked in a scroll container, drawn at half their pixel size (2x snapshot).
        let mut c = col().w_full();
        for (i, t) in s.tiles.iter().enumerate() {
            c = c.child(
                el().key(format!("tile-{i}"))
                    .size(t.w as f32 / 2.0, t.h as f32 / 2.0)
                    .pixels(&t.px),
            );
        }
        return col().key("reader").grow(1.0).h_full().child(head).child(
            el().w_full().grow(1.0).min_h(0.0).child(
                c.key("a-scroll")
                    .w_full()
                    .h_full()
                    .scroll(ScrollSpec::default()),
            ),
        );
    }
    let r = s.reader_rect.get();
    for h in &s.hints {
        // Rects are viewport CSS px from getBoundingClientRect, so they are relative to the hosted view.
        body = body.child(
            el().absolute(h.rect[0].max(0.0), h.rect[1].max(0.0))
                .px(4.0)
                .radius(3.0)
                .fill(Color::srgb(0xffd43b))
                .child(
                    text(h.label.to_uppercase())
                        .font(type_::LABEL)
                        .color(Color::srgb(0x1a1a1a)),
                ),
        );
    }
    let _ = r;
    col()
        .key("reader")
        .grow(1.0)
        .h_full()
        .child(head)
        .child(body)
}

fn palette() -> El {
    let t = tok::theme(true);
    el().key("backdrop")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .center()
        .fill(Color::BLACK.alpha(0.32))
        .child(
            col()
                .key("palette")
                .role("dialog")
                .label("Command palette")
                .modal(true, |s: &mut State| s.palette = false)
                .w(420.0)
                .padding(16.0)
                .gap(8.0)
                .fill(t.card)
                .radius(10.0)
                .child(
                    text("Command palette (fake)")
                        .font(type_::TITLE)
                        .color(t.text),
                )
                .child(text("> archive").font(type_::BODY).color(t.text_secondary))
                .child(
                    text("> label as ...")
                        .font(type_::BODY)
                        .color(t.text_secondary),
                ),
        )
}

fn toast(msg: &str) -> El {
    let t = tok::theme(true);
    el().key("toast")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .child(
            el().absolute_frac(0.5, 0.9)
                .px(16.0)
                .py(10.0)
                .radius(8.0)
                .fill(Color::srgb(0x2b8a3e))
                .child(text(msg.to_string()).font(type_::BODY).color(t.text)),
        )
}
