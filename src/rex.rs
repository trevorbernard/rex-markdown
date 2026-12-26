//! Rex integration: program status (OSC 7501), program resume (OSC 7577),
//! opening links on the client's machine, and the reusable viewer pane.

use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest, Sha256};

use crate::watch::Stamp;

pub const APP: &str = "rex-markdown";
const TOKEN: &str = "OSC7577_TOKEN";
/// The rex CLI's documented exit status for a target that was not found.
const TARGET_NOT_FOUND: i32 = 3;

fn b64(s: &str) -> String {
    STANDARD.encode(s)
}

fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

#[derive(Clone, Copy)]
pub enum Status {
    Idle,
    Done,
}

pub fn status(out: &mut Vec<u8>, state: Status, msg: &str) {
    let state = match state {
        Status::Idle => "idle",
        Status::Done => "done",
    };
    let _ = write!(
        out,
        "\x1b]7501;state={state}:app={APP}:msg={}\x1b\\",
        b64(&clean(msg))
    );
}

pub fn status_clear(out: &mut Vec<u8>) {
    out.extend_from_slice(b"\x1b]7501;state=clear\x1b\\");
}

pub fn title(out: &mut Vec<u8>, t: &str) {
    let _ = write!(out, "\x1b]2;{}\x1b\\", clean(t));
}

pub struct Resume {
    token: String,
}

impl Resume {
    pub fn from_env() -> Option<Self> {
        let token = std::env::var(TOKEN).ok()?;
        Some(Resume { token })
    }

    fn report(&self, out: &mut Vec<u8>, keys: &str) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        self.report_at(out, keys, std::process::id(), now);
    }

    fn report_at(&self, out: &mut Vec<u8>, keys: &str, pid: u32, now: u64) {
        let body = format!("pid={pid}:time={now}:{keys}");
        let mac = Sha256::digest(format!("{body}:{}", self.token));
        let hex: String = mac.iter().map(|b| format!("{b:02x}")).collect();
        let _ = write!(out, "\x1b]7577;{body}:mac={hex}\x1b\\");
    }

    pub fn set(&self, out: &mut Vec<u8>, argv: &[String], cwd: Option<&Path>) {
        if argv.iter().any(|a| a.chars().any(char::is_control)) {
            return self.clear(out);
        }
        let argv: Vec<String> = argv.iter().map(|a| b64(a)).collect();
        let mut keys = format!("argv={}", argv.join(","));
        if let Some(cwd) = cwd.and_then(Path::to_str) {
            keys.push_str(&format!(":cwd={}", b64(cwd)));
        }
        self.report(out, &keys);
    }

    pub fn clear(&self, out: &mut Vec<u8>) {
        self.report(out, "clear=1");
    }
}

/// Opens a URL or file on the machine running the Rex app, falling back to the
/// local opener outside Rex.
pub fn open_url(url: &str) -> io::Result<()> {
    let spawn = |cmd: &str, args: &[&str]| {
        Command::new(cmd)
            .args(args)
            .env_remove(TOKEN)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|mut child| {
                std::thread::spawn(move || child.wait());
            })
    };
    if std::env::var_os("REX_BLOCK").is_some() {
        spawn("rex", &["open", url])
    } else if cfg!(target_os = "macos") {
        spawn("open", &[url])
    } else {
        spawn("xdg-open", &[url])
    }
}

fn make_dir(dir: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

fn ctl_dir() -> io::Result<PathBuf> {
    let dir = match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(d) => PathBuf::from(d).join(APP),
        None => std::env::temp_dir().join(format!("{APP}-{}", rustix::process::getuid().as_raw())),
    };
    make_dir(&dir)?;
    Ok(dir)
}

/// Files that tie a viewer to the pane that asked for it: `.target` holds the
/// document to show, `.viewer` the block ID of the viewer's own pane. Rex is
/// the source of truth for whether that pane, and so the viewer, still exists.
pub struct Control {
    pub target: PathBuf,
}

impl Control {
    pub fn for_block(block: &str) -> io::Result<Self> {
        let key: String = block
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        Ok(Control {
            target: ctl_dir()?.join(format!("{key}.target")),
        })
    }

    fn viewer_file(&self) -> PathBuf {
        self.target.with_extension("viewer")
    }

    pub fn read_target(&self) -> Option<PathBuf> {
        let s = fs::read_to_string(&self.target).ok()?;
        let s = s.trim_end_matches('\n');
        (!s.is_empty()).then(|| PathBuf::from(s))
    }

    fn write_target(&self, doc: &Path) -> io::Result<()> {
        let tmp = self.target.with_extension("tmp");
        fs::write(&tmp, format!("{}\n", doc.display()))?;
        fs::rename(tmp, &self.target)
    }

    fn viewer(&self) -> Option<String> {
        let s = fs::read_to_string(self.viewer_file()).ok()?;
        let s = s.trim();
        (!s.is_empty()).then(|| s.to_string())
    }

    fn set_viewer(&self, block: &str) -> io::Result<()> {
        fs::write(self.viewer_file(), format!("{block}\n"))
    }

    /// Serializes `open`s until the returned file is dropped, so two of them
    /// can't both start a viewer. The kernel releases the lock if its holder
    /// dies, so it never goes stale.
    fn lock(&self) -> io::Result<fs::File> {
        let dir = fs::File::open(self.target.parent().unwrap_or(Path::new(".")))?;
        rustix::io::retry_on_intr(|| {
            rustix::fs::flock(&dir, rustix::fs::FlockOperation::LockExclusive)
        })?;
        Ok(dir)
    }

    /// Rex closes a pane when its program exits, so a live viewer pane means a
    /// live viewer. If Rex can't be asked, assume it is, rather than open a
    /// second one.
    fn viewer_alive(&self) -> bool {
        let Some(block) = self.viewer() else {
            return false;
        };
        let gone = Command::new("rex")
            .args(["block", "inspect", &block])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.code() == Some(TARGET_NOT_FOUND));
        !gone
    }

    /// Records the viewer's own pane, `block`. `open` already did, but a viewer
    /// that Rex resumes after a reboot finds the directory gone.
    pub fn register(&self, block: &str) {
        if let Some(dir) = self.target.parent() {
            let _ = make_dir(dir);
        }
        let _ = self.set_viewer(block);
    }

    /// Removes the control files of the viewer in `block`, unless another
    /// viewer has taken them over.
    pub fn unregister(&self, block: &str) {
        let _lock = self.lock();
        self.remove(block);
    }

    pub fn release(&self, block: &str, seen: Option<Stamp>) -> bool {
        let _lock = self.lock();
        let now = Stamp::of(&self.target);
        if self.viewer().as_deref() == Some(block) && now.is_some() && now != seen {
            return false;
        }
        self.remove(block);
        true
    }

    fn remove(&self, block: &str) {
        if self.viewer().as_deref() == Some(block) {
            let _ = fs::remove_file(self.viewer_file());
            let _ = fs::remove_file(&self.target);
        }
    }
}

fn split_block_id(json: &[u8]) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(json).ok()?;
    v["block_ids"][0].as_str().map(str::to_owned)
}

/// Shows `doc` in the viewer pane beside the caller's pane, starting one if needed.
pub fn open(doc: &Path) -> Result<(), String> {
    let block = std::env::var("REX_BLOCK")
        .map_err(|_| "not in a Rex pane (REX_BLOCK unset)".to_string())?;
    let doc = fs::canonicalize(doc).map_err(|e| format!("{}: {e}", doc.display()))?;
    let ctl = Control::for_block(&block).map_err(|e| e.to_string())?;
    let _lock = ctl.lock().map_err(|e| e.to_string())?;
    ctl.write_target(&doc).map_err(|e| e.to_string())?;
    if ctl.viewer_alive() {
        return Ok(());
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let cwd = doc.parent().unwrap_or(Path::new("/"));
    let out = Command::new("rex")
        .arg("split")
        .args([
            "-b",
            &block,
            "--split=right",
            "--focus=false",
            "--label",
            "Markdown",
            "--json",
        ])
        .arg("-c")
        .arg(cwd)
        .arg("--")
        .arg(exe)
        .arg("--follow")
        .arg(&ctl.target)
        .arg(&doc)
        .env_remove(TOKEN)
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| format!("rex: {e}"))?;
    if !out.status.success() {
        return Err(format!("rex split failed: {}", out.status));
    }
    let viewer = split_block_id(&out.stdout).ok_or("rex split printed no block ID")?;
    ctl.set_viewer(&viewer).map_err(|e| e.to_string())
}

pub fn is_markdown(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        matches!(
            e.to_ascii_lowercase().as_str(),
            "md" | "markdown" | "mdx" | "mdown"
        )
    })
}

/// Claude Code PostToolUse hook: shows markdown files Claude writes or edits.
/// Never fails, so it cannot get in Claude's way.
pub fn claude_hook() {
    if std::env::var_os("REX_BLOCK").is_none() {
        return;
    }
    let mut input = String::new();
    if io::stdin().read_to_string(&mut input).is_err() {
        return;
    }
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&input) else {
        return;
    };
    let path = v["tool_input"]["file_path"]
        .as_str()
        .or(v["tool_input"]["notebook_path"].as_str());
    let Some(path) = path.map(PathBuf::from) else {
        return;
    };
    let path = match (path.is_absolute(), v["cwd"].as_str()) {
        (false, Some(cwd)) => Path::new(cwd).join(path),
        _ => path,
    };
    if is_markdown(&path) && path.is_file() {
        let _ = open(&path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_report_carries_the_mac_of_its_body_and_token() {
        let r = Resume {
            token: "dummy-token-replace-me".into(),
        };
        let mut out = Vec::new();
        let keys = "argv=cmV4LW1hcmtkb3du,L2EubWQ=";
        r.report_at(&mut out, keys, 42, 1_700_000_000);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "\x1b]7577;pid=42:time=1700000000:argv=cmV4LW1hcmtkb3du,L2EubWQ=\
             :mac=267ff877d797a69ad4c49bf52b607bc735a3151b25730e90fedcfc3dd355172f\x1b\\"
        );
    }

    #[test]
    fn resume_argv_is_base64_per_argument() {
        let r = Resume {
            token: "dummy-token-replace-me".into(),
        };
        let mut out = Vec::new();
        let argv = ["rex-markdown".to_string(), "/a.md".to_string()];
        r.set(&mut out, &argv, Some(Path::new("/tmp")));
        let s = String::from_utf8(out).unwrap();
        assert!(
            s.contains(":argv=cmV4LW1hcmtkb3du,L2EubWQ=:cwd=L3RtcA==:mac="),
            "{s}"
        );
        out = Vec::new();
        r.set(&mut out, &["bad\x07arg".to_string()], None);
        assert!(String::from_utf8(out).unwrap().contains(":clear=1:mac="));
    }

    #[test]
    fn unregister_removes_only_its_own_files() {
        let dir = std::env::temp_dir().join(format!("{APP}-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let c = Control {
            target: dir.join("b.target"),
        };
        c.write_target(Path::new("/a.md")).unwrap();
        c.register("block:other");
        c.unregister("block:mine");
        assert!(c.target.exists() && c.viewer_file().exists());
        c.register("block:mine");
        c.unregister("block:mine");
        assert!(!c.target.exists() && !c.viewer_file().exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unregister_waits_for_an_open_in_progress() {
        let dir = std::env::temp_dir().join(format!("{APP}-lock-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("b.target");
        let c = Control {
            target: target.clone(),
        };
        c.write_target(Path::new("/a.md")).unwrap();
        c.register("block:mine");
        let opening = c.lock().unwrap();
        let leaving = std::thread::spawn(move || Control { target }.unregister("block:mine"));
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(c.target.exists() && c.viewer_file().exists());
        drop(opening);
        leaving.join().unwrap();
        assert!(!c.target.exists() && !c.viewer_file().exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn register_recreates_a_missing_directory() {
        let dir = std::env::temp_dir().join(format!("{APP}-gone-{}", std::process::id()));
        let c = Control {
            target: dir.join("b.target"),
        };
        c.register("block:mine");
        assert_eq!(c.viewer().as_deref(), Some("block:mine"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn split_output_names_the_new_block() {
        let json = br#"{"anchor_id":"block:a","block_ids":["block:b"],"split_ids":["split:c"],"revision":1}"#;
        assert_eq!(split_block_id(json).as_deref(), Some("block:b"));
        assert_eq!(split_block_id(b"{}"), None);
    }

    #[test]
    fn markdown_ext() {
        assert!(is_markdown(Path::new("/x/README.MD")));
        assert!(!is_markdown(Path::new("/x/main.rs")));
    }
}
