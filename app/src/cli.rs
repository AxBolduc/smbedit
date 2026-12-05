//! Command line interface: `smbedit <command> ...` (run `smbedit -h`).

use std::path::{Path, PathBuf};

use clap::{Args, Parser, Subcommand};
use smbedit_core::assets::database::GameDatabase;
use smbedit_core::assets::dds::Format;
use smbedit_core::assets::documents::Package;
use smbedit_core::assets::texture::Texture;
use smbedit_core::game::{GameInstall, find_game_root};
use smbedit_core::util::thousands;
use smbedit_core::{Error, Result, VERSION};

#[derive(Parser, Debug)]
#[command(name = "smbedit", version = VERSION, about = "Super Mega Baseball asset editor")]
pub struct Cli {
    /// Game install folder (auto-detected if omitted).
    #[arg(long, global = true)]
    pub game: Option<PathBuf>,
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Launch the graphical editor (default).
    Gui,
    /// Describe a .mt file.
    Info { file: PathBuf },
    /// List the game's asset files.
    List {
        /// Filter, e.g. 'textures' or 'layouts'.
        #[arg(long)]
        category: Option<String>,
    },
    /// Export/import textures.
    #[command(subcommand)]
    Texture(TextureCmd),
    /// Embedded XML/data documents.
    #[command(subcommand)]
    Doc(DocCmd),
    /// Game database.
    #[command(subcommand)]
    Db(DbCmd),
    /// List files modified by the editor.
    Backups,
    /// Restore original files from backup.
    Restore {
        files: Vec<PathBuf>,
        #[arg(long)]
        all: bool,
    },
}

#[derive(Args, Debug)]
pub struct Output {
    /// Write here instead of overwriting the file.
    #[arg(short, long)]
    pub output: Option<PathBuf>,
}

#[derive(Subcommand, Debug)]
pub enum TextureCmd {
    /// Export to .png/.tga/.dds.
    Export {
        file: PathBuf,
        out: PathBuf,
        /// Mip level to export (images only).
        #[arg(long, default_value_t = 0)]
        mip: usize,
    },
    /// Replace a texture from an image or .dds.
    Import {
        file: PathBuf,
        image: PathBuf,
        /// Pixel format (default: keep the original).
        #[arg(long, value_parser = ["DXT1", "DXT3", "DXT5", "RGBA8", "ARGB8"])]
        format: Option<String>,
        /// Generate mipmaps.
        #[arg(long, conflicts_with = "no_mips")]
        mips: bool,
        /// Do not generate mipmaps.
        #[arg(long)]
        no_mips: bool,
        /// Resize the image to the original dimensions.
        #[arg(long)]
        keep_size: bool,
        #[command(flatten)]
        out: Output,
    },
}

#[derive(Subcommand, Debug)]
pub enum DocCmd {
    List { file: PathBuf },
    Export { file: PathBuf, index: usize, out: PathBuf },
    Import {
        file: PathBuf,
        index: usize,
        src: PathBuf,
        #[command(flatten)]
        out: Output,
    },
}

#[derive(Subcommand, Debug)]
pub enum DbCmd {
    /// Extract to a standalone .sqlite file.
    Export { file: PathBuf, out: PathBuf },
    /// Replace with an edited .sqlite file.
    Import {
        file: PathBuf,
        src: PathBuf,
        #[command(flatten)]
        out: Output,
    },
}

// ----------------------------------------------------------------- helpers
fn game(hint: Option<&Path>) -> Option<GameInstall> {
    find_game_root(hint).and_then(|root| GameInstall::new(root).ok())
}

fn require_game(hint: Option<&Path>) -> Result<GameInstall> {
    game(hint).ok_or_else(|| Error::Value("could not find the game folder; pass --game".into()))
}

/// Write next to/over the source, backing up originals inside the game folder.
fn write_output(hint: Option<&Path>, out: &Output, source: &Path, payload: &[u8]) -> Result<()> {
    let target = out.output.as_deref().unwrap_or(source);
    match game(hint) {
        Some(g) if g.contains(target) => g.backups.write(target, payload)?,
        _ => std::fs::write(target, payload)?,
    }
    println!("wrote {} ({} bytes)", target.display(), thousands(payload.len() as u64));
    Ok(())
}

fn doc_index(pkg: &Package, index: usize) -> Result<usize> {
    if index < pkg.docs.len() {
        Ok(index)
    } else {
        Err(Error::Value(format!("no embedded document {index} (this file has {})", pkg.docs.len())))
    }
}

// ---------------------------------------------------------------- commands
fn cmd_info(file: &Path) -> Result<()> {
    let pkg = Package::load(file)?;
    let c = &pkg.cluster;
    println!("{}", file.display());
    println!(
        "  platform {}, {} classes, {} instance lists, data {} bytes, GPU data {} bytes",
        c.platform_name(),
        c.namespace.classes.len(),
        c.instance_lists.len(),
        thousands(c.header[smbedit_core::phyre::cluster::h::TOTAL_DATA_SIZE] as u64),
        thousands(c.gpu_data.len() as u64)
    );
    println!("  instance lists:");
    for il in &c.instance_lists {
        println!(
            "    {:40} x{:<6} objects {:>8}  arrays {:>10}",
            il.class_name,
            il.count,
            thousands(il.objects_size as u64),
            thousands(il.arrays_size as u64)
        );
    }
    if !c.user_fixups.is_empty() {
        println!("  named references: {}", c.user_fixup_strings().join(", "));
    }
    let paths = c.asset_paths();
    if !paths.is_empty() {
        println!("  asset references:");
        for p in paths {
            println!("    {p}");
        }
    }
    if Texture::is_texture(c) {
        match Texture::new(c) {
            Ok(t) => {
                let i = t.info(c);
                println!("  texture: {}x{} {}, {} mip level(s)", i.width, i.height, i.fmt, i.levels);
            }
            Err(e) => println!("  texture: {e}"),
        }
    }
    if !pkg.docs.is_empty() {
        println!("  embedded documents:");
        for i in 0..pkg.docs.len() {
            println!("    [{i}] {}{}", pkg.doc_label(i), if pkg.doc_editable(i) { "" } else { "  (read-only)" });
        }
    }
    if pkg.model.is_none() {
        println!("  note: this file uses fixup encodings the editor cannot rewrite yet (read-only)");
    }
    Ok(())
}

fn cmd_list(hint: Option<&Path>, category: Option<&str>) -> Result<()> {
    let g = require_game(hint)?;
    for e in g.scan() {
        if let Some(cat) = category {
            if !e.category.to_lowercase().contains(&cat.to_lowercase()) {
                continue;
            }
        }
        println!("{:18} {:>12}  {}", e.category, thousands(e.size), e.rel);
    }
    Ok(())
}

fn cmd_texture(hint: Option<&Path>, cmd: &TextureCmd) -> Result<()> {
    match cmd {
        TextureCmd::Export { file, out, mip } => {
            let pkg = Package::load(file)?;
            let tex = Texture::new(&pkg.cluster)?;
            let is_dds = out.extension().is_some_and(|e| e.eq_ignore_ascii_case("dds"));
            if is_dds {
                std::fs::write(out, tex.to_dds(&pkg.cluster))?;
            } else {
                let levels = tex.info(&pkg.cluster).levels;
                if *mip >= levels {
                    return Err(Error::Value(format!("mip level {mip} does not exist (the texture has {levels})")));
                }
                tex.to_image(&pkg.cluster, *mip).save(out)?;
            }
            println!("wrote {}", out.display());
        }
        TextureCmd::Import { file, image, format, mips, no_mips, keep_size, out } => {
            let mut pkg = Package::load(file)?;
            let tex = Texture::new(&pkg.cluster)?;
            let is_dds = image.extension().is_some_and(|e| e.eq_ignore_ascii_case("dds"));
            if is_dds && format.is_none() {
                tex.replace_from_dds(&mut pkg.cluster, &std::fs::read(image)?)?;
            } else {
                let img = image::open(image)?.to_rgba8();
                let fmt = format.as_deref().and_then(Format::parse);
                let mipmaps = if *mips { Some(true) } else if *no_mips { Some(false) } else { None };
                tex.replace_from_image(&mut pkg.cluster, &img, fmt, mipmaps, *keep_size)?;
            }
            let i = tex.info(&pkg.cluster);
            println!("new texture: {}x{} {}, {} mip level(s)", i.width, i.height, i.fmt, i.levels);
            let payload = pkg.cluster.to_checked_bytes()?;
            write_output(hint, out, file, &payload)?;
        }
    }
    Ok(())
}

fn cmd_doc(hint: Option<&Path>, cmd: &DocCmd) -> Result<()> {
    match cmd {
        DocCmd::List { file } => {
            let pkg = Package::load(file)?;
            for i in 0..pkg.docs.len() {
                println!("[{i}] {}{}", pkg.doc_label(i), if pkg.doc_editable(i) { "" } else { "  (read-only)" });
            }
        }
        DocCmd::Export { file, index, out } => {
            let pkg = Package::load(file)?;
            let i = doc_index(&pkg, *index)?;
            std::fs::write(out, pkg.doc_data(i))?;
            println!("wrote {}", out.display());
        }
        DocCmd::Import { file, index, src, out } => {
            let mut pkg = Package::load(file)?;
            let i = doc_index(&pkg, *index)?;
            pkg.set_doc_data(i, std::fs::read(src)?)?;
            let payload = pkg.cluster.to_checked_bytes()?;
            write_output(hint, out, file, &payload)?;
        }
    }
    Ok(())
}

fn cmd_db(hint: Option<&Path>, cmd: &DbCmd) -> Result<()> {
    match cmd {
        DbCmd::Export { file, out } => {
            GameDatabase::open(file)?.export_copy(out)?;
            println!("wrote {}", out.display());
        }
        DbCmd::Import { file, src, out } => {
            let mut db = GameDatabase::open(file)?;
            db.import_from(src)?;
            let payload = db.build()?;
            drop(db);
            write_output(hint, out, file, &payload)?;
        }
    }
    Ok(())
}

fn cmd_backups(hint: Option<&Path>) -> Result<()> {
    let g = require_game(hint)?;
    let files = g.backups.modified_files();
    if files.is_empty() {
        println!("no files have been modified by the editor");
    }
    for f in files {
        println!("{}", g.rel(&f));
    }
    Ok(())
}

fn cmd_restore(hint: Option<&Path>, files: &[PathBuf], all: bool) -> Result<()> {
    let g = require_game(hint)?;
    let targets: Vec<PathBuf> = if all {
        g.backups.modified_files()
    } else {
        // Accept paths relative to the current folder or to the game folder.
        files.iter().map(|f| if f.exists() || f.is_absolute() { f.clone() } else { g.root.join(f) }).collect()
    };
    for f in targets {
        g.backups.restore(&f)?;
        println!("restored {}", g.rel(&f));
    }
    Ok(())
}

/// Runs a parsed command line. `Gui` (or no command) is handled by the caller.
pub fn run(cli: &Cli) -> Result<()> {
    let hint = cli.game.as_deref();
    match cli.command.as_ref().expect("a command") {
        Command::Gui => unreachable!("handled by main"),
        Command::Info { file } => cmd_info(file),
        Command::List { category } => cmd_list(hint, category.as_deref()),
        Command::Texture(c) => cmd_texture(hint, c),
        Command::Doc(c) => cmd_doc(hint, c),
        Command::Db(c) => cmd_db(hint, c),
        Command::Backups => cmd_backups(hint),
        Command::Restore { files, all } => cmd_restore(hint, files, *all),
    }
}
