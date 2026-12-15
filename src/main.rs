mod app;
mod display;
mod error;
mod model;
mod store;
mod studentvue;
mod tui;
mod waybar;

use std::{
    env,
    io::{self, IsTerminal},
    process::ExitCode,
};

use crate::{app::App, error::Result};

const USAGE: &str =
    "usage: gradebar [-h] [{open,login,sync,sync-all,auto-sync,show,bar,portal,logout}]";

fn help() {
    println!(
        "{USAGE}\n\nStudentVUE grades in the terminal and Waybar\n\npositional arguments:\n  {{open,login,sync,sync-all,auto-sync,show,bar,portal,logout}}\n\noptions:\n  -h, --help  show this help message and exit\n\nUse gradebar bar --watch to stream Waybar updates."
    );
}

fn run(command: &str, watch: bool) -> Result<()> {
    let app = App::new()?;
    let message = match command {
        "bar" => return waybar::run(&app.store, watch),
        "open" if io::stdin().is_terminal() && io::stdout().is_terminal() => return tui::run(&app),
        "open" | "show" => return app.show(),
        "login" => Some(app.sign_in()?),
        "sync" => Some(app.sync(None)?),
        "sync-all" => app.sync_all(false, false)?,
        "auto-sync" => app.sync_all(true, false)?,
        "portal" => Some(app.open_portal()?),
        "logout" => Some(app.logout()?),
        _ => unreachable!("command validated"),
    };
    if let Some(message) = message {
        println!("{message}");
    }
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<_> = env::args().skip(1).collect();
    if args
        .iter()
        .any(|arg| matches!(arg.as_str(), "-h" | "--help"))
    {
        help();
        return ExitCode::SUCCESS;
    }
    let command = args.first().map(String::as_str).unwrap_or("open");
    let watch = command == "bar" && args.get(1).is_some_and(|v| v == "--watch");
    if !matches!(
        command,
        "open" | "login" | "sync" | "sync-all" | "auto-sync" | "show" | "bar" | "portal" | "logout"
    ) || args.len() > (if watch { 2 } else { 1 })
    {
        eprintln!("{USAGE}\ngradebar: error: invalid arguments");
        return ExitCode::from(2);
    }
    match run(command, watch) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error::Error::Io(err))
            if matches!(
                err.kind(),
                io::ErrorKind::Interrupted | io::ErrorKind::UnexpectedEof
            ) =>
        {
            ExitCode::from(130)
        }
        Err(error) => {
            eprintln!("Gradebar · {}", display::clean(&error.to_string()));
            ExitCode::FAILURE
        }
    }
}
