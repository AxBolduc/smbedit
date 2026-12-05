//! Core of the SMB Asset Editor: PhyreEngine cluster (`*.mt`) reader/writer, asset codecs
//! (textures, embedded documents, the game database, FSB5 banks) and game-install helpers.
//!
//! Nothing here depends on the GUI, so the CLI, the GUI and the tests share one implementation.
//! See `docs/FORMAT.md` for what is known about the file formats.

pub mod assets;
pub mod error;
pub mod game;
pub mod phyre;
pub mod util;

pub use error::{Error, Result};

/// The editor's version, shown in `--version` and the About box.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
