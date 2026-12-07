# SMB Asset Editor (Rust)

An unofficial, community asset editor for **Super Mega Baseball: Extra Innings** (PhyreEngine).
This is a Rust rewrite of the Python editor in `../editor`, with the same features, a command line
and a desktop GUI built with [Rune](https://github.com/anomalyco/rune) and `rune-kit`.

Not affiliated with Metalhead Software. **Close the game before saving, and keep backups.**

![Imageset editor showing the team logos with region overlays](docs/screenshots/imageset.png)

## Screenshots

| Database | UI layout (XML) |
| --- | --- |
| ![Database table browser](docs/screenshots/database.png) | ![CEGUI layout in the XML editor](docs/screenshots/layout-xml.png) |
| **Structure inspector** | **Sound bank** |
| ![Cluster structure inspector](docs/screenshots/structure.png) | ![FSB5 sound bank listing](docs/screenshots/sound-bank.png) |

## Features

- **Database**: browse, filter and sort every table in `bigfly.sqlite` (packed `.mt` or plain
  `.sqlite`). Double-click a row to edit it. There is also an SQL console, and you can export or
  import the whole `.sqlite`.
- **Textures**: zoom and pan, view mip levels, export to PNG/TGA/DDS, and replace from
  PNG/TGA/JPEG/BMP/WebP/DDS. You choose the format (DXT1/3/5, RGBA8, ARGB8), mipmaps and resizing.
- **Imagesets**: region overlays and a region list. You can export a region, or replace one with
  an image that is scaled to fit and re-encoded.
- **XML / text documents** (layouts, fonts, schemes, imagesets) open in a code editor with XML
  highlighting. It has find, a well-formedness check (also run before saving) and export/import.
  Original line endings are kept.
- **Binary documents**: hex preview, plus export and import.
- **Structure inspector** for any cluster: header, schema, decoded objects, named references,
  arrays, fixup tables and GPU data, with a hex view.
- **Sound banks** (FSB5): play sounds, export them to WAV (one, a selection or the whole bank) and replace them from WAV/Ogg/FLAC/MP3 (re-encoded to match the bank).
- **Backups**: the first save of a file copies the original to `<game>/.smbedit/backups`. You can
  restore one file or all of them from the editor, or from the command line.

## Build

Rune pins its toolchain, so use `rust-toolchain.toml` (Rust 1.99.1, installed automatically by
rustup).

```sh
cargo build --release
```

This produces:

- `target/release/smbedit.exe`: the command line. Run it without a command to open the GUI.
- `target/release/smbedit-gui.exe`: the GUI without a console window, for double-clicking.

To ship the editor, copy both executables and the `docs` folder (*Help → File format notes* opens
`docs/FORMAT.md`).

## GUI

```sh
cargo run -p smbedit                       # auto-detects the game
cargo run -p smbedit -- --game "D:\SteamLibrary\steamapps\common\Super Mega Baseball"
```

The editor finds the game in this order:

1. `--game`
2. the last folder used, stored in `%APPDATA%\smbedit\game_root.txt` (`SMBEDIT_CONFIG_DIR`
   overrides the location)
3. `SMB_GAME_DIR`
4. the folders above the executable
5. the Steam libraries

Headless snapshots, useful for checking the UI (debug builds):

```sh
target/debug/smbedit --scene logos --snap logos.png   # scenes: logos layout database audio model stadium structure about
```

## Command line

```text
smbedit info <file>                       summary of a cluster
smbedit list [--category NAME]            list the game's assets
smbedit texture export <file> <out> [--mip N]
smbedit texture import <file> <image> [--format dxt5] [--mips|--no-mips] [--keep-size] [-o out]
smbedit doc list|export|import ...        embedded XML/text/binary documents
smbedit db export <file> <out.sqlite>
smbedit db import <file> <in.sqlite> [-o out]
smbedit backups                           files changed by the editor
smbedit restore <files...> | --all
```

`--game <dir>` works with every command. When a command writes into the game folder, the original
is backed up first.

## Tests

```sh
cargo test --release
```

- Format tests (`core/tests`) use the installed game read-only, and edit only temporary copies.
- GUI-state tests (`app/src/gui/tests.rs`) work in a sandbox folder with a dummy game executable
  and copies of a few files.
- Both skip themselves when the game isn't installed.

## Layout

- `core/`: format library (Phyre clusters, arrays, textures/DDS, documents, SQLite, FSB5,
  game folder and backups). It has no UI dependencies.
- `app/`: the `smbedit` CLI (clap) and the Rune GUI (`src/gui`).
- `docs/FORMAT.md`: notes on the file format.

Licensed under the MIT License (see `LICENSE`).
