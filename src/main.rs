mod canvas;
mod diff;
mod doc;
mod highlight;
mod kitty;
mod layout;
mod outline;
mod raster;
mod reveal;
mod rex;
mod term;
mod text;
mod theme;
mod tiles;
mod viewer;
mod watch;

use std::num::NonZeroU32;
use std::path::PathBuf;
use std::process::ExitCode;

use argh::FromArgs;

const PNG_WIDTH: NonZeroU32 = NonZeroU32::new(1600).unwrap();

/// Render markdown in the terminal with the kitty graphics protocol.
#[derive(FromArgs)]
struct Args {
    /// keep showing the document named in this control file (used by `open`)
    #[argh(option)]
    follow: Option<PathBuf>,

    /// start scrolled to this fraction of the document, 0 to 1
    #[argh(option)]
    at: Option<viewer::Share>,

    /// render to this PNG file instead of the terminal
    #[argh(option)]
    png: Option<PathBuf>,

    /// pixel width for --png (default 1600)
    #[argh(option)]
    width: Option<NonZeroU32>,

    #[argh(subcommand)]
    cmd: Option<Cmd>,

    /// markdown file; `-` or none reads stdin
    #[argh(positional)]
    file: Option<PathBuf>,
}

#[derive(FromArgs)]
#[argh(subcommand)]
enum Cmd {
    Open(OpenCmd),
    ClaudeHook(HookCmd),
}

/// Show a file in the viewer pane beside this Rex pane, reusing it if open.
#[derive(FromArgs)]
#[argh(subcommand, name = "open")]
struct OpenCmd {
    #[argh(positional)]
    file: PathBuf,
}

/// Claude Code PostToolUse hook: show markdown files Claude writes.
#[derive(FromArgs)]
#[argh(subcommand, name = "claude-hook")]
struct HookCmd {}

enum Action {
    Open(PathBuf),
    ClaudeHook,
    Png {
        file: Option<PathBuf>,
        out: PathBuf,
        width: NonZeroU32,
    },
    View(viewer::Opts),
}

impl TryFrom<Args> for Action {
    type Error = String;

    fn try_from(args: Args) -> Result<Self, String> {
        let Args {
            follow,
            at,
            png,
            width,
            cmd,
            file,
        } = args;
        let viewing = follow.is_some() || at.is_some();
        match (cmd, png) {
            (Some(_), _) if viewing || width.is_some() || file.is_some() => {
                Err("a subcommand takes no options before it".into())
            }
            (Some(_), Some(_)) => Err("a subcommand takes no options before it".into()),
            (Some(Cmd::Open(open)), None) => Ok(Action::Open(open.file)),
            (Some(Cmd::ClaudeHook(_)), None) => Ok(Action::ClaudeHook),
            (None, Some(_)) if viewing => Err("--png can't be used with --follow or --at".into()),
            (None, Some(out)) => Ok(Action::Png {
                file,
                out,
                width: width.unwrap_or(PNG_WIDTH),
            }),
            (None, None) if width.is_some() => Err("--width needs --png".into()),
            (None, None) => Ok(Action::View(viewer::Opts { file, follow, at })),
        }
    }
}

fn run(action: Action) -> Result<(), String> {
    match action {
        Action::Open(file) => rex::open(&file),
        Action::ClaudeHook => {
            rex::claude_hook();
            Ok(())
        }
        Action::Png { file, out, width } => {
            viewer::render_png(file.as_deref(), &out, width.get()).map_err(|e| e.to_string())
        }
        Action::View(opts) => viewer::run(opts).map_err(|e| e.to_string()),
    }
}

fn main() -> ExitCode {
    match Action::try_from(argh::from_env::<Args>()).and_then(run) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("rex-markdown: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn action(args: &[&str]) -> Result<Action, String> {
        let args = Args::from_args(&["rex-markdown"], args).map_err(|e| e.output)?;
        Action::try_from(args)
    }

    #[test]
    fn options_that_do_not_go_together_are_refused() {
        assert!(matches!(
            action(&["a.md", "--at", "0.5"]),
            Ok(Action::View(_))
        ));
        assert!(matches!(action(&["open", "a.md"]), Ok(Action::Open(_))));
        let Ok(Action::Png { width, .. }) = action(&["--png", "o.png", "a.md"]) else {
            panic!()
        };
        assert_eq!(width, PNG_WIDTH);
        for bad in [
            &["--at", "nan", "a.md"][..],
            &["--png", "o.png", "--width", "0", "a.md"],
            &["--png", "o.png", "--at", "0.5", "a.md"],
            &["--width", "800", "a.md"],
            &["--at", "0.5", "open", "a.md"],
        ] {
            assert!(action(bad).is_err(), "{bad:?}");
        }
    }
}
