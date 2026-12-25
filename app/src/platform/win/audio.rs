//! Sound through WASAPI: what this computer plays is taken for the other
//! side, and what the other side sends is played here.
use super::desktop;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use vitro_core::audio::{PlayBuffer, Resampler, CHANNELS, RATE};
use vitro_core::session::AudioSource;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;

const WAVE_FORMAT_IEEE_FLOAT: u32 = 3;
const WAVE_FORMAT_EXTENSIBLE: u32 = 0xFFFE;

/// The calling thread's use of the system's sound objects.
struct Com(bool);

impl Com {
    fn enter() -> Com {
        Com(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() }
        }
    }
}

unsafe fn default_output() -> windows::core::Result<IAudioClient> {
    let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    devices.GetDefaultAudioEndpoint(eRender, eConsole)?.Activate(CLSCTX_ALL, None)
}

// ───────────────────────────── capture ─────────────────────────────

#[derive(Clone, Copy)]
enum Sample {
    Float,
    Int16,
    Int24,
    Int32,
}

/// What the sound card is playing, as it goes out to the loudspeakers.
struct Tap {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    sample: Sample,
    channels: usize,
    rate: u32,
}

impl Tap {
    unsafe fn open() -> windows::core::Result<Tap> {
        let client = default_output()?;
        let format = client.GetMixFormat()?;
        let (tag, channels, rate, bits) =
            ((*format).wFormatTag as u32, (*format).nChannels as usize, (*format).nSamplesPerSec, (*format).wBitsPerSample);
        let tag = if tag == WAVE_FORMAT_EXTENSIBLE && (*format).cbSize >= 22 {
            // The real kind is the first number of the format's long name.
            std::ptr::addr_of!((*(format as *const WAVEFORMATEXTENSIBLE)).SubFormat).read_unaligned().data1
        } else {
            tag
        };
        let sample = match (tag, bits) {
            (WAVE_FORMAT_IEEE_FLOAT, 32) => Some(Sample::Float),
            (WAVE_FORMAT_PCM, 16) => Some(Sample::Int16),
            (WAVE_FORMAT_PCM, 24) => Some(Sample::Int24),
            (WAVE_FORMAT_PCM, 32) => Some(Sample::Int32),
            _ => None,
        };
        // A fifth of a second of room, in units of 100 nanoseconds.
        let started = match sample {
            Some(_) if channels > 0 && rate > 0 => {
                client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, 2_000_000, 0, format, None)
            }
            _ => Err(windows::core::Error::new(windows::Win32::Foundation::E_NOTIMPL, "unknown sound format")),
        };
        CoTaskMemFree(Some(format as *const _));
        started?;
        let capture: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        Ok(Tap { client, capture, sample: sample.unwrap(), channels, rate })
    }

    /// Appends what has been played since the last call, as stereo.
    unsafe fn read(&mut self, stereo: &mut Vec<f32>) -> windows::core::Result<()> {
        while self.capture.GetNextPacketSize()? > 0 {
            let mut data = std::ptr::null_mut::<u8>();
            let (mut frames, mut flags) = (0u32, 0u32);
            self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
            let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null();
            let ch = self.channels;
            for f in 0..frames as usize {
                if silent {
                    stereo.extend([0.0, 0.0]);
                    continue;
                }
                let at = |c: usize| -> f32 {
                    let i = f * ch + c;
                    match self.sample {
                        Sample::Float => (data as *const f32).add(i).read_unaligned(),
                        Sample::Int16 => (data as *const i16).add(i).read_unaligned() as f32 / 32768.0,
                        Sample::Int24 => {
                            let b = data.add(i * 3);
                            ((*b as i32 | (*b.add(1) as i32) << 8 | (*b.add(2) as i8 as i32) << 16) as f32) / 8_388_608.0
                        }
                        Sample::Int32 => (data as *const i32).add(i).read_unaligned() as f32 / 2_147_483_648.0,
                    }
                };
                // Loudspeakers come in the order: front left, front right,
                // centre, bass, then the ones behind and beside. Voices are
                // in the centre, so it goes to both ears.
                let (mut l, mut r) = if ch == 1 { (at(0), at(0)) } else { (at(0), at(1)) };
                if ch >= 3 {
                    let centre = at(2) * 0.707;
                    l += centre;
                    r += centre;
                }
                let mut c = 4;
                while c + 1 < ch {
                    l += at(c) * 0.707;
                    r += at(c + 1) * 0.707;
                    c += 2;
                }
                stereo.extend([l, r]);
            }
            self.capture.ReleaseBuffer(frames)?;
        }
        Ok(())
    }
}

impl Drop for Tap {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

struct Capture {
    // Before `com`: the objects go first, then the thread's use of them.
    tap: Option<Tap>,
    resampler: Resampler,
    stereo: Vec<f32>,
    retry_at: Instant,
    agent: bool,
    _com: Com,
}

// Made and used by the one thread that reads the sound.
unsafe impl Send for Capture {}

impl Capture {
    fn reopen(&mut self) -> bool {
        match unsafe { Tap::open() } {
            Ok(tap) => {
                self.resampler = Resampler::new(tap.rate, 2);
                self.tap = Some(tap);
                true
            }
            Err(_) => {
                self.tap = None;
                false
            }
        }
    }
}

impl AudioSource for Capture {
    fn read(&mut self, out: &mut Vec<i16>) -> io::Result<()> {
        std::thread::sleep(Duration::from_millis(10));
        if self.tap.is_none() {
            // The loudspeakers changed or went away: look for the new ones now and then.
            if Instant::now() < self.retry_at {
                return Ok(());
            }
            self.retry_at = Instant::now() + Duration::from_secs(2);
            if !self.reopen() {
                return Ok(());
            }
        }
        self.stereo.clear();
        let read = unsafe { self.tap.as_mut().unwrap().read(&mut self.stereo) };
        if read.is_err() {
            self.tap = None;
            self.retry_at = Instant::now() + Duration::from_millis(500);
            return Ok(());
        }
        // The helper of the service passes sound on only while the desktop
        // of the person signed in is on the screen.
        if self.agent && !desktop::at_the_user_desktop() {
            return Ok(());
        }
        self.resampler.process(&self.stereo, out);
        Ok(())
    }
}

/// Starts listening to what this computer plays. Called on the thread that
/// will read the sound.
pub fn open_capture(agent: bool) -> io::Result<Box<dyn AudioSource>> {
    let mut capture =
        Capture { tap: None, resampler: Resampler::new(RATE, 2), stereo: Vec::new(), retry_at: Instant::now(), agent, _com: Com::enter() };
    if !capture.reopen() {
        return Err(io::Error::other("this computer has no sound output to listen to"));
    }
    Ok(Box::new(capture))
}

// ───────────────────────────── playback ─────────────────────────────

/// The sound of the other computer on this one's loudspeakers.
struct Speaker {
    client: IAudioClient,
    render: IAudioRenderClient,
    /// How many samples per channel the system's buffer holds.
    room: u32,
}

impl Speaker {
    unsafe fn open() -> windows::core::Result<Speaker> {
        let client = default_output()?;
        let block = (CHANNELS * 2) as u16;
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: CHANNELS as u16,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * block as u32,
            nBlockAlign: block,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        // Windows fits this format to whatever the loudspeakers run at.
        let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 1_000_000, 0, &format, None)?;
        let room = client.GetBufferSize()?;
        let render: IAudioRenderClient = client.GetService()?;
        client.Start()?;
        Ok(Speaker { client, render, room })
    }

    /// Tops the system's buffer up to about three hundredths of a second.
    unsafe fn feed(&mut self, buffer: &Mutex<PlayBuffer>) -> windows::core::Result<()> {
        let waiting = self.client.GetCurrentPadding()?;
        let wanted = (RATE * 30 / 1000).min(self.room);
        let frames = wanted.saturating_sub(waiting);
        if frames == 0 {
            return Ok(());
        }
        let data = self.render.GetBuffer(frames)?;
        let mut pcm = vec![0i16; frames as usize * CHANNELS];
        buffer.lock().unwrap().pull(&mut pcm);
        std::ptr::copy_nonoverlapping(pcm.as_ptr() as *const u8, data, pcm.len() * 2);
        self.render.ReleaseBuffer(frames, 0)
    }
}

/// Plays what is put into `buffer` until `stop` is set. False if this
/// computer has nothing to play it with.
pub fn start_player(buffer: Arc<Mutex<PlayBuffer>>, stop: Arc<AtomicBool>) -> bool {
    let (tx, rx) = mpsc::channel();
    let started = std::thread::Builder::new().name("sound".into()).spawn(move || {
        let _com = Com::enter();
        let mut speaker = unsafe { Speaker::open() }.ok();
        let _ = tx.send(speaker.is_some());
        if speaker.is_none() {
            return;
        }
        let mut retry_at = Instant::now();
        while !stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
            match &mut speaker {
                Some(s) => {
                    if unsafe { s.feed(&buffer) }.is_err() {
                        // The loudspeakers changed or went away.
                        speaker = None;
                        retry_at = Instant::now() + Duration::from_millis(500);
                    }
                }
                None if Instant::now() >= retry_at => {
                    speaker = unsafe { Speaker::open() }.ok();
                    retry_at = Instant::now() + Duration::from_secs(2);
                }
                None => {}
            }
        }
        if let Some(s) = &speaker {
            unsafe {
                let _ = s.client.Stop();
            }
        }
    });
    started.is_ok() && rx.recv_timeout(Duration::from_secs(5)).unwrap_or(false)
}
