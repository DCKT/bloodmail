//! Native file selection and background snapshots for the active composer.
use crate::{compose::Field, keys, state::State};
use mail_core::{
    Attachment, Draft,
    attachment::{MAX_BYTES, MAX_FILES},
    store::Store,
};
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSModalResponseOK, NSOpenPanel};

use std::{io::Read, os::unix::fs::OpenOptionsExt, path::PathBuf, sync::Arc};

type Selection = Result<Vec<Attachment>, &'static str>;
const WAIT: &str = "Wait for files to finish loading";
const READ_ERROR: &str = "Could not read every selected file. No files added.";
const LIMIT: &str = "Choose up to 100 files totaling at most 20 MiB.";

fn read_files(paths: Vec<PathBuf>, existing: &[Attachment]) -> Selection {
    if paths.len() + existing.len() > MAX_FILES {
        return Err(LIMIT);
    }
    let mut remaining = MAX_BYTES.saturating_sub(existing.iter().map(|a| a.bytes().len()).sum());
    let mut files = Vec::new();
    for path in paths {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or(READ_ERROR)?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(&path)
            .map_err(|_| READ_ERROR)?;
        let info = file.metadata().map_err(|_| READ_ERROR)?;
        if !info.is_file() {
            return Err(READ_ERROR);
        }
        if info.len() > remaining as u64 {
            return Err(LIMIT);
        }
        let mut data = Vec::with_capacity(info.len() as usize);
        file.take(remaining as u64 + 1)
            .read_to_end(&mut data)
            .map_err(|_| READ_ERROR)?;
        remaining = remaining.checked_sub(data.len()).ok_or(LIMIT)?;
        if data.len() as u64 != info.len() {
            return Err(READ_ERROR);
        }
        files.push(Attachment::new(name, data).map_err(|_| READ_ERROR)?);
    }
    Ok(files)
}

impl State {
    pub(crate) fn waiting_for_files(&mut self) -> bool {
        if self
            .writing
            .editor
            .as_ref()
            .is_some_and(|e| e.loading_files.is_some())
        {
            self.notice = Some(WAIT.into());
            return true;
        }
        false
    }

    pub(crate) fn pick_files(&mut self) {
        let Some(editor) = &mut self.writing.editor else {
            return;
        };
        if editor.held || editor.loading_files.is_some() || self.writing.decision.is_some() {
            return;
        }
        let (Some(mtm), Some(handle)) = (MainThreadMarker::new(), self.unread_handle.clone())
        else {
            return;
        };
        let Some(window) = NSApplication::sharedApplication(mtm).keyWindow() else {
            return;
        };
        let panel = NSOpenPanel::openPanel(mtm);
        panel.setAllowsMultipleSelection(true);
        panel.setCanChooseDirectories(false);
        panel.setCanChooseFiles(true);
        panel.setResolvesAliases(false);
        let token = Arc::new(());
        editor.loading_files = Some(token.clone());
        let existing = editor.draft.attachments.clone();
        let selection = panel.clone();
        let completion = block2::RcBlock::new(move |result| {
            let token = token.clone();
            if result != NSModalResponseOK {
                handle.update(move |s, _| {
                    s.files_ready(&token, Ok(vec![]));
                });
                return;
            }
            let paths = selection
                .URLs()
                .iter()
                .map(|url| url.to_file_path())
                .collect::<Option<Vec<_>>>();
            let existing = existing.clone();
            let update = handle.clone();
            let job = token.clone();
            if std::thread::Builder::new()
                .name("read-files".into())
                .spawn(move || {
                    let result = paths
                        .ok_or(READ_ERROR)
                        .and_then(|paths| read_files(paths, &existing));
                    update.update(move |s, tx| {
                        if s.files_ready(&job, result) {
                            keys::composer_changed(s, tx);
                        }
                    });
                })
                .is_err()
            {
                handle.update(move |s, _| {
                    s.files_ready(&token, Err(READ_ERROR));
                });
            }
        });
        panel.beginSheetModalForWindow_completionHandler(&window, &completion);
    }

    fn files_ready(&mut self, token: &Arc<()>, files: Selection) -> bool {
        let Some(editor) = self.writing.editor.as_mut() else {
            return false;
        };
        if !editor
            .loading_files
            .as_ref()
            .is_some_and(|job| Arc::ptr_eq(token, job))
        {
            return false;
        }
        editor.loading_files = None;
        if self.notice.as_deref() == Some(WAIT) {
            self.notice = None;
        }
        match files {
            Ok(files) if !files.is_empty() && !editor.held => {
                editor.draft.attachments.extend(files);
                self.notice = None;
                return true;
            }
            Err(error) => self.notice = Some(error.into()),
            _ => {}
        }
        false
    }

    pub(crate) fn remove_file(&mut self, index: usize) {
        if let Some(editor) = &mut self.writing.editor
            && !editor.held
            && self.writing.decision.is_none()
            && editor.loading_files.is_none()
            && index < editor.draft.attachments.len()
        {
            editor.draft.attachments.remove(index);
            self.composer_changed(0);
            self.save_composer();
        }
    }

    pub(crate) fn forward_with_files(
        &mut self,
        owner: Option<&str>,
        id: String,
        names: Vec<String>,
        mut draft: Draft,
    ) {
        let error = "Could not load all original files. Forward was cancelled.";
        let (Some(path), Some(handle)) = (
            self.mailbox_path(owner).cloned(),
            self.unread_handle.clone(),
        ) else {
            self.notice = Some(error.into());
            return;
        };
        let owner = owner.map(str::to_owned);
        let token = Arc::new(());
        self.writing.forwarding = Some(token.clone());
        self.notice = Some("Loading original attachments…".into());
        if std::thread::Builder::new()
            .name("forward-files".into())
            .spawn(move || {
                let result = Store::open_readonly(&path)
                    .ok()
                    .and_then(|store| store.get_raw(&id).ok().flatten())
                    .and_then(|raw| mail_core::mime::forward_attachments(&raw, &names).ok());
                handle.update(move |s, tx| {
                    if !s
                        .writing
                        .forwarding
                        .as_ref()
                        .is_some_and(|job| Arc::ptr_eq(job, &token))
                    {
                        return;
                    }
                    s.writing.forwarding = None;
                    if !s.mailbox_idle() || s.mailbox_path(owner.as_deref()) != Some(&path) {
                        return;
                    }
                    let Some(files) = result else {
                        s.notice = Some(error.into());
                        return;
                    };
                    draft.attachments = files;
                    if s.set_writing_owner(owner) {
                        s.notice = None;
                        let effects = s.begin_composer(draft, Field::To, true);
                        keys::apply(s, effects, tx);
                    }
                });
            })
            .is_err()
        {
            self.writing.forwarding = None;
            self.notice = Some(error.into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        palette::{Source, Target},
        state::{Keys, Sync},
    };
    use keymap::Action;

    #[test]
    fn bounded_immutable_snapshot_rejects_bad_batches() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("a.txt");
        std::fs::write(&file, b"snapshot").unwrap();
        let files = read_files(vec![file.clone(), file.clone()], &[]).unwrap();
        std::fs::write(&file, b"changed").unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].bytes(), b"snapshot");
        assert_eq!(files[1].bytes(), b"snapshot");
        assert!(read_files(vec![file.clone(), d.path().into()], &[]).is_err());
        assert_eq!(
            read_files(vec![file.clone(); MAX_FILES], &files).unwrap_err(),
            LIMIT
        );
        std::fs::File::create(&file)
            .unwrap()
            .set_len(MAX_BYTES as u64)
            .unwrap();
        assert_eq!(read_files(vec![file.clone()], &files).unwrap_err(), LIMIT);
        let link = d.path().join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(read_files(vec![link], &[]).is_err());
        std::fs::remove_file(&file).unwrap();
        assert!(read_files(vec![file], &[]).is_err());
        assert_eq!(files[0].bytes(), b"snapshot");
    }

    #[test]
    fn stale_picker_results_are_ignored_and_palette_removes_by_index() {
        let mut s = State::new(None, None, Sync::Local, Keys::defaults());
        s.compose(Action::Compose);
        let token = Arc::new(());
        s.writing.editor.as_mut().unwrap().loading_files = Some(token.clone());
        s.send_composer();
        assert_eq!(s.notice.as_deref(), Some(WAIT));
        s.close_composer();
        assert!(s.writing.editor.is_some());
        assert_eq!(s.notice.as_deref(), Some(WAIT));
        assert!(!s.files_ready(&token, Ok(vec![])));
        assert!(s.notice.is_none());
        s.writing.editor.as_mut().unwrap().loading_files = Some(token.clone());
        let files = vec![
            Attachment::new("x", vec![1]).unwrap(),
            Attachment::new("x", vec![2]).unwrap(),
        ];
        assert!(!s.files_ready(&Arc::new(()), Ok(files.clone())));
        assert!(
            s.writing
                .editor
                .as_ref()
                .unwrap()
                .draft
                .attachments
                .is_empty()
        );
        assert!(s.files_ready(&token, Ok(files)));
        s.open_palette(Source::Palette);
        s.choose_completion_target(Target::RemoveFile(0));
        let editor = s.writing.editor.as_mut().unwrap();
        assert_eq!(editor.draft.attachments.len(), 1);
        assert_eq!(editor.draft.attachments[0].bytes(), [2]);
        editor.loading_files = Some(token.clone());
        assert!(!s.files_ready(&token, Err(READ_ERROR)));
        assert_eq!(
            s.writing.editor.as_ref().unwrap().draft.attachments.len(),
            1
        );
    }
}
