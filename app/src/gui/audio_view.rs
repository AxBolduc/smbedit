//! Read-only listing of an FSB5 sound bank.

use std::borrow::Cow;

use rune::{Align, El, Tx, col, text};
use rune_kit::{Cell, Kit, SortDir, Table, TableColumn};
use smbedit_core::assets::fsb::FsbBank;
use smbedit_core::util::{natural_cmp, thousands};

use super::State;

fn bank(s: &State) -> &(FsbBank, rune_kit::TableState, Vec<usize>) {
    s.editor.as_ref().and_then(|e| e.audio.as_ref()).expect("sound bank")
}

fn sort(s: &mut State, col: &str, dir: SortDir) {
    let Some((bank, state, order)) = s.editor.as_mut().and_then(|e| e.audio.as_mut()) else { return };
    state.set_sort(col.to_string(), dir);
    let samples = &bank.samples;
    order.sort_by(|&a, &b| {
        let (x, y) = (&samples[a], &samples[b]);
        let o = match col {
            "rate" => x.frequency.cmp(&y.frequency),
            "channels" => x.channels.cmp(&y.channels),
            "duration" => x.duration().total_cmp(&y.duration()),
            "size" => x.data_size.cmp(&y.data_size),
            _ => natural_cmp(&x.name, &y.name),
        };
        dir.apply(o)
    });
}

pub fn view(s: &State, k: &Kit) -> El {
    let (b, _, _) = bank(s);
    let header = text(format!(
        "FMOD FSB5 bank — {}, {} sounds. Audio extraction/replacement is not supported yet.",
        b.codec,
        b.samples.len()
    ))
    .font(k.ty.ui)
    .color(k.c.text_muted)
    .wrap();
    let table = Table::new(
        |s: &State| &bank(s).1,
        |s: &mut State| &mut s.editor.as_mut().and_then(|e| e.audio.as_mut()).expect("sound bank").1,
        |s: &State| bank(s).2.len(),
        |s: &State, i| Cow::Owned(bank(s).2[i].to_string()),
    )
    .column(TableColumn::new("name", "Name").flex(2.0).min(160.0).sortable())
    .column(TableColumn::new("rate", "Rate").width(100.0).align(Align::End).sortable())
    .column(TableColumn::new("channels", "Channels").width(90.0).align(Align::End).sortable())
    .column(TableColumn::new("duration", "Duration").width(100.0).align(Align::End).sortable())
    .column(TableColumn::new("size", "Size").width(110.0).align(Align::End).sortable())
    .cell(|s: &State, i, col| {
        let (b, _, order) = bank(s);
        let x = &b.samples[order[i]];
        match col {
            "name" => Cell::text(x.name.clone()),
            "rate" => Cell::text(format!("{} Hz", x.frequency)),
            "channels" => Cell::text(x.channels.to_string()),
            "duration" => Cell::text(format!("{:.2} s", x.duration())),
            _ => Cell::text(thousands(x.data_size as u64)),
        }
    })
    .on_sort(|s: &mut State, col: &str, dir, _tx: &mut Tx| sort(s, col, dir))
    .zebra(true)
    .scroll_bar(true)
    .name("Sounds")
    .build(s, k)
    .key("sound-table")
    .grow(1.0)
    .min_h(0.0);
    col().key("audio-view").w_full().h_full().min_h(0.0).gap(8.0).child(header).child(table)
}
