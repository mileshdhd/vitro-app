//! Sound of the controlled computer: Opus coding, conversion to the one
//! format that travels (48 kHz stereo) and the buffer that keeps playback
//! smooth on the viewer's side.
use std::collections::VecDeque;
use unsafe_libopus as opus;

pub const RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;
/// Samples per channel in one packet: 10 ms.
pub const FRAME: usize = 480;
/// The largest packet a decoder is handed.
pub const MAX_PACKET: usize = 1500;

/// Bit rate for the picture preset the viewer chose (0 economy .. 2 sharp).
pub fn bitrate(preset: u8) -> i32 {
    match preset {
        0 => 64_000,
        2 => 128_000,
        _ => 96_000,
    }
}

pub struct Encoder {
    enc: *mut opus::OpusEncoder,
    /// Samples waiting for a whole frame, interleaved.
    pending: Vec<i16>,
    /// Frames of pure silence in a row.
    quiet: u32,
}

// The encoder is used by one thread at a time.
unsafe impl Send for Encoder {}

impl Encoder {
    pub fn new(bits_per_second: i32) -> Option<Encoder> {
        let mut err = 0i32;
        // SAFETY: plain constructor call; the result is checked before use.
        let enc = unsafe { opus::opus_encoder_create(RATE as i32, CHANNELS as i32, opus::OPUS_APPLICATION_RESTRICTED_LOWDELAY, &mut err) };
        if enc.is_null() || err != 0 {
            return None;
        }
        let mut e = Encoder { enc, pending: Vec::with_capacity(FRAME * CHANNELS * 4), quiet: 0 };
        e.set_bitrate(bits_per_second);
        Some(e)
    }

    pub fn set_bitrate(&mut self, bits_per_second: i32) {
        // SAFETY: `enc` is a live encoder owned by `self`.
        unsafe {
            opus::opus_encoder_ctl!(self.enc, opus::OPUS_SET_BITRATE_REQUEST, bits_per_second.clamp(24_000, 256_000));
        }
    }

    /// Takes interleaved 48 kHz stereo samples and appends the packets that
    /// became complete. Silence is not sent: after a short tail of it nothing
    /// comes out until there is sound again.
    pub fn push(&mut self, pcm: &[i16], out: &mut Vec<Vec<u8>>) {
        self.pending.extend_from_slice(pcm);
        let step = FRAME * CHANNELS;
        let mut at = 0;
        while self.pending.len() - at >= step {
            let frame = &self.pending[at..at + step];
            at += step;
            if frame.iter().all(|s| *s == 0) {
                self.quiet = self.quiet.saturating_add(1);
                // Twenty silent frames let the codec fade out cleanly.
                if self.quiet > 20 {
                    continue;
                }
            } else {
                self.quiet = 0;
            }
            let mut packet = vec![0u8; MAX_PACKET];
            // SAFETY: `frame` holds exactly FRAME samples per channel and
            // `packet` is as long as the size passed.
            let n = unsafe { opus::opus_encode(self.enc, frame.as_ptr(), FRAME as i32, packet.as_mut_ptr(), packet.len() as i32) };
            if n > 0 {
                packet.truncate(n as usize);
                out.push(packet);
            }
        }
        self.pending.drain(..at);
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: created by opus_encoder_create and not used after this.
        unsafe { opus::opus_encoder_destroy(self.enc) }
    }
}

pub struct Decoder {
    dec: *mut opus::OpusDecoder,
}

unsafe impl Send for Decoder {}

impl Decoder {
    pub fn new() -> Option<Decoder> {
        let mut err = 0i32;
        // SAFETY: plain constructor call; the result is checked before use.
        let dec = unsafe { opus::opus_decoder_create(RATE as i32, CHANNELS as i32, &mut err) };
        if dec.is_null() || err != 0 {
            return None;
        }
        Some(Decoder { dec })
    }

    /// Decodes one packet and appends its samples (interleaved stereo).
    /// False for a packet that is not valid Opus.
    pub fn decode(&mut self, packet: &[u8], out: &mut Vec<i16>) -> bool {
        if packet.is_empty() || packet.len() > MAX_PACKET {
            return false;
        }
        // Room for the longest frame the format allows (120 ms).
        const MOST: usize = 5760;
        let start = out.len();
        out.resize(start + MOST * CHANNELS, 0);
        // SAFETY: the output has room for MOST samples per channel, as stated.
        let n = unsafe { opus::opus_decode(self.dec, packet.as_ptr(), packet.len() as i32, out[start..].as_mut_ptr(), MOST as i32, 0) };
        if n <= 0 {
            out.truncate(start);
            return false;
        }
        out.truncate(start + n as usize * CHANNELS);
        true
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: created by opus_decoder_create and not used after this.
        unsafe { opus::opus_decoder_destroy(self.dec) }
    }
}

/// Turns whatever a sound card delivers (any rate, any number of channels,
/// floating point) into 48 kHz stereo. Rates are converted with a four-point
/// curve through neighbouring samples, which is clean enough for listening.
pub struct Resampler {
    from: u32,
    channels: usize,
    /// The last four input frames, stereo.
    hist: [[f32; 2]; 4],
    /// Position of the next output sample between hist[1] and hist[2].
    frac: f64,
    primed: u8,
}

impl Resampler {
    pub fn new(from_rate: u32, channels: usize) -> Resampler {
        Resampler { from: from_rate.max(1), channels: channels.max(1), hist: [[0.0; 2]; 4], frac: 0.0, primed: 0 }
    }

    fn emit(out: &mut Vec<i16>, l: f32, r: f32) {
        let to_i16 = |v: f32| (v * 32767.0).clamp(-32768.0, 32767.0) as i16;
        out.push(to_i16(l));
        out.push(to_i16(r));
    }

    /// `input` is interleaved with the channel count given to `new`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<i16>) {
        let ch = self.channels;
        let same = self.from == RATE;
        let step = self.from as f64 / RATE as f64;
        for frame in input.chunks_exact(ch) {
            let (l, r) = if ch == 1 { (frame[0], frame[0]) } else { (frame[0], frame[1]) };
            if same {
                Self::emit(out, l, r);
                continue;
            }
            self.hist = [self.hist[1], self.hist[2], self.hist[3], [l, r]];
            if self.primed < 3 {
                self.primed += 1;
                continue;
            }
            // Output samples that fall between hist[1] and hist[2].
            while self.frac < 1.0 {
                let t = self.frac as f32;
                let mut s = [0f32; 2];
                for (c, v) in s.iter_mut().enumerate() {
                    let (p0, p1, p2, p3) = (self.hist[0][c], self.hist[1][c], self.hist[2][c], self.hist[3][c]);
                    // Catmull-Rom curve.
                    *v = p1 + 0.5 * t * (p2 - p0 + t * (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3 + t * (3.0 * (p1 - p2) + p3 - p0)));
                }
                Self::emit(out, s[0], s[1]);
                self.frac += step;
            }
            self.frac -= 1.0;
        }
    }
}

/// Decoded sound waiting to be played. Packets arrive in bursts, the sound
/// card asks for samples at a steady pace; this buffer sits between the two.
pub struct PlayBuffer {
    queue: VecDeque<i16>,
    playing: bool,
    /// Samples (all channels) to collect before playback starts.
    target: usize,
    /// More than this is a backlog: the oldest sound is dropped to catch up.
    most: usize,
}

impl Default for PlayBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl PlayBuffer {
    pub fn new() -> PlayBuffer {
        let ms = |ms: usize| RATE as usize * CHANNELS * ms / 1000;
        PlayBuffer { queue: VecDeque::new(), playing: false, target: ms(60), most: ms(260) }
    }

    pub fn push(&mut self, samples: &[i16]) {
        self.queue.extend(samples.iter().copied());
        if self.queue.len() > self.most {
            let drop = self.queue.len() - self.target;
            // Whole frames only, or left and right would swap.
            self.queue.drain(..drop - drop % CHANNELS);
        }
    }

    /// Fills `out` with what should be played now; silence while there is
    /// too little to play smoothly.
    pub fn pull(&mut self, out: &mut [i16]) {
        if !self.playing && self.queue.len() >= self.target {
            self.playing = true;
        }
        let mut n = 0;
        if self.playing {
            n = out.len().min(self.queue.len());
            for (o, s) in out[..n].iter_mut().zip(self.queue.drain(..n)) {
                *o = s;
            }
            if n < out.len() {
                // Ran dry: collect a little again before going on.
                self.playing = false;
            }
        }
        out[n..].fill(0);
    }

    pub fn len_ms(&self) -> usize {
        self.queue.len() * 1000 / (RATE as usize * CHANNELS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(frames: usize, hz_left: f32, hz_right: f32, rate: u32) -> Vec<f32> {
        let mut v = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let t = i as f32 / rate as f32;
            v.push((t * hz_left * std::f32::consts::TAU).sin() * 0.3);
            v.push((t * hz_right * std::f32::consts::TAU).sin() * 0.2);
        }
        v
    }

    /// Strength of one frequency in one channel of interleaved stereo.
    fn level(pcm: &[i16], channel: usize, hz: f32) -> f32 {
        let (mut re, mut im) = (0f64, 0f64);
        let n = pcm.len() / 2;
        for i in 0..n {
            let a = i as f64 * hz as f64 * std::f64::consts::TAU / RATE as f64;
            let s = pcm[i * 2 + channel] as f64 / 32768.0;
            re += s * a.cos();
            im += s * a.sin();
        }
        (2.0 * (re * re + im * im).sqrt() / n as f64) as f32
    }

    #[test]
    fn sound_survives_coding() {
        let mut enc = Encoder::new(bitrate(1)).unwrap();
        let mut dec = Decoder::new().unwrap();
        let mut pcm = Vec::new();
        Resampler::new(RATE, 2).process(&tone(RATE as usize, 440.0, 1000.0, RATE), &mut pcm);
        assert_eq!(pcm.len(), RATE as usize * 2);
        let mut packets = Vec::new();
        // Fed in odd pieces, as a sound card would.
        for piece in pcm.chunks(1234) {
            enc.push(piece, &mut packets);
        }
        assert_eq!(packets.len(), 100, "one packet per 10 ms, however the sound was cut on its way in");
        let bytes: usize = packets.iter().map(|p| p.len()).sum();
        assert!((9_000..15_000).contains(&bytes), "about 96 kbit/s, got {bytes} bytes for a second");
        let mut out = Vec::new();
        for p in &packets {
            assert!(dec.decode(p, &mut out));
        }
        assert_eq!(out.len(), 100 * FRAME * 2);
        let body = &out[9600..];
        assert!((level(body, 0, 440.0) - 0.3).abs() < 0.03, "left tone {}", level(body, 0, 440.0));
        assert!((level(body, 1, 1000.0) - 0.2).abs() < 0.03, "right tone {}", level(body, 1, 1000.0));
        assert!(level(body, 0, 1000.0) < 0.02 && level(body, 1, 440.0) < 0.02, "channels stay apart");
        assert!(!dec.decode(&[], &mut out) && !dec.decode(&vec![0xff; 4000], &mut out));
    }

    #[test]
    fn silence_is_not_sent() {
        let mut enc = Encoder::new(bitrate(1)).unwrap();
        let mut packets = Vec::new();
        enc.push(&vec![0i16; FRAME * 2 * 100], &mut packets);
        assert_eq!(packets.len(), 20, "a short tail, then nothing");
        packets.clear();
        let mut pcm = Vec::new();
        Resampler::new(RATE, 2).process(&tone(FRAME * 3, 440.0, 440.0, RATE), &mut pcm);
        enc.push(&pcm, &mut packets);
        assert_eq!(packets.len(), 3, "sound is sent again at once");
    }

    #[test]
    fn other_rates_and_channel_counts_become_48k_stereo() {
        for (rate, hz) in [(44_100u32, 440.0f32), (96_000, 1000.0), (22_050, 300.0)] {
            let mut out = Vec::new();
            let mut r = Resampler::new(rate, 2);
            for piece in tone(rate as usize, hz, hz, rate).chunks(2 * 441) {
                r.process(piece, &mut out);
            }
            let frames = out.len() / 2;
            assert!((frames as i64 - RATE as i64).abs() < 8, "{rate} Hz gave {frames} frames");
            assert!((level(&out[4800..], 0, hz) - 0.3).abs() < 0.02, "{rate} Hz: tone {}", level(&out[4800..], 0, hz));
        }
        // Six channels: the first two are left and right. One channel: both.
        let mut out = Vec::new();
        Resampler::new(RATE, 6).process(&[0.5, -0.5, 0.9, 0.9, 0.9, 0.9], &mut out);
        assert_eq!(out, [16383, -16383]);
        out.clear();
        Resampler::new(RATE, 1).process(&[0.25, 2.0], &mut out);
        assert_eq!(out, [8191, 8191, 32767, 32767]);
    }

    #[test]
    fn playback_waits_for_a_cushion_and_drops_a_backlog() {
        let mut b = PlayBuffer::new();
        let ms = |ms: usize| vec![1i16; RATE as usize * CHANNELS * ms / 1000];
        let mut out = ms(10);
        b.push(&ms(30));
        b.pull(&mut out);
        assert!(out.iter().all(|s| *s == 0), "30 ms is not enough to start");
        b.push(&ms(40));
        b.pull(&mut out);
        assert!(out.iter().all(|s| *s == 1), "70 ms is");
        assert_eq!(b.len_ms(), 60);
        // A stall and a burst: the delay must not stay.
        b.push(&ms(400));
        assert_eq!(b.len_ms(), 60);
        // Running dry gives silence and a new cushion.
        let mut long = ms(100);
        b.pull(&mut long);
        assert!(long[..10].iter().all(|s| *s == 1) && long[long.len() - 10..].iter().all(|s| *s == 0));
        b.push(&ms(20));
        b.pull(&mut out);
        assert!(out.iter().all(|s| *s == 0));
    }
}
