//! SMB Asset Editor: the command line and the Rune desktop GUI over `smbedit-core`.

pub mod cli;
pub mod gui;

use std::path::PathBuf;

/// Pull `--game <folder>` (or `--game=<folder>`) out of `args`; the rest is returned unchanged.
pub fn split_game_arg(args: Vec<String>) -> (Option<PathBuf>, Vec<String>) {
    let mut game = None;
    let mut rest = Vec::new();
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        if a == "--game" {
            game = it.next().map(PathBuf::from);
        } else if let Some(v) = a.strip_prefix("--game=") {
            game = Some(PathBuf::from(v));
        } else {
            rest.push(a);
        }
    }
    (game, rest)
}
