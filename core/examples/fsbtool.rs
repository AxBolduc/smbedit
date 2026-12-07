//! FSB5 research tool.
//!
//! ```text
//! cargo run --release -p smbedit-core --example fsbtool -- check <audio dir>
//! cargo run --release -p smbedit-core --example fsbtool -- seek <bank.fsb> <index>
//! cargo run --release -p smbedit-core --example fsbtool -- export <bank.fsb> <out dir>
//! ```
//!
//! `check` round-trips every bank and decodes every sample; `seek` prints a sample's seek
//! table next to the sample positions where its packets start; `export` writes WAVs.

use std::path::Path;

use smbedit_core::assets::fsb::{FsbBank, read_fsb5, setup_quality};
use smbedit_core::assets::vorbis::{self, Decoder};

fn load(path: &Path) -> (Vec<u8>, FsbBank) {
    let blob = std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let bank = read_fsb5(&blob).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    (blob, bank)
}

fn check(dir: &Path) {
    let mut paths: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "fsb")).collect();
    paths.sort();
    for path in paths {
        let (blob, bank) = load(&path);
        let same = bank.to_bytes().unwrap() == blob;
        let (mut ok, mut bad, mut peak) = (0, 0, 0.0f32);
        for i in 0..bank.samples.len() {
            match bank.decode(i) {
                Ok(pcm) if pcm.frames() as u64 == bank.samples[i].num_samples && pcm.channels.iter().flatten().all(|v| v.is_finite()) => {
                    ok += 1;
                    peak = pcm.channels.iter().flatten().fold(peak, |m, v| m.max(v.abs()));
                }
                Ok(pcm) => {
                    bad += 1;
                    println!("  {}: decoded {} of {} frames", bank.samples[i].name, pcm.frames(), bank.samples[i].num_samples);
                }
                Err(e) => {
                    bad += 1;
                    println!("  {}: {e}", bank.samples[i].name);
                }
            }
        }
        println!("{}: round trip {}, decoded {ok}/{}, failed {bad}, peak {peak:.3}", path.file_name().unwrap().to_string_lossy(), if same { "exact" } else { "DIFFERS" }, bank.samples.len());
    }
}

fn seek(path: &Path, index: usize) {
    let (_, bank) = load(path);
    let s = &bank.samples[index];
    let key = s.vorbis_key().expect("vorbis");
    let h = vorbis::headers(s.channels, s.frequency, setup_quality(key, s.channels, s.frequency).unwrap()).unwrap();
    let mut dec = Decoder::new(&h).unwrap();
    let mut out = vec![Vec::new(); s.channels as usize];
    let mut starts = std::collections::HashMap::new();
    let mut off = 0usize;
    for p in s.packets() {
        starts.insert(off, out[0].len());
        dec.decode(p, &mut out);
        off += 2 + p.len();
    }
    let chunk = &s.chunks.iter().find(|c| c.kind == 11).unwrap().data;
    println!("{} @ {} Hz, {} frames", s.name, s.frequency, s.num_samples);
    for e in chunk[8..].as_chunks::<8>().0 {
        let pos = u32::from_le_bytes(e[..4].try_into().unwrap());
        let at = u32::from_le_bytes(e[4..].try_into().unwrap()) as usize;
        println!("  entry pos {pos:>9} offset {at:>9}  -> decoded-output position before that packet: {:?}", starts.get(&at));
    }
}

fn export(path: &Path, out: &Path) {
    let (_, bank) = load(path);
    std::fs::create_dir_all(out).unwrap();
    for (i, s) in bank.samples.iter().enumerate() {
        let pcm = bank.decode(i).unwrap();
        std::fs::write(out.join(format!("{}.wav", s.name)), pcm.to_wav()).unwrap();
    }
    println!("wrote {} files", bank.samples.len());
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["check", dir] => check(Path::new(dir)),
        ["seek", file, index] => seek(Path::new(file), index.parse().unwrap()),
        ["export", file, out] => export(Path::new(file), Path::new(out)),
        _ => eprintln!("usage: fsbtool check <dir> | seek <bank> <index> | export <bank> <out dir>"),
    }
}
