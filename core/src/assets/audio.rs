//! Decoded audio: planar float PCM, WAV export, importing common audio files (WAV, Ogg Vorbis,
//! FLAC, MP3) and the channel/sample-rate conversion a replacement sound needs.

use std::path::Path;

use crate::error::{Error, Result, value};

/// Planar PCM: one vector per channel, samples in -1.0..=1.0.
#[derive(Debug, Clone, Default)]
pub struct Pcm {
    pub rate: u32,
    pub channels: Vec<Vec<f32>>,
}

/// File extensions [`load`] understands.
pub const IMPORT_EXTS: &[&str] = &["wav", "ogg", "flac", "mp3"];

impl Pcm {
    pub fn frames(&self) -> usize {
        self.channels.first().map_or(0, Vec::len)
    }

    pub fn duration(&self) -> f64 {
        if self.rate == 0 { 0.0 } else { self.frames() as f64 / self.rate as f64 }
    }

    /// Interleaved samples (the layout audio devices and WAV files use).
    pub fn interleaved(&self) -> Vec<f32> {
        let (n, c) = (self.frames(), self.channels.len());
        let mut out = Vec::with_capacity(n * c);
        for i in 0..n {
            out.extend(self.channels.iter().map(|ch| ch[i]));
        }
        out
    }

    /// A 16-bit PCM WAV file.
    pub fn to_wav(&self) -> Vec<u8> {
        let c = self.channels.len() as u16;
        let data_len = (self.frames() * c as usize * 2) as u32;
        let mut w = Vec::with_capacity(44 + data_len as usize);
        w.extend_from_slice(b"RIFF");
        w.extend_from_slice(&(36 + data_len).to_le_bytes());
        w.extend_from_slice(b"WAVEfmt ");
        w.extend_from_slice(&16u32.to_le_bytes());
        w.extend_from_slice(&1u16.to_le_bytes()); // PCM
        w.extend_from_slice(&c.to_le_bytes());
        w.extend_from_slice(&self.rate.to_le_bytes());
        w.extend_from_slice(&(self.rate * u32::from(c) * 2).to_le_bytes());
        w.extend_from_slice(&(c * 2).to_le_bytes());
        w.extend_from_slice(&16u16.to_le_bytes());
        w.extend_from_slice(b"data");
        w.extend_from_slice(&data_len.to_le_bytes());
        for s in self.interleaved() {
            w.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes());
        }
        w
    }

    /// Mix down or up to `count` channels (mono is copied to every channel; anything else is
    /// averaged down to mono first when the layouts don't match).
    pub fn remix(self, count: usize) -> Pcm {
        let have = self.channels.len();
        if have == count || have == 0 {
            return self;
        }
        let mono = if have == 1 {
            self.channels.into_iter().next().unwrap_or_default()
        } else {
            let n = self.frames();
            (0..n).map(|i| self.channels.iter().map(|c| c[i]).sum::<f32>() / have as f32).collect()
        };
        Pcm { rate: self.rate, channels: vec![mono; count] }
    }

    /// Windowed-sinc resampling to `rate`.
    pub fn resample(self, rate: u32) -> Pcm {
        if rate == self.rate || self.rate == 0 || self.frames() == 0 {
            return Pcm { rate, ..self };
        }
        let channels = self.channels.iter().map(|c| resample_channel(c, self.rate, rate)).collect();
        Pcm { rate, channels }
    }
}

fn resample_channel(src: &[f32], from: u32, to: u32) -> Vec<f32> {
    const HALF: isize = 24; // taps each side
    let ratio = f64::from(to) / f64::from(from);
    // Low-pass at the lower of the two Nyquist frequencies, with a little headroom.
    let cutoff = ratio.min(1.0) * 0.94;
    let out_len = (src.len() as f64 * ratio).round() as usize;
    let sinc = |x: f64| if x.abs() < 1e-9 { 1.0 } else { (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x) };
    // Blackman window over [-HALF, HALF] source samples (scaled when downsampling).
    let width = HALF as f64 / cutoff.min(1.0);
    let window = |x: f64| {
        let t = (x / width + 1.0) / 2.0;
        if !(0.0..=1.0).contains(&t) {
            return 0.0;
        }
        let a = std::f64::consts::TAU * t;
        0.42 - 0.5 * a.cos() + 0.08 * (2.0 * a).cos()
    };
    let reach = width.ceil() as isize;
    let mut out = Vec::with_capacity(out_len);
    for j in 0..out_len {
        let pos = j as f64 / ratio;
        let centre = pos.floor() as isize;
        let (mut acc, mut norm) = (0.0f64, 0.0f64);
        for k in centre - reach + 1..=centre + reach {
            let d = pos - k as f64;
            let w = cutoff * sinc(cutoff * d) * window(d);
            norm += w;
            if k >= 0 && (k as usize) < src.len() {
                acc += w * f64::from(src[k as usize]);
            }
        }
        out.push(if norm.abs() > 1e-9 { (acc / norm) as f32 } else { 0.0 });
    }
    out
}

fn media_error(e: symphonia::core::errors::Error) -> Error {
    Error::Value(format!("could not decode the audio file: {e}"))
}

/// Decode an audio file (WAV, Ogg Vorbis, FLAC or MP3).
pub fn load(path: &Path) -> Result<Pcm> {
    use symphonia::core::audio::SampleBuffer;
    use symphonia::core::codecs::{CODEC_TYPE_NULL, DecoderOptions};
    use symphonia::core::errors::Error as SError;
    use symphonia::core::formats::FormatOptions;
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;
    use symphonia::core::probe::Hint;

    let file = std::fs::File::open(path)?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe()
        .format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default())
        .map_err(media_error)?;
    let mut format = probed.format;
    let Some(track) = format.tracks().iter().find(|t| t.codec_params.codec != CODEC_TYPE_NULL) else {
        return value("the file has no audio track");
    };
    let track_id = track.id;
    let mut rate = track.codec_params.sample_rate.unwrap_or(0);
    let mut decoder = symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default()).map_err(media_error)?;
    let mut channels: Vec<Vec<f32>> = Vec::new();
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(SError::ResetRequired) => break,
            Err(e) => return Err(media_error(e)),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SError::DecodeError(_)) => continue,
            Err(e) => return Err(media_error(e)),
        };
        let spec = *decoded.spec();
        rate = spec.rate;
        let count = spec.channels.count();
        if channels.is_empty() {
            channels = vec![Vec::new(); count];
        }
        let mut buf = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
        buf.copy_interleaved_ref(decoded);
        for frame in buf.samples().chunks_exact(count) {
            for (c, &s) in channels.iter_mut().zip(frame) {
                c.push(s);
            }
        }
    }
    if channels.is_empty() || channels[0].is_empty() || rate == 0 {
        return value("the file contains no audio");
    }
    Ok(Pcm { rate, channels })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_round_trip_through_load() {
        let tone: Vec<f32> = (0..4410).map(|i| (i as f32 * 0.05).sin() * 0.5).collect();
        let pcm = Pcm { rate: 44100, channels: vec![tone.clone(), tone] };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.wav");
        std::fs::write(&path, pcm.to_wav()).unwrap();
        let back = load(&path).unwrap();
        assert_eq!(back.rate, 44100);
        assert_eq!(back.channels.len(), 2);
        assert_eq!(back.frames(), 4410);
        assert!((back.channels[0][100] - pcm.channels[0][100]).abs() < 1e-3);
    }

    #[test]
    fn resample_keeps_duration_and_tone() {
        let tone: Vec<f32> = (0..44100).map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 44100.0).sin()).collect();
        let out = Pcm { rate: 44100, channels: vec![tone] }.resample(48000);
        assert_eq!(out.frames(), 48000);
        let expect = |i: usize| (i as f32 * 440.0 * std::f32::consts::TAU / 48000.0).sin();
        let err = (1000..2000).map(|i| (out.channels[0][i] - expect(i)).abs()).fold(0.0, f32::max);
        assert!(err < 0.01, "max error {err}");
    }
}
