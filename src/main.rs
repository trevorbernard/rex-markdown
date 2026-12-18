mod canvas;
mod diff;
mod doc;
mod highlight;
mod kitty;
mod layout;
mod outline;
mod reveal;
mod rex;
mod term;
mod theme;
mod viewer;
mod watch;

use std::path::PathBuf;
use std::process::ExitCode;

use argh::FromArgs;

/// Render markdown in the terminal with the kitty graphics protocol.
#[derive(FromArgs)]
struct Args {
    /// keep showing the document named in this control file (used by `open`)
    #[argh(option)]
    follow: Option<PathBuf>,

    /// start scrolled to this fraction of the document, 0 to 1
    #[argh(option)]
    at: Option<f32>,

    /// render to this PNG file instead of the terminal
    #[argh(option)]
    png: Option<PathBuf>,

    /// pixel width for --png
    #[argh(option, default = "1600")]
    width: u32,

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

fn main() -> ExitCode {
    let args: Args = argh::from_env();
    let result = match args.cmd {
        Some(Cmd::Open(o)) => rex::open(&o.file),
        Some(Cmd::ClaudeHook(_)) => {
            rex::claude_hook();
            Ok(())
        }
        None if args.png.is_some() => viewer::render_png(
            args.file.as_deref(),
            args.png.as_deref().unwrap(),
            args.width,
        )
        .map_err(|e| e.to_string()),
        None => viewer::run(viewer::Opts {
            file: args.file,
            follow: args.follow,
            at: args.at,
        })
        .map_err(|e| e.to_string()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("rex-markdown: {e}");
            ExitCode::FAILURE
        }
    }
}
