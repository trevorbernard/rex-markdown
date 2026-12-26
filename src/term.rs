use std::backtrace::{Backtrace, BacktraceStatus};
use std::ffi::{CStr, OsStr};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::BorrowedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::termios::{self, OptionalActions, Termios};

use crate::canvas::Rgb;
use crate::kitty::ImageId;

static TERMINATED: AtomicBool = AtomicBool::new(false);
static PANIC: Mutex<Option<String>> = Mutex::new(None);

const ENTER: &[u8] = b"\x1b[?1049h\x1b[?25l\x1b[?1003h\x1b[?1006h\x1b[?1004h\x1b[2J";
const LEAVE: &[u8] = b"\x1b[?1004l\x1b[?1006l\x1b[?1003l\x1b[?25h\x1b[?1049l";

const ESC_WAIT: Duration = Duration::from_millis(10);

pub fn keep_panics() {
    std::panic::set_hook(Box::new(|info| {
        let trace = Backtrace::capture();
        let report = match trace.status() {
            BacktraceStatus::Captured => format!("{info}\n{trace}"),
            _ => info.to_string(),
        };
        *PANIC.lock().unwrap_or_else(PoisonError::into_inner) = Some(report);
    }));
}

/// A SIGHUP or SIGTERM has arrived since `Tty::wake_on_signals`.
pub fn terminated() -> bool {
    TERMINATED.load(Ordering::Relaxed)
}

pub struct Tty {
    pub file: File,
    saved: Option<Termios>,
    entered: bool,
}

#[derive(Clone, Copy, PartialEq)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
    pub cw: u16,
    pub ch: u16,
}

/// The terminal's own device (`/dev/ttysNNN`), from whichever standard stream
/// is attached to it. macOS `poll` rejects `/dev/tty` itself (POLLNVAL), so
/// input would never be seen there; elsewhere `/dev/tty` is fine.
fn device() -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    (0..3).find_map(|fd| {
        let mut buf = [0u8; 1024];
        // SAFETY: `buf` is writable for the length given; `ttyname_r` fails
        // cleanly on a descriptor that is closed or not a terminal.
        let rc = unsafe { libc::ttyname_r(fd, buf.as_mut_ptr().cast(), buf.len()) };
        let name = CStr::from_bytes_until_nul(&buf).ok()?;
        (rc == 0).then(|| PathBuf::from(OsStr::from_bytes(name.to_bytes())))
    })
}

impl Tty {
    pub fn open() -> io::Result<Self> {
        let open = |path: &Path| OpenOptions::new().read(true).write(true).open(path);
        let file = match device().map(|p| open(&p)) {
            Some(Ok(f)) => f,
            _ => open(Path::new("/dev/tty"))?,
        };
        let saved = termios::tcgetattr(&file)?;
        let mut raw = saved.clone();
        raw.make_raw();
        termios::tcsetattr(&file, OptionalActions::Flush, &raw)?;
        Ok(Tty {
            file,
            saved: Some(saved),
            entered: false,
        })
    }

    pub fn enter(&mut self) -> io::Result<()> {
        self.entered = true;
        self.file.write_all(ENTER)?;
        self.file.flush()
    }

    #[cfg(test)]
    pub fn fake() -> Self {
        use std::sync::atomic::AtomicUsize;
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("rex-markdown-tty-{}-{n}", std::process::id());
        let path = std::env::temp_dir().join(name);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("temp file opens");
        std::fs::remove_file(&path).expect("temp file unlinks");
        Tty {
            file,
            saved: None,
            entered: false,
        }
    }

    #[cfg(test)]
    pub fn take_output(&mut self) -> Vec<u8> {
        use std::io::Seek;
        let mut out = Vec::new();
        self.file.rewind().unwrap();
        self.file.read_to_end(&mut out).unwrap();
        self.file.set_len(0).unwrap();
        self.file.rewind().unwrap();
        out
    }

    /// Cell size comes from the pixel fields of TIOCGWINSZ, else `fallback`
    /// (from a CSI 16 t reply), else a guess.
    pub fn size(&self, fallback: Option<(u16, u16)>) -> Size {
        let ws = termios::tcgetwinsize(&self.file).ok();
        let (cols, rows, xp, yp) = ws
            .map(|w| (w.ws_col.max(1), w.ws_row.max(2), w.ws_xpixel, w.ws_ypixel))
            .unwrap_or((80, 24, 0, 0));
        let (cw, ch) = if xp > 0 && yp > 0 {
            (xp / cols, yp / rows)
        } else {
            fallback.unwrap_or((8, 16))
        };
        Size {
            cols,
            rows,
            cw: cw.max(1),
            ch: ch.max(1),
        }
    }

    /// `size`, but in Rex waits up to 1s past the placeholder (80×24 of 8×16px
    /// cells) a new pane has until the client sends its real size, so the first
    /// layout isn't a tiny page.
    pub fn settled_size(&self, fallback: Option<(u16, u16)>) -> Size {
        const PLACEHOLDER: Size = Size {
            cols: 80,
            rows: 24,
            cw: 8,
            ch: 16,
        };
        let in_rex = std::env::var_os("REX_BLOCK").is_some();
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            let size = self.size(fallback);
            if !in_rex || size != PLACEHOLDER || Instant::now() >= deadline {
                return size;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Installs handlers without SA_RESTART, so a signal interrupts `wait`:
    /// SIGWINCH for resizes, and SIGHUP/SIGTERM (a closed pane, a kill), which
    /// set `terminated` so the viewer can clean up instead of dying in place.
    pub fn wake_on_signals(&self) {
        extern "C" fn noop(_: libc::c_int) {}
        extern "C" fn term(_: libc::c_int) {
            TERMINATED.store(true, Ordering::Relaxed);
        }
        // SAFETY: the handlers do nothing or store to an atomic, so they are
        // async-signal-safe.
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            libc::sigemptyset(&mut sa.sa_mask);
            sa.sa_sigaction = noop as extern "C" fn(libc::c_int) as libc::sighandler_t;
            libc::sigaction(libc::SIGWINCH, &sa, std::ptr::null_mut());
            sa.sa_sigaction = term as extern "C" fn(libc::c_int) as libc::sighandler_t;
            libc::sigaction(libc::SIGHUP, &sa, std::ptr::null_mut());
            libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
        }
    }

    pub fn wait(&self, timeout: Duration) -> bool {
        self.wait_with(timeout, []).0
    }

    /// Waits for input on the tty or on any of `others`; reports which are
    /// readable (the tty, then each of `others`).
    pub fn wait_with<const N: usize>(
        &self,
        timeout: Duration,
        others: [Option<BorrowedFd<'_>>; N],
    ) -> (bool, [bool; N]) {
        let ts = Timespec {
            tv_sec: timeout.as_secs() as _,
            tv_nsec: timeout.subsec_nanos() as _,
        };
        let mut fds = vec![PollFd::new(&self.file, PollFlags::IN)];
        let slots = others.each_ref().map(|fd| {
            fd.as_ref().map(|fd| {
                fds.push(PollFd::new(fd, PollFlags::IN));
                fds.len() - 1
            })
        });
        let ok = matches!(poll(&mut fds, Some(&ts)), Ok(n) if n > 0);
        let ready = |i: usize| ok && fds[i].revents().contains(PollFlags::IN);
        (ready(0), slots.map(|s| s.is_some_and(ready)))
    }

    pub fn read_events(&mut self, pending: &mut Vec<u8>) -> io::Result<Vec<Event>> {
        self.read_some(pending)?;
        while cut_short(pending) && self.wait(ESC_WAIT) {
            self.read_some(pending)?;
        }
        Ok(parse_events(pending))
    }

    fn read_some(&mut self, buf: &mut Vec<u8>) -> io::Result<()> {
        let mut tmp = [0u8; 4096];
        let n = self.file.read(&mut tmp)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        buf.extend_from_slice(&tmp[..n]);
        Ok(())
    }

    /// Asks for the foreground and background colours and the cell size, then
    /// reads replies until the device-attributes answer that every terminal sends.
    pub fn query(&mut self) -> Replies {
        let _ = self
            .file
            .write_all(b"\x1b]10;?\x1b\\\x1b]11;?\x1b\\\x1b[16t\x1b[c");
        let _ = self.file.flush();
        let deadline = Instant::now() + Duration::from_millis(500);
        let mut buf = Vec::new();
        while !has_da1(&buf) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || !self.wait(left) || self.read_some(&mut buf).is_err() {
                break;
            }
        }
        parse_replies(&buf)
    }
}

impl Drop for Tty {
    fn drop(&mut self) {
        if self.entered {
            let _ = self.file.write_all(LEAVE);
            let _ = self.file.flush();
        }
        if let Some(saved) = &self.saved {
            let _ = termios::tcsetattr(&self.file, OptionalActions::Flush, saved);
        }
        let report = PANIC.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(report) = report {
            eprintln!("{report}");
        }
    }
}

#[derive(Default, Debug, PartialEq)]
pub struct Replies {
    pub fg: Option<Rgb>,
    pub bg: Option<Rgb>,
    pub cell: Option<(u16, u16)>,
}

fn has_da1(buf: &[u8]) -> bool {
    buf.windows(3).enumerate().any(|(i, w)| {
        w == b"\x1b[?"
            && buf[i + 3..]
                .iter()
                .find(|b| !b.is_ascii_digit() && **b != b';')
                == Some(&b'c')
    })
}

fn parse_replies(buf: &[u8]) -> Replies {
    let s = String::from_utf8_lossy(buf);
    let mut r = Replies::default();
    for (key, slot) in [("\x1b]10;", &mut r.fg), ("\x1b]11;", &mut r.bg)] {
        if let Some(i) = s.find(key) {
            *slot = parse_rgb(&s[i + key.len()..]);
        }
    }
    if let Some(i) = s.find("\x1b[6;") {
        let rest = &s[i + 4..];
        if let Some(end) = rest.find('t') {
            let mut it = rest[..end].split(';').filter_map(|n| n.parse::<u16>().ok());
            if let (Some(h), Some(w)) = (it.next(), it.next()) {
                r.cell = Some((w, h));
            }
        }
    }
    r
}

/// Parses `rgb:RRRR/GGGG/BBBB` (1–4 hex digits per channel).
fn parse_rgb(s: &str) -> Option<Rgb> {
    let s = s.strip_prefix("rgb:")?;
    let end = s.find(['\x1b', '\x07']).unwrap_or(s.len());
    let mut out = [0u8; 3];
    let parts: Vec<&str> = s[..end].split('/').collect();
    if parts.len() != 3 {
        return None;
    }
    for (o, p) in out.iter_mut().zip(parts) {
        let v = u32::from_str_radix(p, 16).ok()?;
        let max = (1u32 << (4 * p.len())) - 1;
        *o = (v * 255 / max.max(1)) as u8;
    }
    Some(out)
}

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Event {
    Char(char),
    Ctrl(char),
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    Backspace,
    Esc,
    WheelUp,
    WheelDown,
    /// Sideways wheel or shift+wheel at cell (x, y).
    WheelLeft(u16, u16),
    WheelRight(u16, u16),
    Left,
    Right,
    Click(u16, u16),
    FocusIn,
    FocusOut,
    /// Pointer moved with no button held (any-motion tracking, mode 1003), at cell (x, y).
    Move(u16, u16),
    /// The terminal no longer has kitty image `id` (an error reply to a placement).
    ImageGone(ImageId),
    /// A late answer to a colour query: OSC 10 (foreground) or 11 (background).
    Foreground(Rgb),
    Background(Rgb),
}

/// Puts `text` on the clipboard of the machine showing the terminal (OSC 52).
pub fn copy(out: &mut Vec<u8>, text: &str) {
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD.encode(text);
    let _ = write!(out, "\x1b]52;c;{b64}\x07");
}

/// Decodes complete key sequences from `buf`, leaving any partial one in place.
fn parse_events(buf: &mut Vec<u8>) -> Vec<Event> {
    let mut keys = Vec::new();
    let mut i = 0;
    while i < buf.len() {
        let rest = &buf[i..];
        let (key, used) = match rest[0] {
            0x1b => match parse_escape(rest) {
                Some(r) => r,
                None if rest.len() == 1 => (Some(Event::Esc), 1),
                None => break,
            },
            0x7f | 0x08 => (Some(Event::Backspace), 1),
            b'\r' | b'\n' => (Some(Event::Char('\n')), 1),
            c @ 1..=26 => (Some(Event::Ctrl((c - 1 + b'a') as char)), 1),
            _ => {
                let len = utf8_len(rest[0]);
                if rest.len() < len {
                    break;
                }
                let ch = std::str::from_utf8(&rest[..len])
                    .ok()
                    .and_then(|s| s.chars().next());
                (ch.map(Event::Char), len)
            }
        };
        keys.extend(key);
        i += used;
    }
    buf.drain(..i);
    keys
}

/// `ESC _G i=ID[,...];ENOENT... ESC \\`: a kitty error about a missing image.
fn graphics_error(s: &[u8]) -> Option<Event> {
    let body = std::str::from_utf8(s.strip_prefix(b"\x1b_G")?).ok()?;
    let (keys, msg) = body.split_once(';')?;
    if !msg.starts_with("ENOENT") {
        return None;
    }
    let id = keys.split(',').find_map(|kv| kv.strip_prefix("i="))?;
    id.parse().ok().and_then(ImageId::new).map(Event::ImageGone)
}

/// `ESC ] 10;rgb:… ST` or `ESC ] 11;rgb:… ST`.
fn color_reply(s: &[u8]) -> Option<Event> {
    let body = std::str::from_utf8(s.strip_prefix(b"\x1b]")?).ok()?;
    let (code, rest) = body.split_once(';')?;
    let color = parse_rgb(rest)?;
    match code {
        "10" => Some(Event::Foreground(color)),
        "11" => Some(Event::Background(color)),
        _ => None,
    }
}

fn utf8_len(b: u8) -> usize {
    match b {
        0xf0..=0xff => 4,
        0xe0..=0xef => 3,
        0xc0..=0xdf => 2,
        _ => 1,
    }
}

fn cut_short(buf: &[u8]) -> bool {
    matches!(buf, [.., 0x1b] | [.., 0x1b, b']' | b'P' | b'_'])
}

fn opens_string(kind: u8, first: u8) -> bool {
    match kind {
        b']' => first.is_ascii_digit(),
        b'_' => first == b'G',
        _ => first.is_ascii_graphic() && !first.is_ascii_alphabetic(),
    }
}

/// Returns None when the sequence is incomplete.
fn parse_escape(s: &[u8]) -> Option<(Option<Event>, usize)> {
    match s.get(1)? {
        b'[' => {}
        b'O' => {
            let k = match s.get(2)? {
                b'A' => Event::Up,
                b'B' => Event::Down,
                b'H' => Event::Home,
                b'F' => Event::End,
                _ => return Some((None, 3)),
            };
            return Some((Some(k), 3));
        }
        kind @ (b']' | b'P' | b'_') => {
            if !s.get(2).is_some_and(|first| opens_string(*kind, *first)) {
                return Some((Some(Event::Esc), 1));
            }
            let end = s.iter().skip(2).position(|b| *b < 0x20)? + 2;
            let used = match (s[end], s.get(end + 1)) {
                (0x07, _) => end + 1,
                (0x1b, None) => return None,
                (0x1b, Some(b'\\')) => end + 2,
                _ => return Some((None, end)),
            };
            let s = &s[..used];
            return Some((graphics_error(s).or_else(|| color_reply(s)), used));
        }
        _ => return Some((Some(Event::Esc), 1)),
    }
    let end = s[2..].iter().position(|b| (0x40..=0x7e).contains(b))? + 2;
    let params = std::str::from_utf8(&s[2..end]).unwrap_or("");
    let fin = s[end];
    let key = match (fin, params) {
        (b'A', _) => Some(Event::Up),
        (b'B', _) => Some(Event::Down),
        (b'C', _) => Some(Event::Right),
        (b'D', _) => Some(Event::Left),
        (b'H', _) => Some(Event::Home),
        (b'F', _) => Some(Event::End),
        (b'I', "") => Some(Event::FocusIn),
        (b'O', "") => Some(Event::FocusOut),
        (b'~', "5") => Some(Event::PageUp),
        (b'~', "6") => Some(Event::PageDown),
        (b'~', "1" | "7") => Some(Event::Home),
        (b'~', "4" | "8") => Some(Event::End),
        (b'M', p) if p.starts_with('<') => {
            let n: Vec<u16> = p[1..].split(';').filter_map(|x| x.parse().ok()).collect();
            match n.as_slice() {
                [64, ..] => Some(Event::WheelUp),
                [65, ..] => Some(Event::WheelDown),
                [66 | 68 | 70, x, y] => Some(Event::WheelLeft(*x, *y)),
                [67 | 69 | 71, x, y] => Some(Event::WheelRight(*x, *y)),
                [0, x, y] => Some(Event::Click(*x, *y)),
                [35, x, y] => Some(Event::Move(*x, *y)),
                _ => None,
            }
        }
        _ => None,
    };
    Some((key, end + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        let mut b = b"j\x1b[B\x1b[<65;3;4M\x1b[<0;10;2M\x1b[<35;4;5M\x1b[<67;7;8M\x1b[<68;1;2M\x1b[D\x1b[6~\x1b[I\x1b[".to_vec();
        let k = parse_events(&mut b);
        assert_eq!(
            k,
            vec![
                Event::Char('j'),
                Event::Down,
                Event::WheelDown,
                Event::Click(10, 2),
                Event::Move(4, 5),
                Event::WheelRight(7, 8),
                Event::WheelLeft(1, 2),
                Event::Left,
                Event::PageDown,
                Event::FocusIn
            ]
        );
        assert_eq!(b, b"\x1b[");

        let mut b = b"\x1b_Gi=5;OK\x1b\\\x1b_Gi=99,p=1;ENOENT: image not found\x1b\\".to_vec();
        assert_eq!(
            parse_events(&mut b),
            vec![Event::ImageGone(ImageId::new(99).unwrap())]
        );
        let mut b = b"\x1b]11;rgb:2424/2727/3a3a\x1b\\\x1b]10;rgb:ff/ff/ff\x07".to_vec();
        assert_eq!(
            parse_events(&mut b),
            vec![
                Event::Background([0x24, 0x27, 0x3a]),
                Event::Foreground([255; 3])
            ]
        );
    }

    #[test]
    fn a_sequence_cut_after_its_escape_is_not_an_escape_key() {
        let (mut terminal, ours) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut tty = Tty {
            file: File::from(std::os::fd::OwnedFd::from(ours)),
            saved: None,
            entered: false,
        };
        let motion = b"\x1b[<35;10;10M";
        let mut sent = vec![b'j'; 4095];
        sent.extend_from_slice(motion);
        terminal.write_all(&sent).unwrap();
        let mut pending = Vec::new();
        let events = tty.read_events(&mut pending).unwrap();
        assert_eq!(events.len(), 4096);
        assert_eq!(events.last(), Some(&Event::Move(10, 10)));
        terminal.write_all(b"\x1b").unwrap();
        assert_eq!(tty.read_events(&mut pending).unwrap(), [Event::Esc]);
    }

    #[test]
    fn alt_with_a_string_introducer_does_not_swallow_later_input() {
        for key in [']', 'P', '_'] {
            let (mut terminal, ours) = std::os::unix::net::UnixStream::pair().unwrap();
            let mut tty = Tty {
                file: File::from(std::os::fd::OwnedFd::from(ours)),
                saved: None,
                entered: false,
            };
            let mut pending = Vec::new();
            write!(terminal, "\x1b{key}").unwrap();
            let pressed = [Event::Esc, Event::Char(key)];
            assert_eq!(tty.read_events(&mut pending).unwrap(), pressed);
            terminal.write_all(b"5q").unwrap();
            let after = [Event::Char('5'), Event::Char('q')];
            assert_eq!(tty.read_events(&mut pending).unwrap(), after);

            let mut b = format!("\x1b{key}q\x1b{key}\x1b[<35;4;5M").into_bytes();
            let mut together = pressed.to_vec();
            together.push(Event::Char('q'));
            together.extend(pressed);
            together.push(Event::Move(4, 5));
            assert_eq!(parse_events(&mut b), together);
        }
    }

    #[test]
    fn an_unfinished_reply_ends_at_the_next_control_or_escape() {
        let mut b = b"\x1b]5\x03\x1b]11;rgb:\x1b[I".to_vec();
        assert_eq!(parse_events(&mut b), [Event::Ctrl('c'), Event::FocusIn]);
    }

    #[test]
    fn a_reply_that_arrives_in_pieces_is_read_whole() {
        let reply = b"\x1b_Gi=99;ENOENT: gone\x1b\\";
        for cut in 3..reply.len() {
            let mut b = reply[..cut].to_vec();
            if !cut_short(&b) {
                assert_eq!(parse_events(&mut b), []);
            }
            b.extend_from_slice(&reply[cut..]);
            let gone = Event::ImageGone(ImageId::new(99).unwrap());
            assert_eq!(parse_events(&mut b), [gone]);
        }
    }

    #[test]
    fn a_reply_ends_at_its_own_terminator() {
        let mut b = b"\x1b]10;rgb:ff/ff/ff\x07j\x1b]11;rgb:00/00/00\x1b\\".to_vec();
        assert_eq!(
            parse_events(&mut b),
            vec![
                Event::Foreground([255; 3]),
                Event::Char('j'),
                Event::Background([0; 3])
            ]
        );
    }

    #[test]
    fn a_tty_dropped_by_a_panic_leaves_the_modes_it_entered() {
        use std::io::Seek;
        let written = |mut file: File| {
            let mut out = Vec::new();
            file.rewind().unwrap();
            file.read_to_end(&mut out).unwrap();
            out
        };
        let idle = Tty::fake();
        let file = idle.file.try_clone().unwrap();
        drop(idle);
        assert_eq!(written(file), b"");

        let mut tty = Tty::fake();
        let file = tty.file.try_clone().unwrap();
        tty.enter().unwrap();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _tty = tty;
            panic!("mid-frame");
        }));
        assert_eq!(written(file), [ENTER, LEAVE].concat());
    }

    #[test]
    fn replies() {
        let r = parse_replies(b"\x1b]11;rgb:ffff/8080/0000\x1b\\\x1b[6;34;16t\x1b[?62;22c");
        assert_eq!(r.bg, Some([255, 128, 0]));
        assert_eq!(r.cell, Some((16, 34)));
        assert!(has_da1(b"\x1b[?62;22c"));
    }
}
