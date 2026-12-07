//! FSB5 sound bank editor: list, play, export to WAV and replace sounds.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rune::{Align, El, FileDialogOptions, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, Cell, Kit, Slider, SortDir, Table, TableColumn, TableState};
use smbedit_core::assets::audio::{self, IMPORT_EXTS};
use smbedit_core::assets::fsb::FsbBank;
use smbedit_core::util::{natural_cmp, thousands};

use super::modal::Modal;
use super::{State, actions};

pub struct AudioView {
    pub bank: FsbBank,
    pub table: TableState,
    /// Display order (indices into `bank.samples`).
    pub order: Vec<usize>,
    pub player: Player,
}

impl AudioView {
    pub fn new(bank: FsbBank) -> AudioView {
        let order = (0..bank.samples.len()).collect();
        AudioView { bank, table: TableState::new().key("sounds").multi_select(true), order, player: Player::default() }
    }

    /// Selected sample indices, in display order.
    fn selection(&self) -> Vec<usize> {
        let mut picked: Vec<usize> = self.table.selected().filter_map(|id| id.parse().ok()).collect();
        if picked.is_empty() {
            picked.extend(self.table.cursor().and_then(|id| id.parse::<usize>().ok()));
        }
        picked.sort_by_key(|i| self.order.iter().position(|o| o == i));
        picked
    }
}

// ------------------------------------------------------------------ playback

/// Plays one decoded sound at a time through the default output device.
#[derive(Default)]
pub struct Player {
    /// Opened on first use; `None` until then (or when no device is available).
    out: Option<(rodio::OutputStream, rodio::Sink)>,
    /// The sample loaded into the sink.
    pub index: Option<usize>,
    pub duration: f64,
    /// Playback position, refreshed by [`poll`].
    pub position: f64,
}

impl Player {
    fn playing(&self) -> bool {
        self.out.as_ref().is_some_and(|(_, sink)| !sink.empty() && !sink.is_paused())
    }

    fn paused(&self) -> bool {
        self.out.as_ref().is_some_and(|(_, sink)| !sink.empty() && sink.is_paused())
    }

    fn start(&mut self, index: usize, pcm: audio::Pcm) -> Result<(), String> {
        if self.out.is_none() {
            let mut stream = rodio::OutputStreamBuilder::open_default_stream().map_err(|e| format!("No audio output device: {e}"))?;
            stream.log_on_drop(false);
            let sink = rodio::Sink::connect_new(stream.mixer());
            self.out = Some((stream, sink));
        }
        let (_, sink) = self.out.as_ref().expect("audio output");
        sink.stop();
        let channels = pcm.channels.len().max(1) as u16;
        sink.append(rodio::buffer::SamplesBuffer::new(channels, pcm.rate.max(1), pcm.interleaved()));
        sink.play();
        self.index = Some(index);
        self.duration = pcm.duration();
        self.position = 0.0;
        Ok(())
    }

    pub fn stop(&mut self) {
        if let Some((_, sink)) = &self.out {
            sink.stop();
        }
        self.index = None;
        self.position = 0.0;
    }

    fn seek(&mut self, seconds: f64) {
        if let Some((_, sink)) = &self.out {
            if !sink.empty() {
                let _ = sink.try_seek(Duration::from_secs_f64(seconds.clamp(0.0, self.duration)));
                self.position = seconds;
            }
        }
    }

    /// Refresh the position; true when the view should be rebuilt.
    fn tick(&mut self) -> bool {
        let Some((_, sink)) = &self.out else { return false };
        if self.index.is_none() {
            return false;
        }
        if sink.empty() {
            // Finished: keep the sound loaded at the start so Play replays it.
            self.index = None;
            self.position = 0.0;
            return true;
        }
        let pos = sink.get_pos().as_secs_f64().min(self.duration);
        let changed = (pos - self.position).abs() > 1e-3;
        self.position = pos;
        changed
    }
}

/// App poll hook: keep the position display moving while something plays.
pub fn poll(s: &mut State, tx: &mut Tx) -> bool {
    let Some(v) = s.editor.as_mut().and_then(|e| e.audio.as_mut()) else { return false };
    let changed = v.player.tick();
    if v.player.playing() {
        tx.wake_after(Duration::from_millis(50));
    }
    changed
}

fn av(s: &State) -> &AudioView {
    s.editor.as_ref().and_then(|e| e.audio.as_ref()).expect("sound bank")
}

fn av_mut(s: &mut State) -> &mut AudioView {
    s.ed().audio.as_mut().expect("sound bank")
}

fn play(s: &mut State, tx: &mut Tx, index: usize) {
    let v = av_mut(s);
    let result = v.bank.decode(index).map_err(|e| e.to_string()).and_then(|pcm| v.player.start(index, pcm));
    match result {
        Ok(()) => {
            s.status = format!("Playing {}", v.bank.samples[index].name);
            tx.wake_after(Duration::from_millis(50));
        }
        Err(e) => s.modal = Some(Modal::error("Playback failed", e)),
    }
}

fn play_pause(s: &mut State, tx: &mut Tx) {
    let v = av_mut(s);
    if let Some((_, sink)) = &v.player.out {
        if v.player.playing() {
            sink.pause();
            return;
        }
        if v.player.paused() {
            sink.play();
            tx.wake_after(Duration::from_millis(50));
            return;
        }
    }
    match v.selection().first() {
        Some(&i) => play(s, tx, i),
        None => s.modal = Some(Modal::info("Select a sound", "Select a sound in the list first.")),
    }
}

// ------------------------------------------------------------------ export / replace

/// A file name for a sample (sample names are plain, but keep Windows happy anyway).
fn file_stem(name: &str) -> String {
    let s: String = name.chars().map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '_' } else { c }).collect();
    if s.trim().is_empty() { "sound".into() } else { s }
}

fn export_to(bank: &FsbBank, index: usize, path: &Path) -> smbedit_core::Result<()> {
    let wav = bank.decode(index)?.to_wav();
    std::fs::write(path, wav)?;
    Ok(())
}

fn export_many(s: &mut State, indices: Vec<usize>, dir: PathBuf) {
    let bank = &av(s).bank;
    let mut failed = Vec::new();
    for &i in &indices {
        let name = &bank.samples[i].name;
        if let Err(e) = export_to(bank, i, &dir.join(format!("{}.wav", file_stem(name)))) {
            failed.push(format!("{name}: {e}"));
        }
    }
    s.status = format!("Exported {} sound(s) to {}", indices.len() - failed.len(), dir.display());
    if !failed.is_empty() {
        s.modal = Some(Modal::error("Export failed", failed.join("\n")));
    }
}

fn export_selected(s: &mut State, tx: &mut Tx) {
    let picked = av(s).selection();
    match picked.as_slice() {
        [] => s.modal = Some(Modal::info("Select a sound", "Select one or more sounds in the list first.")),
        [i] => {
            let i = *i;
            let name = format!("{}.wav", file_stem(&av(s).bank.samples[i].name));
            let opts = FileDialogOptions { title: "Export sound".into(), file_name: Some(name), ..Default::default() }.filter("WAV audio", &["wav"]);
            tx.save_file(opts, move |s: &mut State, res, _tx: &mut Tx| {
                let Ok(Some(mut path)) = res else { return };
                if path.extension().is_none() {
                    path.set_extension("wav");
                }
                match export_to(&av(s).bank, i, &path) {
                    Ok(()) => s.status = format!("Exported {}", path.display()),
                    Err(e) => s.modal = Some(Modal::error("Export failed", e)),
                }
            });
        }
        _ => {
            let opts = FileDialogOptions { title: format!("Export {} sounds to folder", picked.len()), ..Default::default() };
            tx.open_folder(opts, move |s: &mut State, res, _tx: &mut Tx| {
                if let Ok(Some(dir)) = res {
                    export_many(s, picked.clone(), dir);
                }
            });
        }
    }
}

fn export_all(_s: &mut State, tx: &mut Tx) {
    let opts = FileDialogOptions { title: "Export all sounds to folder".into(), ..Default::default() };
    tx.open_folder(opts, |s: &mut State, res, _tx: &mut Tx| {
        if let Ok(Some(dir)) = res {
            let all = av(s).order.clone();
            export_many(s, all, dir);
        }
    });
}

fn replace(s: &mut State, tx: &mut Tx) {
    let picked = av(s).selection();
    let [i] = picked.as_slice() else {
        s.modal = Some(Modal::info("Select a sound", "Select the one sound to replace."));
        return;
    };
    let i = *i;
    let title = format!("Replace '{}'", av(s).bank.samples[i].name);
    let opts = FileDialogOptions { title, ..Default::default() }.filter("Audio", IMPORT_EXTS).filter("All files", &["*"]);
    tx.open_file(opts, move |s: &mut State, res, tx: &mut Tx| {
        let Ok(Some(path)) = res else { return };
        replace_from(s, tx, i, &path);
    });
}

/// Replace sample `i` with the audio file at `path`.
pub fn replace_from(s: &mut State, tx: &mut Tx, i: usize, path: &Path) {
    let v = av_mut(s);
    if v.player.index == Some(i) {
        v.player.stop();
    }
    let before = v.bank.samples[i].duration();
    match audio::load(path).and_then(|pcm| v.bank.replace(i, pcm)) {
        Ok(()) => {
            let x = &v.bank.samples[i];
            s.status = format!("Replaced {} ({:.2} s → {:.2} s, {} Hz, {} ch). Save to write the bank.", x.name, before, x.duration(), x.frequency, x.channels);
            actions::sync_title(s, tx);
        }
        Err(e) => s.modal = Some(Modal::error("Replace failed", e)),
    }
}

// ------------------------------------------------------------------ view

fn sort(s: &mut State, col: &str, dir: SortDir) {
    let v = av_mut(s);
    v.table.set_sort(col.to_string(), dir);
    let samples = &v.bank.samples;
    v.order.sort_by(|&a, &b| {
        let (x, y) = (&samples[a], &samples[b]);
        let o = match col {
            "index" => a.cmp(&b),
            "rate" => x.frequency.cmp(&y.frequency),
            "channels" => x.channels.cmp(&y.channels),
            "duration" => x.duration().total_cmp(&y.duration()),
            "size" => x.data_size.cmp(&y.data_size),
            _ => natural_cmp(&x.name, &y.name),
        };
        dir.apply(o)
    });
}

fn clock(t: f64) -> String {
    let t = t.max(0.0);
    format!("{}:{:04.1}", (t / 60.0) as u64, t % 60.0)
}

fn transport(v: &AudioView, k: &Kit) -> El {
    let p = &v.player;
    let ghost = |label: &str| Button::new(label).variant(ButtonVariant::Outline);
    let loaded = p.index.is_some();
    let now = match p.index {
        Some(i) => v.bank.samples[i].name.clone(),
        None => "Double-click a sound to play it".into(),
    };
    let label = if p.playing() { "Pause" } else { "Play" };
    let slider = Slider::new("sound-position", if p.duration > 0.0 { (p.position / p.duration) as f32 } else { 0.0 })
        .label("Position")
        .hide_label()
        .width(260.0)
        .value_text(clock(p.position))
        .on_change(|s: &mut State, value: f32, _done: bool| {
            let p = &mut av_mut(s).player;
            if p.index.is_some() {
                let d = p.duration;
                p.seek(f64::from(value) * d);
            }
        })
        .build(k)
        .key("sound-position")
        .opacity(if loaded { 1.0 } else { 0.5 });
    row()
        .key("sound-transport")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(ghost(label).help("Play or pause the selected sound (double-click or Return in the list also plays)").on_press_tx(play_pause).build(k).key("btn-play"))
        .child(ghost("Stop").on_press(|s: &mut State| av_mut(s).player.stop()).build(k).key("btn-stop"))
        .child(slider)
        .child(text(format!("{} / {}", clock(p.position), clock(if loaded { p.duration } else { 0.0 }))).font(k.ty.ui).color(k.c.text_muted))
        .child(text(now).font(k.ty.ui_medium).color(k.c.text_base).truncate().shrink())
        .child(el().grow(1.0))
        .child(ghost("Export WAV…").help("Export the selected sound(s) as 16-bit WAV").on_press_tx(export_selected).build(k).key("btn-export-sound"))
        .child(ghost("Export all…").help("Export every sound in the bank to a folder").on_press_tx(export_all).build(k).key("btn-export-all"))
        .child(
            ghost("Replace…")
                .help("Replace the selected sound with a WAV, Ogg, FLAC or MP3 file")
                .on_press_tx(replace)
                .build(k)
                .key("btn-replace-sound"),
        )
}

pub fn view(s: &State, k: &Kit) -> El {
    let v = av(s);
    let b = &v.bank;
    let replaced = b.samples.iter().filter(|x| x.replaced).count();
    let mut summary = format!("FMOD FSB5 bank — {}, {} sounds", b.codec, b.samples.len());
    if replaced > 0 {
        summary.push_str(&format!(", {replaced} replaced (unsaved)"));
    }
    let header = col()
        .gap(2.0)
        .child(text(summary).font(k.ty.ui_medium).color(k.c.text_base))
        .child(
            text(
                "Replacements are converted to the original sound's sample rate and channel count and encoded like the rest of the bank. \
                 The game's event data also records each sound's original length, so replacements of a similar length are safest.",
            )
            .font(k.ty.ui)
            .color(k.c.text_muted)
            .wrap(),
        );
    let table = Table::new(
        |s: &State| &av(s).table,
        |s: &mut State| &mut av_mut(s).table,
        |s: &State| av(s).order.len(),
        |s: &State, i| Cow::Owned(av(s).order[i].to_string()),
    )
    .column(TableColumn::new("index", "#").width(60.0).align(Align::End).sortable())
    .column(TableColumn::new("name", "Name").flex(2.0).min(160.0).sortable())
    .column(TableColumn::new("rate", "Rate").width(100.0).align(Align::End).sortable())
    .column(TableColumn::new("channels", "Channels").width(90.0).align(Align::End).sortable())
    .column(TableColumn::new("duration", "Duration").width(100.0).align(Align::End).sortable())
    .column(TableColumn::new("size", "Size").width(110.0).align(Align::End).sortable())
    .cell(|s: &State, i, col| {
        let v = av(s);
        let n = v.order[i];
        let x = &v.bank.samples[n];
        match col {
            "index" => Cell::text(n.to_string()).muted(),
            "name" => {
                let mut name = x.name.clone();
                if v.player.index == Some(n) {
                    name = format!("▶ {name}");
                }
                if x.replaced {
                    name.push_str("  (replaced)");
                }
                Cell::text(name)
            }
            "rate" => Cell::text(format!("{} Hz", x.frequency)),
            "channels" => Cell::text(x.channels.to_string()),
            "duration" => Cell::text(format!("{:.2} s", x.duration())),
            _ => Cell::text(thousands(x.data_size as u64)),
        }
    })
    .on_sort(|s: &mut State, col: &str, dir, _tx: &mut Tx| sort(s, col, dir))
    .on_open(|s: &mut State, id: &str, tx: &mut Tx| {
        if let Ok(i) = id.parse() {
            play(s, tx, i);
        }
    })
    .zebra(true)
    .scroll_bar(true)
    .name("Sounds")
    .build(s, k)
    .key("sound-table")
    .grow(1.0)
    .min_h(0.0);
    col().key("audio-view").w_full().h_full().min_h(0.0).gap(8.0).child(header).child(transport(v, k)).child(table)
}
