use std::fs;
use std::io::{Error, ErrorKind, Result, Write};
use std::path::{Path, PathBuf};

use mail_core::store::Store;
use sha2::{Digest, Sha256};

#[derive(Clone, Debug)]
pub(crate) struct Catalog {
    primary: PathBuf,
    directory: PathBuf,
}

#[derive(Clone)]
pub(crate) struct Mailbox {
    pub owner: String,
    pub path: PathBuf,
}

impl Catalog {
    pub fn new(primary: PathBuf) -> Self {
        let mut directory = primary.as_os_str().to_owned();
        directory.push(".accounts");
        Self {
            primary,
            directory: directory.into(),
        }
    }

    pub fn primary(&self) -> &Path {
        &self.primary
    }

    pub fn additional(&self, owner: &str) -> PathBuf {
        let digest = Sha256::digest(owner.to_ascii_lowercase().as_bytes());
        let mut name = String::with_capacity(67);
        for byte in digest {
            use std::fmt::Write as _;
            write!(name, "{byte:02x}").expect("writing to a String");
        }
        name.push_str(".db");
        self.directory.join(name)
    }

    pub fn mailboxes(&self) -> Result<Vec<Mailbox>> {
        let mut mailboxes = Vec::new();
        if let Ok(Some(owner)) = owner_at(&self.primary) {
            mailboxes.push(Mailbox {
                owner,
                path: self.primary.clone(),
            });
        }
        let entries = match fs::read_dir(&self.directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(mailboxes),
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            let name = entry.file_name();
            if !entry.file_type()?.is_file()
                || !name.to_str().is_some_and(|name| {
                    name.strip_suffix(".db").is_some_and(|stem| {
                        stem.len() == 64 && stem.bytes().all(|byte| byte.is_ascii_hexdigit())
                    })
                })
            {
                continue;
            }
            if let Ok(Some(owner)) = owner_at(&path)
                && self.additional(&owner) == path
                && !mailboxes
                    .iter()
                    .any(|entry| entry.owner.eq_ignore_ascii_case(&owner))
            {
                mailboxes.push(Mailbox { owner, path });
            }
        }
        mailboxes.sort_by_key(|entry| entry.owner.to_ascii_lowercase());
        Ok(mailboxes)
    }

    pub fn selected(&self, mailboxes: &[Mailbox]) -> Result<Option<Mailbox>> {
        match fs::read_to_string(self.directory.join("active")) {
            Ok(owner) => find(mailboxes, &owner)
                .cloned()
                .map(Some)
                .ok_or_else(|| Error::new(ErrorKind::InvalidData, "Unknown active account")),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(mailboxes
                .iter()
                .find(|entry| entry.path == self.primary)
                .cloned()),
            Err(error) => Err(error),
        }
    }

    pub fn lock(&self) -> Result<fs::File> {
        fs::create_dir_all(&self.directory)?;
        let lock = fs::File::options()
            .create(true)
            .append(true)
            .open(self.directory.join("change.lock"))?;
        lock.try_lock().map_err(|error| match error {
            fs::TryLockError::Error(error) => error,
            fs::TryLockError::WouldBlock => ErrorKind::WouldBlock.into(),
        })?;
        Ok(lock)
    }

    pub fn select(&self, owner: &str) -> Result<()> {
        fs::create_dir_all(&self.directory)?;
        let mut tmp = tempfile::NamedTempFile::new_in(&self.directory)?;
        tmp.write_all(owner.as_bytes())?;
        tmp.as_file().sync_all()?;
        tmp.persist(self.directory.join("active"))?;
        Ok(())
    }
}

pub(crate) fn find<'a>(mailboxes: &'a [Mailbox], owner: &str) -> Option<&'a Mailbox> {
    mailboxes
        .iter()
        .find(|entry| entry.owner.eq_ignore_ascii_case(owner))
}

fn owner_at(path: &Path) -> Result<Option<String>> {
    if !path.try_exists()? {
        return Ok(None);
    }
    let store = Store::open_readonly(path).map_err(Error::other)?;
    // Very old caches may need migration before reading their ownership.
    if store.schema_version().map_err(Error::other)? == 0 {
        return Ok(None);
    }
    store.account().map_err(Error::other)
}
