//! What happened in a job, in a file that only grows: its events, its output and its results. Anybody can
//! read it from the start, while it is written and after.

use std::{
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
};

use crate::wire::{self, CHUNK, Event, Kind};

pub struct Journal {
    path: PathBuf,
    written: Mutex<Written>,
    grew: Condvar,
}

struct Written {
    file: File,
    length: u64,
    /// Nothing comes after what is there.
    closed: bool,
}

impl Journal {
    pub fn create(path: PathBuf) -> io::Result<Self> {
        let file = File::create_new(&path)?;
        Ok(Self::over(path, file, 0))
    }

    /// One that is there already, to read or to write its end.
    pub fn open(path: PathBuf) -> io::Result<Self> {
        let file = File::options().append(true).open(&path)?;
        let length = file.metadata()?.len();
        Ok(Self::over(path, file, length))
    }

    fn over(path: PathBuf, file: File, length: u64) -> Self {
        Self { path, written: Mutex::new(Written { file, length, closed: false }), grew: Condvar::new() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn written(&self) -> MutexGuard<'_, Written> {
        self.written.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn append(&self, kind: Kind, bytes: &[u8]) -> io::Result<()> {
        let mut frame = Vec::with_capacity(bytes.len() + 5);
        wire::write_frame(&mut frame, kind, bytes)?;
        let mut written = self.written();
        written.file.write_all(&frame)?;
        written.length += frame.len() as u64;
        drop(written);
        self.grew.notify_all();
        Ok(())
    }

    pub fn event(&self, event: &Event) -> io::Result<()> {
        self.append(Kind::Message, &serde_json::to_vec(event)?)
    }

    pub fn close(&self) {
        self.written().closed = true;
        self.grew.notify_all();
    }

    /// Send all there is and all that comes, until the journal is closed.
    pub fn follow(&self, output: &mut impl Write) -> io::Result<()> {
        let mut file = File::open(&self.path)?;
        let mut sent = 0;
        let mut buffer = vec![0; CHUNK];
        loop {
            let length = {
                let nothing_new = |written: &mut Written| written.length == sent && !written.closed;
                let written = self.grew.wait_while(self.written(), nothing_new);
                written.unwrap_or_else(PoisonError::into_inner).length
            };
            if length == sent {
                return output.flush();
            }
            while sent < length {
                let most = usize::try_from(length - sent).unwrap_or(CHUNK).min(CHUNK);
                let read = file.read(&mut buffer[..most])?;
                if read == 0 {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                output.write_all(&buffer[..read])?;
                sent += read as u64;
            }
            output.flush()?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Arc, thread, time::Duration};

    #[test]
    fn who_follows_gets_all_of_it_whenever_they_start() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Arc::new(Journal::create(dir.path().join("j")).unwrap());
        let follow = |journal: Arc<Journal>| {
            thread::spawn(move || {
                let mut seen = Vec::new();
                journal.follow(&mut seen).unwrap();
                seen
            })
        };
        let early = follow(journal.clone());
        for part in 0..50u8 {
            journal.append(Kind::Stdout, &[part; 1000]).unwrap();
        }
        let halfway = follow(journal.clone());
        thread::sleep(Duration::from_millis(20));
        journal.event(&Event::Started).unwrap();
        journal.close();
        let after = follow(journal.clone());
        let all = std::fs::read(journal.path()).unwrap();
        assert!([early, halfway, after].into_iter().all(|follower| follower.join().unwrap() == all));
    }
}
