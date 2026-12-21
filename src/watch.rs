//! Wakes the viewer as soon as a file in a watched directory is written or
//! renamed into place (inotify). Directories, not files, are watched so
//! editors that save by renaming a temporary file are seen too. Where inotify
//! is missing `fd` is None and the viewer only polls.

use std::ffi::OsString;
use std::os::fd::BorrowedFd;
use std::path::Path;
use std::time::SystemTime;

#[derive(Clone, Copy, Debug, Hash, PartialEq)]
pub struct Stamp {
    modified: SystemTime,
    len: u64,
}

impl Stamp {
    pub fn of(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        Some(Stamp {
            modified: meta.modified().ok()?,
            len: meta.len(),
        })
    }

    pub fn is_empty(self) -> bool {
        self.len == 0
    }
}

#[cfg(target_os = "linux")]
pub struct Watch {
    fd: Option<std::os::fd::OwnedFd>,
    wds: Vec<i32>,
}

#[cfg(target_os = "linux")]
impl Watch {
    pub fn new() -> Self {
        use rustix::fs::inotify;
        let fd = inotify::init(inotify::CreateFlags::CLOEXEC | inotify::CreateFlags::NONBLOCK).ok();
        Watch {
            fd,
            wds: Vec::new(),
        }
    }

    /// Replaces the watched directories.
    pub fn set(&mut self, dirs: &[&Path]) {
        use rustix::fs::inotify::{self, WatchFlags};
        let Some(fd) = &self.fd else {
            return;
        };
        for wd in self.wds.drain(..) {
            let _ = inotify::remove_watch(fd, wd);
        }
        // Only finished writes: a truncate-then-write save would otherwise be
        // seen empty for a moment.
        let flags = WatchFlags::CLOSE_WRITE | WatchFlags::MOVED_TO;
        for dir in dirs {
            if let Ok(wd) = inotify::add_watch(fd, *dir, flags)
                && !self.wds.contains(&wd)
            {
                self.wds.push(wd);
            }
        }
    }

    pub fn fd(&self) -> Option<BorrowedFd<'_>> {
        use std::os::fd::AsFd;
        self.fd.as_ref().map(|f| f.as_fd())
    }

    /// Consumes pending events; the names of the files they were for.
    pub fn drain(&mut self) -> Vec<OsString> {
        use std::ffi::OsStr;
        use std::mem::MaybeUninit;
        use std::os::unix::ffi::OsStrExt;
        let Some(fd) = &self.fd else {
            return Vec::new();
        };
        let mut buf = [MaybeUninit::<u8>::uninit(); 4096];
        let mut names = Vec::new();
        let mut reader = rustix::fs::inotify::Reader::new(fd, &mut buf);
        while let Ok(event) = reader.next() {
            let name = event.file_name();
            names.extend(name.map(|n| OsStr::from_bytes(n.to_bytes()).to_owned()));
        }
        names
    }
}

#[cfg(not(target_os = "linux"))]
pub struct Watch;

#[cfg(not(target_os = "linux"))]
impl Watch {
    pub fn new() -> Self {
        Watch
    }

    pub fn set(&mut self, _dirs: &[&Path]) {}

    pub fn fd(&self) -> Option<BorrowedFd<'_>> {
        None
    }

    pub fn drain(&mut self) -> Vec<OsString> {
        Vec::new()
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn sees_writes_and_renames() {
        let dir = std::env::temp_dir().join(format!("rex-markdown-watch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut w = Watch::new();
        w.set(&[&dir]);
        assert_eq!(w.drain(), [""; 0]);
        std::fs::write(dir.join("a.md"), "x").unwrap();
        assert_eq!(w.drain(), ["a.md"]);
        std::fs::write(dir.join("b.tmp"), "y").unwrap();
        w.drain();
        std::fs::rename(dir.join("b.tmp"), dir.join("a.md")).unwrap();
        assert_eq!(w.drain(), ["a.md"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
