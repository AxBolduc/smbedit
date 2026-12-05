//! `smbedit`: the command line, or the GUI when run without a command.

use clap::Parser;
use smbedit::cli::{Cli, Command};

const COMMANDS: [&str; 9] = ["gui", "info", "list", "texture", "doc", "db", "backups", "restore", "help"];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let wants_cli = args.iter().any(|a| COMMANDS.contains(&a.as_str()) || matches!(a.as_str(), "-h" | "--help" | "-V" | "--version"));
    if !wants_cli {
        // No command: the GUI. Everything except `--game` goes to Rune (`--snap`, `--tree`, ...).
        let (game, rune_args) = smbedit::split_game_arg(args);
        smbedit::gui::run(game, rune_args);
        return;
    }
    let cli = Cli::parse();
    match cli.command {
        None | Some(Command::Gui) => smbedit::gui::run(cli.game, Vec::new()),
        Some(_) => {
            if let Err(e) = smbedit::cli::run(&cli) {
                eprintln!("error: {e}");
                std::process::exit(1);
            }
        }
    }
}
