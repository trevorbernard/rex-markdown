//! Rex integration: program status (OSC 7501), program resume (OSC 7577),
//! opening links on the client's machine, and the reusable viewer pane.

use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest, Sha256};

pub const APP: &str = "rex-markdown";
const TOKEN: &str = "OSC7577_TOKEN";
/// `rex block inspect` exit status for a block that no longer exists.
const BLOCK_NOT_FOUND: i32 = 3;

fn b64(s: &str) -> String {
    STANDARD.encode(s)
}

fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

pub fn status(out: &mut Vec<u8>, state: &str, msg: &str) {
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
        let body = format!("pid={}:time={now}:{keys}", std::process::id());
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
            .map(|_| ())
    };
    if std::env::var_os("REX_BLOCK").is_some() {
        spawn("rex", &["open", url])
    } else if cfg!(target_os = "macos") {
        spawn("open", &[url])
    } else {
        spawn("xdg-open", &[url])
    }
}

fn ctl_dir() -> io::Result<PathBuf> {
    let dir = match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(d) => PathBuf::from(d).join(APP),
        None => std::env::temp_dir().join(format!("{APP}-{}", rustix::process::getuid().as_raw())),
    };
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    Ok(dir)
}

/// Files that tie a viewer to the pane that asked for it: `.target` holds the
/// document to show, `.pid` the viewer's pid.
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

    pub fn pid_file(&self) -> PathBuf {
        self.target.with_extension("pid")
    }

    fn lock_file(&self) -> PathBuf {
        self.target.with_extension("lock")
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

    /// The registered viewer is running and its pane still exists. A viewer
    /// whose pane Rex dropped without ending it is stopped, so the caller
    /// opens a fresh pane instead of retargeting an invisible one.
    fn viewer_alive(&self) -> bool {
        let Ok(text) = fs::read_to_string(self.pid_file()) else {
            return false;
        };
        let mut lines = text.lines();
        let Some(pid) = lines
            .next()
            .and_then(|s| s.trim().parse::<i32>().ok())
            .and_then(rustix::process::Pid::from_raw)
        else {
            return false;
        };
        if rustix::process::test_kill_process(pid).is_err() {
            return false;
        }
        let Some(block) = lines.next().map(str::trim).filter(|b| !b.is_empty()) else {
            return true;
        };
        let gone = Command::new("rex")
            .args(["block", "inspect", block])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.code() == Some(BLOCK_NOT_FOUND));
        if gone {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
            let _ = fs::remove_file(self.pid_file());
        }
        !gone
    }

    /// True if this caller should start the viewer; false if another started one
    /// in the last few seconds.
    fn claim_spawn(&self) -> bool {
        let lock = self.lock_file();
        if let Ok(meta) = fs::metadata(&lock) {
            let age = meta.modified().ok().and_then(|m| m.elapsed().ok());
            if age.is_some_and(|a| a < Duration::from_secs(5)) {
                return false;
            }
            let _ = fs::remove_file(&lock);
        }
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&lock)
            .is_ok()
    }

    /// Records this viewer's pid and its own pane.
    pub fn register(&self) {
        let block = std::env::var("REX_BLOCK").unwrap_or_default();
        let _ = fs::write(
            self.pid_file(),
            format!("{}\n{block}\n", std::process::id()),
        );
        let _ = fs::remove_file(self.lock_file());
    }

    /// Removes this viewer's control files, unless another viewer has taken
    /// them over.
    pub fn unregister(&self) {
        let ours = fs::read_to_string(self.pid_file()).is_ok_and(|s| {
            s.lines().next().map(str::trim) == Some(&std::process::id().to_string())
        });
        if ours {
            let _ = fs::remove_file(self.pid_file());
            let _ = fs::remove_file(&self.target);
            let _ = fs::remove_file(self.lock_file());
        }
    }
}

/// Control files this old with no viewer registered belong to nothing: a
/// starting viewer registers within seconds of its `.target` being written.
const ORPHAN_AGE: Duration = Duration::from_secs(60);

/// Removes what viewers that died without cleaning up (a crash, SIGKILL) left
/// in the control directory: pid files naming a dead process, then any other
/// file of a pane with no pid file once it is `ORPHAN_AGE` old.
fn sweep(dir: &Path) {
    let files = || {
        fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
    };
    for pid_file in files().filter(|p| p.extension().is_some_and(|e| e == "pid")) {
        let pid = fs::read_to_string(&pid_file).ok().and_then(|s| {
            let pid = s.lines().next()?.trim().parse::<i32>().ok()?;
            rustix::process::Pid::from_raw(pid)
        });
        let dead = match pid {
            Some(pid) => rustix::process::test_kill_process(pid) == Err(rustix::io::Errno::SRCH),
            None => true,
        };
        if dead {
            let _ = fs::remove_file(pid_file);
        }
    }
    for file in files().filter(|p| p.extension().is_some_and(|e| e != "pid")) {
        let old = fs::metadata(&file)
            .and_then(|m| m.modified())
            .is_ok_and(|m| m.elapsed().is_ok_and(|a| a >= ORPHAN_AGE));
        if old && !file.with_extension("pid").exists() {
            let _ = fs::remove_file(file);
        }
    }
}

/// Shows `doc` in the viewer pane beside the caller's pane, starting one if needed.
pub fn open(doc: &Path) -> Result<(), String> {
    let block = std::env::var("REX_BLOCK")
        .map_err(|_| "not in a Rex pane (REX_BLOCK unset)".to_string())?;
    let doc = fs::canonicalize(doc).map_err(|e| format!("{}: {e}", doc.display()))?;
    let ctl = Control::for_block(&block).map_err(|e| e.to_string())?;
    if let Some(dir) = ctl.target.parent() {
        sweep(dir);
    }
    ctl.write_target(&doc).map_err(|e| e.to_string())?;
    if ctl.viewer_alive() || !ctl.claim_spawn() {
        return Ok(());
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let cwd = doc.parent().unwrap_or(Path::new("/"));
    let status = Command::new("rex")
        .arg("split")
        .args([
            "-b",
            &block,
            "--split=right",
            "--focus=false",
            "--label",
            "Markdown",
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
        .stdout(Stdio::null())
        .status()
        .map_err(|e| format!("rex: {e}"))?;
    if !status.success() {
        let _ = fs::remove_file(ctl.lock_file());
        return Err(format!("rex split failed: {status}"));
    }
    Ok(())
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
    fn resume_mac_matches_spec_shape() {
        let r = Resume {
            token: "dummy-token-replace-me".into(),
        };
        let mut out = Vec::new();
        r.set(&mut out, &["rex-markdown".into(), "/a.md".into()], None);
        let s = String::from_utf8(out).unwrap();
        let body = s
            .trim_start_matches("\x1b]7577;")
            .trim_end_matches("\x1b\\");
        let (rest, mac) = body.rsplit_once(":mac=").unwrap();
        let want = Sha256::digest(format!("{rest}:dummy-token-replace-me"));
        let want: String = want.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(mac, want);
        assert!(rest.contains(":argv=cmV4LW1hcmtkb3du,L2EubWQ="));
    }

    #[test]
    fn unregister_removes_only_its_own_files() {
        let dir = std::env::temp_dir().join(format!("{APP}-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let c = Control {
            target: dir.join("b.target"),
        };
        c.write_target(Path::new("/a.md")).unwrap();
        fs::write(c.pid_file(), "1\nblock:other\n").unwrap();
        c.unregister();
        assert!(c.target.exists() && c.pid_file().exists());
        c.register();
        c.unregister();
        assert!(!c.target.exists() && !c.pid_file().exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sweep_removes_files_of_dead_viewers() {
        let dir = std::env::temp_dir().join(format!("{APP}-sweep-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut child = Command::new("true").spawn().unwrap();
        let dead = child.id();
        child.wait().unwrap();
        let age = |name: &str| {
            let f = fs::File::options()
                .write(true)
                .open(dir.join(name))
                .unwrap();
            f.set_modified(SystemTime::now() - ORPHAN_AGE * 2).unwrap();
        };
        let put = |name: &str, text: &str| fs::write(dir.join(name), text).unwrap();
        put("live.pid", &format!("{}\n", std::process::id()));
        put("live.target", "/a.md\n");
        age("live.target");
        put("crashed.pid", &format!("{dead}\nblock:x\n"));
        put("crashed.target", "/a.md\n");
        age("crashed.target");
        put("quit.target", "/a.md\n");
        put("quit.lock", "");
        age("quit.target");
        age("quit.lock");
        put("starting.target", "/a.md\n");
        sweep(&dir);
        let mut left: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["live.pid", "live.target", "starting.target"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn markdown_ext() {
        assert!(is_markdown(Path::new("/x/README.MD")));
        assert!(!is_markdown(Path::new("/x/main.rs")));
    }
}
