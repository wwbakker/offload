//! The files of projects, kept by what is in them, so that each is sent once.

use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crate::{
    keep,
    wire::{Content, Entry},
};

/// The most that is kept, in bytes.
const MOST: u64 = 2 * 1024 * 1024 * 1024;
/// What was asked for this lately can be about to be used.
const IN_USE: Duration = Duration::from_secs(60 * 60);
/// The time of every file a build reads: when it was last written is no reason to build again.
const BUILD_TIME: Duration = Duration::from_secs(946_684_800);

#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn at(dir: PathBuf) -> io::Result<Self> {
        fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    fn path(&self, hash: &str) -> io::Result<PathBuf> {
        // It names a file here, and a caller said it.
        if hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            Ok(self.dir.join(&hash[..2]).join(&hash[2..]))
        } else {
            Err(io::Error::new(io::ErrorKind::InvalidInput, "that is no hash"))
        }
    }

    /// Whether a file is here. One that is is not thrown away for a while.
    pub fn has(&self, hash: &str) -> io::Result<bool> {
        match File::options().append(true).open(self.path(hash)?) {
            Ok(file) => file.set_modified(SystemTime::now()).map(|()| true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Keep what `content` gives. Answers its hash, which is made here: a caller is not believed on it.
    pub fn add(&self, content: &mut impl Read) -> io::Result<String> {
        let mut file = tempfile::NamedTempFile::new_in(&self.dir)?;
        let hash = copy_hashed(content, &mut file)?;
        let path = self.path(&hash)?;
        path.parent().map_or(Ok(()), fs::create_dir_all)?;
        file.persist(&path)?;
        Ok(hash)
    }

    /// Lay the files out in a new folder, as the project has them.
    pub fn lay_out(&self, entries: &[&Entry], dir: &Path) -> io::Result<()> {
        fs::create_dir_all(dir)?;
        let mut folders: BTreeSet<&Path> = BTreeSet::new();
        for entry in entries {
            let Content::File { hash } = &entry.content else { continue };
            let to = dir.join(&entry.path);
            if let Some(folder) = entry.path.parent().filter(|folder| folders.insert(folder)) {
                fs::create_dir_all(dir.join(folder))?;
            }
            if to.symlink_metadata().is_ok() {
                return Err(io::Error::new(io::ErrorKind::AlreadyExists, "a file is there twice"));
            }
            fs::copy(self.path(hash)?, &to)?;
            fs::File::options().append(true).open(&to)?.set_modified(UNIX_EPOCH + BUILD_TIME)?;
            fs::set_permissions(&to, fs::Permissions::from_mode(entry.mode & 0o777))?;
        }
        // Last, so that no file is ever written through one.
        for entry in entries {
            let Content::Link { target } = &entry.content else { continue };
            let to = dir.join(&entry.path);
            to.parent().map_or(Ok(()), fs::create_dir_all)?;
            symlink(target, &to)?;
        }
        Ok(())
    }

    /// Throw away what was not used for the longest time, when there is too much.
    pub fn clean(&self) -> io::Result<()> {
        let now = SystemTime::now();
        let mut kept = Vec::new();
        for folder in fs::read_dir(&self.dir)?.flatten().filter(|entry| entry.path().is_dir()) {
            for file in fs::read_dir(folder.path())?.flatten() {
                let found = file.metadata()?;
                kept.push(keep::Kept { name: file.path(), size: found.len(), used: found.modified()? });
            }
        }
        for path in keep::too_much(kept, MOST, |used| now.duration_since(used).is_ok_and(|age| age > IN_USE))
        {
            fs::remove_file(path)?;
        }
        Ok(())
    }
}

fn copy_hashed(from: &mut impl Read, to: &mut impl Write) -> io::Result<String> {
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0; 256 * 1024];
    loop {
        let read = from.read(&mut buffer)?;
        if read == 0 {
            return Ok(hasher.finalize().to_hex().to_string());
        }
        hasher.update(&buffer[..read]);
        to.write_all(&buffer[..read])?;
    }
}

/// The hash a file has here.
pub fn hash_of(path: &Path) -> io::Result<String> {
    copy_hashed(&mut File::open(path)?, &mut io::sink())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, hash: &str, mode: u32) -> Entry {
        let content = Content::File { hash: hash.into() };
        Entry { path: path.into(), mode, modified: 5, included: false, content }
    }

    fn link(path: &str, target: &str) -> Entry {
        let content = Content::Link { target: target.into() };
        Entry { path: path.into(), mode: 0o777, modified: 5, included: false, content }
    }

    #[test]
    fn what_was_kept_is_laid_out_with_its_own_rights() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::at(dir.path().join("store")).unwrap();
        let hash = store.add(&mut b"content".as_slice()).unwrap();
        assert!(store.has(&hash).unwrap());
        assert!(!store.has(&"0".repeat(64)).unwrap());
        assert!(store.has("../../etc/passwd").is_err());

        let entries = [file("a/run", &hash, 0o755), file("same", &hash, 0o444), link("a/link", "run")];
        let to = dir.path().join("out");
        store.lay_out(&entries.each_ref(), &to).unwrap();
        assert_eq!(fs::read_to_string(to.join("a/link")).unwrap(), "content");
        let mode = |name: &str| fs::metadata(to.join(name)).unwrap().permissions().mode() & 0o777;
        assert_eq!([mode("a/run"), mode("same")], [0o755, 0o444]);
        assert_eq!(fs::metadata(to.join("same")).unwrap().modified().unwrap(), UNIX_EPOCH + BUILD_TIME);
        assert_eq!(hash_of(&to.join("same")).unwrap(), hash);
    }

    #[test]
    fn a_link_never_leads_a_file_out_of_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::at(dir.path().join("store")).unwrap();
        let hash = store.add(&mut b"x".as_slice()).unwrap();
        fs::create_dir(dir.path().join("elsewhere")).unwrap();
        let entries = [link("a", "../elsewhere"), file("a/b", &hash, 0o644)];
        assert!(store.lay_out(&entries.each_ref(), &dir.path().join("out")).is_err());
        assert!(!dir.path().join("elsewhere/b").exists());
    }
}
