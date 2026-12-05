//! Read-only listing of FMOD `FSB5` sound banks (`bigfly/media/audio/*.fsb`).
//!
//! The game's banks are Vorbis-encoded FSB5. Extracting/replacing audio needs an Ogg Vorbis
//! header rebuild and is not implemented yet; this module lists the samples so modders can see
//! what is in each bank.

use crate::error::{Result, value};

fn frequency(index: u64) -> u32 {
    match index {
        1 => 8000,
        2 => 11000,
        3 => 11025,
        4 => 16000,
        5 => 22050,
        6 => 24000,
        7 => 32000,
        8 => 44100,
        9 => 48000,
        _ => 0,
    }
}

fn codec(mode: u32) -> String {
    let name = match mode {
        1 => "PCM8",
        2 => "PCM16",
        3 => "PCM24",
        4 => "PCM32",
        5 => "PCMFLOAT",
        6 => "GCADPCM",
        7 => "IMAADPCM",
        8 => "VAG",
        9 => "HEVAG",
        10 => "XMA",
        11 => "MPEG",
        12 => "CELT",
        13 => "AT9",
        14 => "XWMA",
        15 => "Vorbis",
        _ => return format!("mode {mode}"),
    };
    name.to_string()
}

#[derive(Debug, Clone)]
pub struct FsbSample {
    pub index: usize,
    pub name: String,
    pub frequency: u32,
    pub channels: u32,
    pub data_offset: usize,
    pub num_samples: u64,
    pub data_size: usize,
}

impl FsbSample {
    pub fn duration(&self) -> f64 {
        if self.frequency == 0 { 0.0 } else { self.num_samples as f64 / self.frequency as f64 }
    }
}

#[derive(Debug, Clone)]
pub struct FsbBank {
    pub version: u32,
    pub codec: String,
    pub samples: Vec<FsbSample>,
}

pub fn read_fsb5(blob: &[u8]) -> Result<FsbBank> {
    let u32_at = |pos: usize| -> Result<u32> {
        blob.get(pos..pos + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .map_or_else(|| value("FSB5 bank is truncated"), Ok)
    };
    if !blob.starts_with(b"FSB5") {
        return value("not an FSB5 sound bank");
    }
    let (version, count, shdr_size, name_size, data_size, mode) =
        (u32_at(4)?, u32_at(8)? as usize, u32_at(12)? as usize, u32_at(16)? as usize, u32_at(20)? as usize, u32_at(24)?);
    let header_size = if version == 1 { 0x3C } else { 0x40 };
    let mut pos = header_size;
    let mut samples = Vec::with_capacity(count);
    for i in 0..count {
        let raw = u64::from(u32_at(pos)?) | (u64::from(u32_at(pos + 4)?) << 32);
        pos += 8;
        let mut has_chunks = raw & 1 != 0;
        let mut freq = frequency((raw >> 1) & 0xF);
        let mut channels = match (raw >> 5) & 0x3 {
            0 => 1,
            1 => 2,
            2 => 6,
            _ => 8,
        };
        let data_offset = (((raw >> 7) & 0x7FF_FFFF) * 32) as usize;
        let num_samples = (raw >> 34) & 0x3FFF_FFFF;
        while has_chunks {
            let chunk = u32_at(pos)?;
            pos += 4;
            has_chunks = chunk & 1 != 0;
            let chunk_size = ((chunk >> 1) & 0xFF_FFFF) as usize;
            let chunk_type = (chunk >> 25) & 0x7F;
            if chunk_type == 2 && chunk_size >= 4 {
                freq = u32_at(pos)?; // explicit frequency
            } else if chunk_type == 1 && chunk_size >= 1 {
                channels = *blob.get(pos).unwrap_or(&1) as u32; // channel override
            }
            pos += chunk_size;
        }
        samples.push(FsbSample {
            index: i,
            name: format!("sample_{i}"),
            frequency: freq,
            channels,
            data_offset,
            num_samples,
            data_size: 0,
        });
    }

    let names_start = header_size + shdr_size;
    if name_size != 0 {
        for (i, sample) in samples.iter_mut().enumerate() {
            let start = names_start + u32_at(names_start + 4 * i)? as usize;
            let tail = blob.get(start..).unwrap_or(&[]);
            let end = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
            sample.name = String::from_utf8_lossy(&tail[..end]).into_owned();
        }
    }

    let data_start = names_start + name_size;
    let offsets: Vec<usize> = samples.iter().map(|s| s.data_offset).collect();
    for (i, sample) in samples.iter_mut().enumerate() {
        let next = offsets.get(i + 1).copied().unwrap_or(data_size);
        sample.data_size = next.saturating_sub(sample.data_offset);
        sample.data_offset += data_start;
    }
    Ok(FsbBank { version, codec: codec(mode), samples })
}
