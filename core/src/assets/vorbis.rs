//! A small safe wrapper over libvorbis (the aoTuV build from `aotuv_lancer_vorbis_sys`), used for
//! FSB5 samples. Those store bare Vorbis audio packets without Ogg framing or header packets,
//! so this works on raw packets: [`headers`] regenerates the identification and setup headers
//! for an encoder configuration, [`Decoder`] turns packets into PCM and [`Encoder`] turns PCM
//! into packets with their granule positions.

use std::collections::HashMap;
use std::os::raw::{c_int, c_long};
use std::ptr;
use std::sync::{Arc, Mutex, OnceLock};

use aotuv_lancer_vorbis_sys as vs;
use ogg_next_sys::ogg_packet;

use crate::error::{Result, value};

/// The three Vorbis header packets for one encoder configuration.
#[derive(Debug, Clone)]
pub struct Headers {
    pub ident: Vec<u8>,
    pub comment: Vec<u8>,
    pub setup: Vec<u8>,
}

/// One encoded audio packet. `granule` is the sample position at the end of the packet.
#[derive(Debug, Clone)]
pub struct Packet {
    pub data: Vec<u8>,
    pub granule: i64,
}

/// libvorbis keeps pointers between these structs, so they live together on the heap.
struct Codec {
    vi: vs::vorbis_info,
    vc: vs::vorbis_comment,
    vd: vs::vorbis_dsp_state,
    vb: vs::vorbis_block,
    /// `vd`/`vb` were initialised and must be cleared.
    dsp: bool,
}

impl Codec {
    fn new() -> Box<Codec> {
        // SAFETY: plain C structs; all-zero is a valid "not yet initialised" state and the
        // init calls below fill them in.
        let mut c: Box<Codec> = Box::new(unsafe { std::mem::zeroed() });
        unsafe {
            vs::vorbis_info_init(&mut c.vi);
            vs::vorbis_comment_init(&mut c.vc);
        }
        c
    }
}

impl Drop for Codec {
    fn drop(&mut self) {
        unsafe {
            if self.dsp {
                vs::vorbis_block_clear(&mut self.vb);
                vs::vorbis_dsp_clear(&mut self.vd);
            }
            vs::vorbis_comment_clear(&mut self.vc);
            vs::vorbis_info_clear(&mut self.vi);
        }
    }
}

fn packet_bytes(op: &ogg_packet) -> Vec<u8> {
    if op.packet.is_null() || op.bytes <= 0 {
        return Vec::new();
    }
    // SAFETY: libvorbis hands out `bytes` valid bytes at `packet` until the next call.
    unsafe { std::slice::from_raw_parts(op.packet, op.bytes as usize).to_vec() }
}

fn raw_packet(data: &[u8], number: i64, first: bool) -> ogg_packet {
    ogg_packet {
        // libvorbis only reads through this pointer.
        packet: data.as_ptr() as *mut u8,
        bytes: data.len() as c_long,
        b_o_s: c_long::from(first),
        e_o_s: 0,
        granulepos: -1,
        packetno: number,
    }
}

// ------------------------------------------------------------------ encoder

pub struct Encoder {
    c: Box<Codec>,
    channels: usize,
    pub headers: Headers,
}

impl Encoder {
    /// A quality-mode (VBR) encoder; `quality` is libvorbis' -0.1..=1.0 scale.
    pub fn new(channels: u32, rate: u32, quality: f32) -> Result<Encoder> {
        if channels == 0 || channels > 8 || rate == 0 {
            return value(format!("cannot encode {channels} channel(s) at {rate} Hz"));
        }
        let mut c = Codec::new();
        unsafe {
            if vs::vorbis_encode_init_vbr(&mut c.vi, channels as c_long, rate as c_long, quality) != 0 {
                return value(format!("libvorbis cannot encode {channels} channel(s) at {rate} Hz, quality {quality}"));
            }
            if vs::vorbis_analysis_init(&mut c.vd, &mut c.vi) != 0 {
                return value("libvorbis encoder initialisation failed");
            }
            vs::vorbis_block_init(&mut c.vd, &mut c.vb);
            c.dsp = true;
            let mut ops: [ogg_packet; 3] = std::mem::zeroed();
            let [a, b, s] = &mut ops;
            if vs::vorbis_analysis_headerout(&mut c.vd, &mut c.vc, a, b, s) != 0 {
                return value("libvorbis could not write headers");
            }
            let headers = Headers { ident: packet_bytes(&ops[0]), comment: packet_bytes(&ops[1]), setup: packet_bytes(&ops[2]) };
            Ok(Encoder { c, channels: channels as usize, headers })
        }
    }

    /// Encode planar samples (one slice per channel, equal lengths), appending finished packets.
    pub fn write(&mut self, planar: &[&[f32]], out: &mut Vec<Packet>) {
        assert_eq!(planar.len(), self.channels, "channel count");
        let frames = planar.first().map_or(0, |p| p.len());
        let mut done = 0;
        while done < frames {
            let n = (frames - done).min(4096);
            unsafe {
                let buf = vs::vorbis_analysis_buffer(&mut self.c.vd, n as c_int);
                for (ch, src) in planar.iter().enumerate() {
                    let dst = std::slice::from_raw_parts_mut(*buf.add(ch), n);
                    dst.copy_from_slice(&src[done..done + n]);
                }
                vs::vorbis_analysis_wrote(&mut self.c.vd, n as c_int);
            }
            self.drain(out);
            done += n;
        }
    }

    /// Flush the encoder and return the remaining packets.
    pub fn finish(mut self, out: &mut Vec<Packet>) {
        unsafe { vs::vorbis_analysis_wrote(&mut self.c.vd, 0) };
        self.drain(out);
    }

    fn drain(&mut self, out: &mut Vec<Packet>) {
        let c = &mut *self.c;
        unsafe {
            while vs::vorbis_analysis_blockout(&mut c.vd, &mut c.vb) == 1 {
                vs::vorbis_analysis(&mut c.vb, ptr::null_mut());
                vs::vorbis_bitrate_addblock(&mut c.vb);
                let mut op: ogg_packet = std::mem::zeroed();
                while vs::vorbis_bitrate_flushpacket(&mut c.vd, &mut op) == 1 {
                    out.push(Packet { data: packet_bytes(&op), granule: op.granulepos });
                }
            }
        }
    }
}

/// The headers libvorbis writes for this configuration (cached: building them is not free).
pub fn headers(channels: u32, rate: u32, quality: f32) -> Result<Arc<Headers>> {
    type Cache = Mutex<HashMap<(u32, u32, u32), Arc<Headers>>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let key = (channels, rate, quality.to_bits());
    let cache = CACHE.get_or_init(Default::default);
    if let Some(h) = cache.lock().expect("vorbis header cache").get(&key) {
        return Ok(h.clone());
    }
    let h = Arc::new(Encoder::new(channels, rate, quality)?.headers);
    cache.lock().expect("vorbis header cache").insert(key, h.clone());
    Ok(h)
}

// ------------------------------------------------------------------ decoder

pub struct Decoder {
    c: Box<Codec>,
    channels: usize,
    packet_no: i64,
}

impl Decoder {
    pub fn new(h: &Headers) -> Result<Decoder> {
        let mut c = Codec::new();
        unsafe {
            for (i, data) in [&h.ident, &h.comment, &h.setup].into_iter().enumerate() {
                let mut op = raw_packet(data, i as i64, i == 0);
                if vs::vorbis_synthesis_headerin(&mut c.vi, &mut c.vc, &mut op) != 0 {
                    return value("invalid Vorbis header");
                }
            }
            if vs::vorbis_synthesis_init(&mut c.vd, &mut c.vi) != 0 {
                return value("libvorbis decoder initialisation failed");
            }
            vs::vorbis_block_init(&mut c.vd, &mut c.vb);
            c.dsp = true;
        }
        let channels = c.vi.channels as usize;
        Ok(Decoder { c, channels, packet_no: 3 })
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Decode one audio packet, appending its samples to `out` (one vector per channel).
    /// Packets libvorbis rejects are skipped, as a player would.
    pub fn decode(&mut self, packet: &[u8], out: &mut [Vec<f32>]) {
        let c = &mut *self.c;
        let mut op = raw_packet(packet, self.packet_no, false);
        self.packet_no += 1;
        unsafe {
            if vs::vorbis_synthesis(&mut c.vb, &mut op) == 0 {
                vs::vorbis_synthesis_blockin(&mut c.vd, &mut c.vb);
            }
            let mut pcm: *mut *mut f32 = ptr::null_mut();
            loop {
                let n = vs::vorbis_synthesis_pcmout(&mut c.vd, &mut pcm);
                if n <= 0 {
                    break;
                }
                for (ch, dst) in out.iter_mut().enumerate().take(self.channels) {
                    dst.extend_from_slice(std::slice::from_raw_parts(*pcm.add(ch), n as usize));
                }
                vs::vorbis_synthesis_read(&mut c.vd, n);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_decode_round_trip() {
        let rate = 48000;
        let tone: Vec<f32> = (0..rate).map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin() * 0.5).collect();
        let mut enc = Encoder::new(2, rate, 0.7).unwrap();
        let h = enc.headers.clone();
        let mut packets = Vec::new();
        enc.write(&[&tone, &tone], &mut packets);
        enc.finish(&mut packets);
        assert_eq!(packets.last().unwrap().granule, rate as i64);

        let mut dec = Decoder::new(&h).unwrap();
        let mut out = vec![Vec::new(), Vec::new()];
        for p in &packets {
            dec.decode(&p.data, &mut out);
        }
        assert!(out[0].len() >= rate as usize);
        let err: f32 = out[0][1000..2000].iter().zip(&tone[1000..2000]).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(err < 0.05, "max error {err}");
    }
}
