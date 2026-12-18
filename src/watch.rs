//! Wakes the viewer as soon as a file in a watched directory is written or
//! renamed into place (inotify). Directories, not files, are watched so
//! editors that save by renaming a temporary file are seen too. Where inotify
//! is missing `fd` is None and the viewer only polls.

use std::os::fd::BorrowedFd;
use std::path::Path;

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

    /// Consumes pending events; true if there were any.
    pub fn drain(&mut self) -> bool {
        use std::mem::MaybeUninit;
        let Some(fd) = &self.fd else {
            return false;
        };
        let mut buf = [MaybeUninit::<u8>::uninit(); 4096];
        let mut any = false;
        let mut reader = rustix::fs::inotify::Reader::new(fd, &mut buf);
        while reader.next().is_ok() {
            any = true;
        }
        any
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

    pub fn drain(&mut self) -> bool {
        false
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
        assert!(!w.drain());
        std::fs::write(dir.join("a.md"), "x").unwrap();
        assert!(w.drain());
        std::fs::write(dir.join("b.tmp"), "y").unwrap();
        w.drain();
        std::fs::rename(dir.join("b.tmp"), dir.join("a.md")).unwrap();
        assert!(w.drain());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
