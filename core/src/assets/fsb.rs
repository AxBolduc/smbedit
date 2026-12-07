//! FMOD `FSB5` sound banks (`bigfly/media/audio/*.fsb`): reading, decoding, replacing samples
//! and writing the bank back.
//!
//! The game's banks are stereo Ogg Vorbis. FSB5 keeps only the audio packets (each prefixed by
//! a u16 length) plus, per sample, a "Vorbis data" chunk holding a key for the setup header
//! and a seek table. The setup header itself is not in the file: FMOD looks it up by that key
//! in a table built into the runtime. Those headers are what libvorbis writes for the encoder
//! settings FMOD used, so [`setup_quality`] maps a key back to the libvorbis quality that
//! reproduces it, and the same quality is used to encode replacements so the game can play
//! them with the header it already knows.

use crate::assets::audio::Pcm;
use crate::assets::vorbis::{self, Decoder, Encoder};
use crate::error::{Result, value};

const FREQUENCIES: [u32; 10] = [0, 8000, 11000, 11025, 16000, 22050, 24000, 32000, 44100, 48000];

/// Header mode values.
pub const MODE_PCM16: u32 = 2;
pub const MODE_VORBIS: u32 = 15;

/// Sample header chunk types.
const CHUNK_CHANNELS: u32 = 1;
const CHUNK_FREQUENCY: u32 = 2;
const CHUNK_VORBIS: u32 = 11;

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

/// An extra sample header chunk, kept verbatim unless a replace rewrites it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsbChunk {
    pub kind: u32,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct FsbSample {
    pub index: usize,
    pub name: String,
    pub frequency: u32,
    pub channels: u32,
    /// Where the sample's data started in the file it was read from.
    pub data_offset: usize,
    pub num_samples: u64,
    /// Size of the sample's data region (including padding to 32 bytes).
    pub data_size: usize,
    /// The low 7 bits of the packed header (chunk flag, frequency and channel codes).
    flags: u64,
    pub chunks: Vec<FsbChunk>,
    pub data: Vec<u8>,
    /// Replaced since the bank was read.
    pub replaced: bool,
}

impl FsbSample {
    pub fn duration(&self) -> f64 {
        if self.frequency == 0 { 0.0 } else { self.num_samples as f64 / self.frequency as f64 }
    }

    fn chunk(&self, kind: u32) -> Option<&FsbChunk> {
        self.chunks.iter().find(|c| c.kind == kind)
    }

    /// FMOD's key for the Vorbis setup header this sample was encoded with.
    pub fn vorbis_key(&self) -> Option<u32> {
        let d = &self.chunk(CHUNK_VORBIS)?.data;
        Some(u32::from_le_bytes(d.get(..4)?.try_into().ok()?))
    }

    /// The u16-length-prefixed packets in the data region (stops at a zero length / padding).
    pub fn packets(&self) -> Vec<&[u8]> {
        let mut out = Vec::new();
        let mut p = 0;
        while p + 2 <= self.data.len() {
            let n = u16::from_le_bytes([self.data[p], self.data[p + 1]]) as usize;
            if n == 0 || p + 2 + n > self.data.len() {
                break;
            }
            out.push(&self.data[p + 2..p + 2 + n]);
            p += 2 + n;
        }
        out
    }
}

#[derive(Debug, Clone)]
pub struct FsbBank {
    pub version: u32,
    pub mode: u32,
    pub codec: String,
    pub samples: Vec<FsbSample>,
    /// Header bytes after the mode field (flags and hash), kept verbatim.
    header_extra: Vec<u8>,
    has_names: bool,
    /// Bytes after the data section.
    trailer: Vec<u8>,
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
        let mut freq = FREQUENCIES.get(((raw >> 1) & 0xF) as usize).copied().unwrap_or(0);
        let mut channels = match (raw >> 5) & 0x3 {
            0 => 1,
            1 => 2,
            2 => 6,
            _ => 8,
        };
        let data_offset = (((raw >> 7) & 0x7FF_FFFF) * 32) as usize;
        let num_samples = (raw >> 34) & 0x3FFF_FFFF;
        let mut chunks = Vec::new();
        while has_chunks {
            let chunk = u32_at(pos)?;
            pos += 4;
            has_chunks = chunk & 1 != 0;
            let size = ((chunk >> 1) & 0xFF_FFFF) as usize;
            let kind = (chunk >> 25) & 0x7F;
            let Some(data) = blob.get(pos..pos + size) else { return value("FSB5 sample header is truncated") };
            if kind == CHUNK_FREQUENCY && size >= 4 {
                freq = u32_at(pos)?;
            } else if kind == CHUNK_CHANNELS && size >= 1 {
                channels = u32::from(data[0]);
            }
            chunks.push(FsbChunk { kind, data: data.to_vec() });
            pos += size;
        }
        samples.push(FsbSample {
            index: i,
            name: format!("sample_{i}"),
            frequency: freq,
            channels,
            data_offset,
            num_samples,
            data_size: 0,
            flags: raw & 0x7F,
            chunks,
            data: Vec::new(),
            replaced: false,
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
    if blob.len() < data_start + data_size {
        return value("FSB5 bank is truncated");
    }
    let offsets: Vec<usize> = samples.iter().map(|s| s.data_offset).collect();
    for (i, sample) in samples.iter_mut().enumerate() {
        let next = offsets.get(i + 1).copied().unwrap_or(data_size);
        if next < sample.data_offset || next > data_size {
            return value("FSB5 sample data is out of order");
        }
        sample.data_size = next - sample.data_offset;
        sample.data = blob[data_start + sample.data_offset..data_start + next].to_vec();
        sample.data_offset += data_start;
    }
    Ok(FsbBank {
        version,
        mode,
        codec: codec(mode),
        samples,
        header_extra: blob[28..header_size].to_vec(),
        has_names: name_size != 0,
        trailer: blob[data_start + data_size..].to_vec(),
    })
}

fn align(n: usize, to: usize) -> usize {
    n.div_ceil(to) * to
}

impl FsbBank {
    pub fn dirty(&self) -> bool {
        self.samples.iter().any(|s| s.replaced)
    }

    /// Serialise the bank. An unmodified bank comes back byte for byte.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        let header_size = 28 + self.header_extra.len();
        let mut shdr = Vec::new();
        let mut offset = 0usize;
        for s in &self.samples {
            if !offset.is_multiple_of(32) || offset / 32 > 0x7FF_FFFF {
                return value("FSB5 data is too large");
            }
            if s.num_samples > 0x3FFF_FFFF {
                return value(format!("{} is too long for an FSB5 bank", s.name));
            }
            let flags = (s.flags & 0x7E) | u64::from(!s.chunks.is_empty());
            let raw = flags | ((offset as u64 / 32) << 7) | (s.num_samples << 34);
            shdr.extend_from_slice(&raw.to_le_bytes());
            for (i, c) in s.chunks.iter().enumerate() {
                let more = u32::from(i + 1 < s.chunks.len());
                shdr.extend_from_slice(&(more | ((c.data.len() as u32) << 1) | (c.kind << 25)).to_le_bytes());
                shdr.extend_from_slice(&c.data);
            }
            offset += s.data.len();
        }
        let mut names = Vec::new();
        if self.has_names {
            let mut strings = Vec::new();
            let table = 4 * self.samples.len();
            for s in &self.samples {
                names.extend_from_slice(&((table + strings.len()) as u32).to_le_bytes());
                strings.extend_from_slice(s.name.as_bytes());
                strings.push(0);
            }
            names.extend_from_slice(&strings);
            // The data section starts on a 32-byte boundary.
            names.resize(align(header_size + shdr.len() + names.len(), 32) - header_size - shdr.len(), 0);
        }
        let mut out = Vec::with_capacity(header_size + shdr.len() + names.len() + offset + self.trailer.len());
        out.extend_from_slice(b"FSB5");
        for v in [self.version, self.samples.len() as u32, shdr.len() as u32, names.len() as u32, offset as u32, self.mode] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&self.header_extra);
        out.extend_from_slice(&shdr);
        out.extend_from_slice(&names);
        for s in &self.samples {
            out.extend_from_slice(&s.data);
        }
        out.extend_from_slice(&self.trailer);
        Ok(out)
    }

    /// Decode a sample to PCM.
    pub fn decode(&self, index: usize) -> Result<Pcm> {
        let s = &self.samples[index];
        let frames = s.num_samples as usize;
        let channels = match self.mode {
            MODE_VORBIS => {
                let Some(key) = s.vorbis_key() else { return value(format!("{} has no Vorbis setup key", s.name)) };
                let quality = setup_quality(key, s.channels, s.frequency)?;
                let headers = vorbis::headers(s.channels, s.frequency, quality)?;
                let mut dec = Decoder::new(&headers)?;
                let mut out = vec![Vec::with_capacity(frames); dec.channels()];
                for p in s.packets() {
                    dec.decode(p, &mut out);
                }
                for c in &mut out {
                    c.truncate(frames);
                }
                out
            }
            MODE_PCM16 => {
                let n = s.channels as usize;
                let mut out = vec![Vec::with_capacity(frames); n];
                for (i, b) in s.data.as_chunks::<2>().0.iter().take(frames * n).enumerate() {
                    out[i % n].push(f32::from(i16::from_le_bytes(*b)) / 32768.0);
                }
                out
            }
            _ => return value(format!("{} audio is not supported", self.codec)),
        };
        Ok(Pcm { rate: s.frequency, channels })
    }

    /// Replace a sample's audio. The new sound is converted to the sample's channel count and
    /// rate, then encoded with the same settings as the original so the game can decode it.
    pub fn replace(&mut self, index: usize, pcm: Pcm) -> Result<()> {
        if self.mode != MODE_VORBIS {
            return value(format!("replacing {} audio is not supported", self.codec));
        }
        let s = &self.samples[index];
        let Some(key) = s.vorbis_key() else { return value(format!("{} has no Vorbis setup key", s.name)) };
        let quality = setup_quality(key, s.channels, s.frequency)?;
        let pcm = pcm.remix(s.channels as usize).resample(s.frequency);
        if pcm.frames() == 0 {
            return value("the new sound is empty");
        }

        let mut enc = Encoder::new(s.channels, s.frequency, quality)?;
        if enc.headers.setup != vorbis::headers(s.channels, s.frequency, quality)?.setup {
            return value("the Vorbis encoder produced an unexpected setup header");
        }
        let mut packets = Vec::new();
        let planar: Vec<&[f32]> = pcm.channels.iter().map(Vec::as_slice).collect();
        enc.write(&planar, &mut packets);
        enc.finish(&mut packets);

        // Packets with u16 sizes.
        let mut data = Vec::new();
        let mut marks = Vec::with_capacity(packets.len()); // (granule, byte offset) per packet
        for p in &packets {
            if p.data.len() > usize::from(u16::MAX) {
                return value("a Vorbis packet is too large for FSB5");
            }
            marks.push((p.granule.max(0) as u64, data.len() as u32));
            data.extend_from_slice(&(p.data.len() as u16).to_le_bytes());
            data.extend_from_slice(&p.data);
        }
        data.resize(align(data.len(), 32), 0);
        // The seek table has an entry for each whole second inside the sound: the last packet
        // whose granule (end position) is at or before it, as (granule, byte offset).
        let frames = pcm.frames() as u64;
        let rate = u64::from(s.frequency);
        let mut seek: Vec<(u32, u32)> = Vec::new();
        let mut second = rate;
        while second < frames {
            let i = marks.partition_point(|&(g, _)| g <= second);
            if let Some(&(g, off)) = i.checked_sub(1).and_then(|i| marks.get(i))
                && g > 0
                && seek.last().is_none_or(|&(_, o)| o != off)
            {
                seek.push((g as u32, off));
            }
            second += rate;
        }

        let mut chunk = Vec::with_capacity(8 + 8 * seek.len());
        chunk.extend_from_slice(&key.to_le_bytes());
        chunk.extend_from_slice(&((8 * seek.len()) as u32).to_le_bytes());
        for (pos, off) in seek {
            chunk.extend_from_slice(&pos.to_le_bytes());
            chunk.extend_from_slice(&off.to_le_bytes());
        }

        let s = &mut self.samples[index];
        match s.chunks.iter_mut().find(|c| c.kind == CHUNK_VORBIS) {
            Some(c) => c.data = chunk,
            None => s.chunks.push(FsbChunk { kind: CHUNK_VORBIS, data: chunk }),
        }
        // Loop points refer to the old audio.
        s.chunks.retain(|c| !matches!(c.kind, 3 | 4));
        s.num_samples = frames;
        s.data_size = data.len();
        s.data = data;
        s.replaced = true;
        Ok(())
    }
}

/// FMOD setup-header keys whose libvorbis quality is known but whose key is not the CRC-32 of
/// the header (FMOD derives some keys differently).
const KNOWN_KEYS: &[(u32, u32, f32)] = &[(0xA4F5_A3FC, 2, 0.7)];

/// The libvorbis quality whose setup header FMOD stores under `key`.
pub fn setup_quality(key: u32, channels: u32, rate: u32) -> Result<f32> {
    if let Some(&(_, _, q)) = KNOWN_KEYS.iter().find(|&&(k, c, _)| k == key && c == channels) {
        return Ok(q);
    }
    // Other keys are the CRC-32 of the header: try libvorbis' quality steps.
    for step in -1..=10 {
        let q = step as f32 / 10.0;
        if let Ok(h) = vorbis::headers(channels, rate, q)
            && crate::util::crc32(&h.setup) == key
        {
            return Ok(q);
        }
    }
    value(format!(
        "unknown Vorbis setup header (key {key:08X}, {channels} ch, {rate} Hz): this bank's encoder settings are not supported"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A one-sample bank shaped like the game's (stereo, 48 kHz, Vorbis q0.7).
    fn bank(pcm: Pcm) -> FsbBank {
        let mut b = FsbBank {
            version: 1,
            mode: MODE_VORBIS,
            codec: codec(MODE_VORBIS),
            samples: vec![FsbSample {
                index: 0,
                name: "tone".into(),
                frequency: 48000,
                channels: 2,
                data_offset: 0,
                num_samples: 0,
                data_size: 0,
                flags: (9 << 1) | (1 << 5),
                chunks: vec![FsbChunk { kind: CHUNK_VORBIS, data: [0xA4F5_A3FCu32.to_le_bytes(), [0; 4]].concat() }],
                data: Vec::new(),
                replaced: false,
            }],
            header_extra: vec![0; 32],
            has_names: true,
            trailer: vec![0],
        };
        b.replace(0, pcm).unwrap();
        b
    }

    #[test]
    fn replace_write_read_decode() {
        let tone: Vec<f32> = (0..30000).map(|i| (i as f32 * 0.03).sin() * 0.5).collect();
        let b = bank(Pcm { rate: 24000, channels: vec![tone] });
        let bytes = b.to_bytes().unwrap();
        let back = read_fsb5(&bytes).unwrap();
        assert_eq!(back.to_bytes().unwrap(), bytes);
        let s = &back.samples[0];
        assert_eq!((s.name.as_str(), s.frequency, s.channels, s.num_samples), ("tone", 48000, 2, 60000));
        assert_eq!(s.vorbis_key(), Some(0xA4F5_A3FC));
        // One seek entry (at ~1 s) for 1.25 s of audio.
        assert_eq!(s.chunks[0].data.len(), 16);
        let pcm = back.decode(0).unwrap();
        assert_eq!(pcm.frames(), 60000);
        let peak = pcm.channels[1][10000..20000].iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!((0.4..0.6).contains(&peak), "peak {peak}");
    }

    #[test]
    fn crc_keyed_setup_is_found() {
        // stadiumMusic.fsb uses the plain CRC-32 of the stereo q0.6 header.
        assert_eq!(setup_quality(0xBE82_E3B1, 2, 44100).unwrap(), 0.6);
        assert!(setup_quality(0x1234_5678, 2, 44100).is_err());
    }
}
