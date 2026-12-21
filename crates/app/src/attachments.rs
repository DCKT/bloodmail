//! Received files are identified by the qualified message and visible MIME ordinal.
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use keymap::{Code, Key};
use mail_core::store::Store;
use rune::{
    Color, El, Tx, col, el, row, text,
    tok::{Theme, type_},
};
use tempfile::NamedTempFile;

use crate::state::{Reader, State};

struct Item {
    message: String,
    number: usize,
    ordinal: usize,
    name: String,
}

pub(crate) struct Panel {
    items: Vec<Item>,
    selected: usize,
    status: String,
    busy: bool,
    token: Arc<()>,
}

impl State {
    pub(crate) fn open_attachments(&mut self) {
        if !self.mailbox_idle() {
            return;
        }
        let Some(reader) = &self.reader else { return };
        let mut items = Vec::new();
        for (i, m) in reader.detail.messages.iter().enumerate() {
            if let Some(body) = &m.body {
                for (ordinal, name) in body.attachment_names.iter().enumerate() {
                    items.push(Item {
                        message: m.id.clone(),
                        number: i + 1,
                        ordinal,
                        name: name.clone(),
                    });
                }
            }
        }
        let status = if items.is_empty() {
            "No cached attachments in this thread"
        } else if reader.detail.messages.iter().any(|m| m.body.is_none()) {
            "Only cached messages are shown"
        } else {
            "↑ ↓ or j k to select"
        };
        self.engine.reset();
        self.attachments = Some(Panel {
            items,
            selected: 0,
            status: status.into(),
            busy: false,
            token: Arc::new(()),
        });
    }

    pub(crate) fn attachment_request(&self) -> Option<(PathBuf, String, usize, String)> {
        let p = self.attachments.as_ref()?;
        let item = p.items.get(p.selected)?;
        let m = self
            .reader
            .as_ref()?
            .detail
            .messages
            .iter()
            .find(|m| m.id == item.message)?;
        if m.body.as_ref()?.attachment_names.get(item.ordinal)? != &item.name {
            return None;
        }
        let (owner, id) = crate::unified::split(&item.message);
        Some((
            self.mailbox_path(owner)?.clone(),
            id.into(),
            item.ordinal,
            item.name.clone(),
        ))
    }

    pub(crate) fn attachment_key(&mut self, key: Key, repeat: bool) {
        if !key.mods().is_none() {
            return;
        }
        let Some(p) = self.attachments.as_mut() else {
            return;
        };
        if key.code() == Code::Esc {
            self.attachments = None;
            return;
        }
        if p.items.is_empty() || p.busy {
            return;
        }
        match key.code() {
            Code::Up | Code::Char('k') => p.select(p.selected.saturating_sub(1)),
            Code::Down | Code::Char('j') => p.select((p.selected + 1).min(p.items.len() - 1)),
            Code::Enter | Code::Space if !repeat => self.run_attachment(true),
            Code::Char('s') if !repeat => self.run_attachment(false),
            _ => {}
        }
    }

    fn run_attachment(&mut self, preview: bool) {
        let request = self.attachment_request();
        let Some(panel) = self.attachments.as_mut() else {
            return;
        };
        if panel.busy || panel.items.is_empty() {
            return;
        }
        let (Some((path, id, index, name)), Some(handle)) = (request, self.unread_handle.clone())
        else {
            panel.status = "Attachment unavailable. Reopen this thread.".into();
            return;
        };
        panel.busy = true;
        panel.status = if preview {
            "Preparing preview…"
        } else {
            "Saving…"
        }
        .into();
        let token = Arc::downgrade(&panel.token);
        if std::thread::Builder::new()
            .name("attachment".into())
            .spawn(move || {
                let bytes = Store::open_readonly(&path)
                    .ok()
                    .and_then(|store| store.get_raw(&id).ok().flatten())
                    .and_then(|raw| mail_core::mime::attachment_bytes(&raw, index, &name));
                if preview && token.upgrade().is_none() {
                    return;
                }
                let status = match bytes {
                    None => "Could not read the cached attachment".into(),
                    Some(bytes) if preview => quick_look(&name, &bytes, &token).into(),
                    Some(bytes) => {
                        match dirs::download_dir().and_then(|dir| save(&dir, &name, &bytes).ok()) {
                            Some(filename) => format!("Saved to Downloads · {filename}"),
                            None => "Could not save to Downloads".into(),
                        }
                    }
                };
                handle.update_if(move |s, _| {
                    let Some(p) = s.attachments.as_mut() else {
                        return false;
                    };
                    if !token.ptr_eq(&Arc::downgrade(&p.token)) {
                        return false;
                    }
                    p.busy = false;
                    p.status = status;
                    true
                });
            })
            .is_err()
        {
            panel.busy = false;
            panel.status = "Could not start attachment worker".into();
        }
    }
}

pub(crate) fn safe_name(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| match c {
            '/'
            | '\\'
            | ':'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{2028}'
            | '\u{2029}' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let clean = clean.trim_matches(|c: char| c == '.' || c.is_whitespace());
    if clean.is_empty() || clean == "(unnamed)" {
        return "attachment".into();
    }
    if clean.len() <= 200 {
        return clean.into();
    }
    let ext = clean
        .rfind('.')
        .filter(|&i| clean.len() - i <= 24)
        .map_or("", |i| &clean[i..]);
    format!("{}{}", &clean[..clean.floor_char_boundary(176)], ext)
}

fn staged(dir: &Path, data: &[u8]) -> io::Result<NamedTempFile> {
    let mut tmp = NamedTempFile::new_in(dir)?;
    let value = format!("0081;{:x};rune-mail;", chrono::Utc::now().timestamp());
    // Set quarantine on the open descriptor before publishing any mail bytes.
    let result = unsafe {
        libc::fsetxattr(
            tmp.as_raw_fd(),
            c"com.apple.quarantine".as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
            0,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    tmp.write_all(data)?;
    tmp.flush()?;
    Ok(tmp)
}

fn save(dir: &Path, name: &str, data: &[u8]) -> io::Result<String> {
    let name = safe_name(name);
    let mut tmp = staged(dir, data)?;
    let (stem, ext) = name.split_at(name.rfind('.').unwrap_or(name.len()));
    for n in 1..=999 {
        let candidate = if n == 1 {
            name.clone()
        } else {
            format!("{stem} ({n}){ext}")
        };
        match tmp.persist_noclobber(dir.join(&candidate)) {
            Ok(_) => return Ok(candidate),
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => tmp = e.file,
            Err(e) => return Err(e.error),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

fn preview_file(name: &str, data: &[u8]) -> Option<&'static str> {
    match name.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
        "pdf" if data.starts_with(b"%PDF-") => Some("Preview.pdf"),
        "png" if data.starts_with(b"\x89PNG\r\n\x1a\n") => Some("Preview.png"),
        "jpg" | "jpeg" if data.starts_with(&[255, 216, 255]) => Some("Preview.jpg"),
        "txt" if std::str::from_utf8(data).is_ok() && !data.contains(&0) => Some("Preview.txt"),
        _ => None,
    }
}

fn quick_look(name: &str, data: &[u8], token: &std::sync::Weak<()>) -> &'static str {
    let Some(file) = preview_file(name, data) else {
        return "Preview unavailable for this file. Press s to save.";
    };
    let run = || -> io::Result<bool> {
        let dir = tempfile::Builder::new()
            .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .tempdir()?;
        let path = dir.path().join(file);
        staged(dir.path(), data)?.persist_noclobber(&path)?;
        if token.upgrade().is_none() {
            return Ok(false);
        }
        let mut child = Command::new("/usr/bin/qlmanage")
            .arg("-p")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(status.success());
            }
            if token.upgrade().is_none() {
                let _ = child.kill();
                child.wait()?;
                return Ok(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    };
    if matches!(run(), Ok(true)) {
        "Preview closed"
    } else {
        "Quick Look unavailable. Press s to save."
    }
}

pub(crate) fn button(reader: &Reader, t: &Theme) -> Option<El> {
    let count: usize = reader
        .detail
        .messages
        .iter()
        .filter_map(|m| m.body.as_ref())
        .map(|b| b.attachment_names.len())
        .sum();
    (count > 0).then(|| {
        row()
            .key("attachments")
            .role("button")
            .label("Attachments")
            .px(6.)
            .py(2.)
            .radius(5.)
            .fill(t.text.alpha(0.06))
            .hover(t.text.alpha(0.12))
            .child(
                text(format!("Attachments ({count})"))
                    .font(type_::LABEL)
                    .color(t.text),
            )
            .on_press(|s: &mut State, _: &mut Tx| s.open_attachments())
    })
}

impl Panel {
    fn select(&mut self, index: usize) {
        if index != self.selected {
            self.selected = index;
            self.status = "↑ ↓ or j k to select".into();
        }
    }

    pub(crate) fn view(&self, t: &Theme, top: f32, height: f32, width: f32) -> El {
        let rows = (((height - 156.) / 32.) as usize).clamp(1, 8);
        let start = (self.selected / rows) * rows;
        let mut dialog = col()
            .key("attachment-dialog")
            .role("dialog")
            .label("Attachments")
            .modal(true, |s: &mut State| s.attachments = None)
            .w((width - 24.).clamp(200., 500.))
            .padding(16.)
            .gap(6.)
            .fill(t.card)
            .radius(10.)
            .border(1., t.card_border)
            .child(
                text(format!("Attachments ({})", self.items.len()))
                    .font(type_::TITLE)
                    .color(t.text),
            );
        for (i, item) in self.items.iter().enumerate().skip(start).take(rows) {
            dialog = dialog.child(
                row()
                    .key(format!("attachment-{i}"))
                    .role("button")
                    .w_full()
                    .h(26.)
                    .center_y()
                    .px(6.)
                    .gap(8.)
                    .radius(4.)
                    .fill(if i == self.selected {
                        t.text.alpha(0.12)
                    } else {
                        t.card
                    })
                    .hover(t.text.alpha(0.08))
                    .child(
                        text(format!("{} · Message {}", i + 1, item.number))
                            .font(type_::LABEL)
                            .color(t.text_secondary),
                    )
                    .child(
                        text(safe_name(&item.name))
                            .font(type_::BODY)
                            .color(t.text)
                            .truncate(),
                    )
                    .on_press(move |s: &mut State, _: &mut Tx| {
                        if let Some(p) = &mut s.attachments
                            && !p.busy
                            && i < p.items.len()
                        {
                            p.select(i)
                        }
                    }),
            );
        }
        let mut controls = row().gap(8.);
        let button = |label: &'static str, code: Code| {
            row()
                .key(format!("attachment-{label}"))
                .role("button")
                .label(label)
                .h(28.)
                .center_y()
                .px(8.)
                .radius(6.)
                .fill(t.text.alpha(0.06))
                .hover(t.text.alpha(0.12))
                .child(text(label).font(type_::LABEL).color(t.text))
                .on_press(move |s: &mut State, _: &mut Tx| {
                    s.attachment_key(Key::plain(code), false)
                })
        };
        if !self.items.is_empty() && !self.busy {
            controls = controls
                .child(button("Preview ↵", Code::Enter))
                .child(button("Save · s", Code::Char('s')));
            if self.items.len() > rows {
                controls = controls
                    .child(button("↑", Code::Up))
                    .child(button("↓", Code::Down));
            }
        }
        controls = controls.child(button("Close · Esc", Code::Esc));
        dialog = dialog
            .child(
                text(self.status.clone())
                    .key("attachment-status")
                    .font(type_::LABEL)
                    .color(t.text_secondary)
                    .truncate(),
            )
            .child(controls);
        el().key("attachment-scrim")
            .pin(Some(0.), Some(0.), Some(0.), Some(0.))
            .pt(top)
            .center()
            .fill(Color::BLACK.alpha(0.35))
            .child(dialog)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Keys, Sync};

    #[test]
    fn filenames_stay_visible_and_inside_downloads() {
        for name in [
            "..",
            "...",
            "",
            " .env",
            "/tmp/file",
            "../\\x:foo\n\0",
            "doc\u{202e}exe.txt",
        ] {
            let safe = safe_name(name);
            assert!(!safe.is_empty() && !safe.starts_with('.'));
            assert!(!safe.contains(['/', '\\', ':', '\u{202e}']));
            assert!(!safe.contains(char::is_control));
        }
        let name = safe_name(&format!("{}.pdf", "💌".repeat(200)));
        assert!(name.len() <= 200 && name.ends_with(".pdf"));
    }

    #[test]
    fn saves_are_private_quarantined_and_never_follow_links() {
        use std::{
            fs,
            os::unix::fs::{PermissionsExt, symlink},
        };
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("existing"), b"keep").unwrap();
        symlink(root.join("existing"), root.join("a.pdf")).unwrap();
        let first = save(root, "a.pdf", b"new").unwrap();
        assert_eq!(first, "a (2).pdf");
        assert_eq!(save(root, "a.pdf", b"second").unwrap(), "a (3).pdf");
        assert_eq!(fs::read(root.join("existing")).unwrap(), b"keep");
        assert_eq!(fs::read(root.join(&first)).unwrap(), b"new");
        let file = fs::File::open(root.join(first)).unwrap();
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o177, 0);
        let size = unsafe {
            libc::fgetxattr(
                file.as_raw_fd(),
                c"com.apple.quarantine".as_ptr(),
                std::ptr::null_mut(),
                0,
                0,
                0,
            )
        };
        assert!(size > 0);
        assert_eq!(fs::read_dir(root).unwrap().count(), 4);
    }

    #[test]
    fn previews_require_matching_content_and_fixed_paths() {
        assert_eq!(
            preview_file("../../evil.PDF", b"%PDF-1.6"),
            Some("Preview.pdf")
        );
        assert_eq!(
            preview_file("a.png", b"\x89PNG\r\n\x1a\n"),
            Some("Preview.png")
        );
        assert_eq!(
            preview_file("a.jpeg", &[255, 216, 255]),
            Some("Preview.jpg")
        );
        assert_eq!(preview_file("a.txt", b"hello"), Some("Preview.txt"));
        assert_eq!(preview_file("evil.pdf", b"<html>"), None);
        assert_eq!(preview_file("evil.command", b"%PDF-1.6"), None);
        assert_eq!(preview_file("evil.txt", &[0, 255]), None);
    }

    #[test]
    fn picker_is_modal_and_rejects_stale_items_in_both_presets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        crate::fixture::generate(&path, 4, 1_750_000_000_000).unwrap();
        for preset in ["vim", "gmail"] {
            let keys = Keys::from_toml(&format!("preset = \"{preset}\""));
            assert!(keys.error.is_none());
            let mut s = State::new(
                Some(Store::open_readonly(&path).unwrap()),
                None,
                Sync::Local,
                keys,
            );
            s.db_path = Some(path.clone());
            s.apply_action(keymap::Action::OpenThread, 1, false);
            let cursor = s.reader.as_ref().unwrap().cursor;
            s.handle_key(Key::char('A'), 1000, false);
            assert!(s.attachments.as_ref().unwrap().items.is_empty());
            s.handle_key(Key::plain(Code::Esc), 1100, false);
            let body = s.reader.as_mut().unwrap().detail.messages[0]
                .body
                .as_mut()
                .unwrap();
            body.attachment_names = vec!["same".into(), "same".into()];
            s.handle_key(Key::char('A'), 1200, false);
            assert_eq!(s.attachment_request().unwrap().2, 0);
            s.attachments.as_mut().unwrap().status = "Saved".into();
            let id = s.reader_thread_id().unwrap().to_string();
            s.click_thread("t00001");
            assert_eq!(s.reader_thread_id(), Some(id.as_str()));
            s.handle_key(Key::char('j'), 1300, false);
            assert_ne!(s.attachments.as_ref().unwrap().status, "Saved");
            assert_eq!(s.attachment_request().unwrap().2, 1);
            s.reader.as_mut().unwrap().detail.messages[0].body = None;
            assert!(s.attachment_request().is_none());
            s.handle_key(Key::plain(Code::Esc), 1400, false);
            assert!(s.attachments.is_none());
            assert_eq!(s.reader.as_ref().unwrap().cursor, cursor);
        }
    }
}
