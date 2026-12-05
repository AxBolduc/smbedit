//! `smbedit-gui`: the desktop editor without a console window (for double-clicking).

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

fn main() {
    let (game, rune_args) = smbedit::split_game_arg(std::env::args().skip(1).collect());
    smbedit::gui::run(game, rune_args);
}
