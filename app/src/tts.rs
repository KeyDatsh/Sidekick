//! Speaks the assistant's replies in English. The voice is Piper, a neural voice that runs on this PC
//! (`<models>/piper/piper.exe` and `<models>/piper/voices/<voice>.onnx`), kept running so each reply
//! starts at once; it writes a WAV per line, which winmm plays. Without Piper, or with the voice set to
//! "windows", the Windows speech engine (SAPI) speaks instead. One thread owns the voice; a new reply
//! cuts off the one being spoken. A light effect (a metallic comb filter, a short chorus and a touch of
//! ring modulation) makes Piper sound a little like a machine; its strength is a setting.

use std::{
    io::{BufRead, BufReader, Write},
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
    sync::{
        atomic::{AtomicU64, AtomicU8, Ordering::Relaxed},
        mpsc::{channel, Receiver, Sender},
        Mutex, OnceLock,
    },
};

use windows::{
    core::{HSTRING, PCWSTR},
    Win32::{
        Media::{
            Audio::{PlaySoundW, SND_ASYNC, SND_FILENAME, SND_NODEFAULT},
            Speech::{ISpVoice, SpVoice, SPF_ASYNC, SPF_IS_XML, SPF_PURGEBEFORESPEAK},
        },
        System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED},
    },
};

/// The voices that come with Sidekick's Piper; the first is the default.
pub const VOICES: [&str; 2] = ["en_GB-alan-medium", "en_GB-northern_english_male-medium"];

enum Job {
    Say(String),
    /// A sound cue (cues.rs): played unless a reply is being spoken.
    Cue(PathBuf),
    /// Where Piper lives and which voice to use ("windows": SAPI).
    Configure(PathBuf, String),
}

static VOICE: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();
/// How strong the machine effect is, 0 to 100.
static EFFECT: AtomicU8 = AtomicU8::new(40);
/// Until when the voice is speaking, in milliseconds since 1970: 0 when quiet.
static SPEAKING_UNTIL: AtomicU64 = AtomicU64::new(0);

/// A word's start in a reply: milliseconds after it starts playing, and how strong it is (0 to 1).
pub type Beat = (u32, f32);
/// Told when a reply starts playing (when, in milliseconds since 1970, and its words), or stops
/// (no words): the Core pulses with the words.
static ON_SPEECH: OnceLock<Box<dyn Fn(u64, Vec<Beat>) + Send + Sync>> = OnceLock::new();

pub fn on_speech(f: impl Fn(u64, Vec<Beat>) + Send + Sync + 'static) {
    let _ = ON_SPEECH.set(Box::new(f));
}

fn started(beats: Vec<Beat>) {
    if let Some(f) = ON_SPEECH.get() {
        f(now_ms(), beats);
    }
}

/// Where the words (and stressed syllables) start in a recording: each rise of its loudness after a
/// dip. Loudness is taken over 10 ms frames, smoothed over 40 ms.
fn beats(x: &[f32], rate: u32) -> Vec<Beat> {
    let frame = (rate as usize / 100).max(1);
    let rms: Vec<f32> =
        x.chunks(frame).map(|c| (c.iter().map(|s| s * s).sum::<f32>() / c.len() as f32).sqrt()).collect();
    let env: Vec<f32> = (0..rms.len())
        .map(|i| {
            let w = &rms[i.saturating_sub(3)..=i];
            w.iter().sum::<f32>() / w.len() as f32
        })
        .collect();
    let top = env.iter().fold(0.0f32, |m, v| m.max(*v));
    if top <= 1e-4 {
        return vec![];
    }
    // Hysteresis: a word starts above 30% of the loudest and has ended below 15%, or after a dip
    // to half its own peak (words run together in speech).
    let (on, off) = (0.30 * top, 0.15 * top);
    let mut out: Vec<Beat> = vec![];
    let (mut inside, mut peak, mut low) = (false, 0.0f32, f32::MAX);
    for (i, &v) in env.iter().enumerate() {
        if inside {
            if v > peak {
                peak = v;
                low = v;
            }
            low = low.min(v);
            let dipped = low < 0.5 * peak && v > 0.8 * peak.max(on) && v > low * 1.6;
            if v < off || dipped {
                if let Some(last) = out.last_mut() {
                    last.1 = (peak / top).clamp(0.2, 1.0);
                }
                inside = false;
                if dipped {
                    // The next word starts here.
                    out.push(((i * 10) as u32, 0.6));
                    inside = true;
                    peak = v;
                    low = v;
                }
            }
        } else if v > on {
            out.push(((i * 10) as u32, 0.6));
            inside = true;
            peak = v;
            low = v;
        }
    }
    if inside {
        if let Some(last) = out.last_mut() {
            last.1 = (peak / top).clamp(0.2, 1.0);
        }
    }
    // Two beats closer than 90 ms are one.
    out.dedup_by(|b, a| b.0 < a.0 + 90);
    out
}

/// The beats of a WAV file.
fn wav_beats(path: &std::path::Path) -> Vec<Beat> {
    let Ok(bytes) = std::fs::read(path) else { return vec![] };
    let Some((rate, channels, data)) = wav_layout(&bytes) else { return vec![] };
    let samples: Vec<f32> = bytes[data]
        .chunks_exact(2 * channels.max(1) as usize)
        .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0)
        .collect();
    beats(&samples, rate)
}

/// For the Windows voice, which gives no recording: a beat a word, at about 70 ms a character.
fn text_beats(text: &str) -> Vec<Beat> {
    let mut at = 0u32;
    text.split_whitespace()
        .map(|w| {
            let b = (at, 0.7);
            at += 70 * (w.chars().count() as u32 + 1);
            b
        })
        .collect()
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Whether a reply is being spoken now, for the Core on the deck.
pub fn speaking() -> bool {
    now_ms() < SPEAKING_UNTIL.load(Relaxed)
}

fn speaking_for(d: Duration) {
    SPEAKING_UNTIL.store(now_ms() + d.as_millis() as u64, Relaxed);
}

/// How long a 16-bit PCM WAV file plays.
fn wav_duration(path: &std::path::Path) -> Option<Duration> {
    let bytes = std::fs::read(path).ok()?;
    let (rate, channels, data) = wav_layout(&bytes)?;
    Some(Duration::from_secs_f64(data.len() as f64 / (2.0 * rate as f64 * channels.max(1) as f64)))
}

fn sender() -> &'static Mutex<Sender<Job>> {
    VOICE.get_or_init(|| {
        let (tx, rx) = channel::<Job>();
        std::thread::spawn(move || speaker(rx));
        Mutex::new(tx)
    })
}

fn send(job: Job) {
    let _ = sender().lock().unwrap_or_else(|e| e.into_inner()).send(job);
}

/// Starts speaking `text`, cutting off whatever was being spoken.
pub fn say(text: &str) {
    send(Job::Say(text.to_owned()));
}

pub fn stop() {
    say("");
}

/// Plays a short WAV in turn with the replies: never over one.
pub fn cue(path: PathBuf) {
    send(Job::Cue(path));
}

/// `models`: the folder with `piper/`; `voice`: one of [`VOICES`], or "windows"; `effect`: 0 to 100.
pub fn configure(models: PathBuf, voice: &str, effect: u8) {
    EFFECT.store(effect.min(100), Relaxed);
    send(Job::Configure(models, voice.to_owned()));
}

struct Piper {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    voice: String,
}

impl Drop for Piper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Piper {
    fn start(models: &std::path::Path, voice: &str) -> Result<Piper, String> {
        let dir = models.join("piper");
        let model = dir.join("voices").join(format!("{voice}.onnx"));
        if !model.exists() {
            return Err(format!("No voice at {}", model.display()));
        }
        let out = std::env::temp_dir().join("sidekick-voice");
        let _ = std::fs::create_dir_all(&out);
        let mut child = Command::new(dir.join("piper.exe"))
            .arg("--model")
            .arg(&model)
            .arg("--output_dir")
            .arg(&out)
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000)
            .spawn()
            .map_err(|e| format!("Piper: {e}"))?;
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = BufReader::new(child.stdout.take().ok_or("no stdout")?);
        Ok(Piper { child, stdin, stdout, voice: voice.to_owned() })
    }

    /// The WAV file of `text`.
    fn speak(&mut self, text: &str) -> Result<PathBuf, String> {
        // One line is one utterance.
        let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        writeln!(self.stdin, "{line}").and_then(|()| self.stdin.flush()).map_err(|e| format!("Piper: {e}"))?;
        let mut path = String::new();
        match self.stdout.read_line(&mut path) {
            Ok(n) if n > 0 => Ok(PathBuf::from(path.trim())),
            _ => Err("Piper stopped".into()),
        }
    }
}

fn play(path: Option<&std::path::Path>) {
    let wide: Option<Vec<u16>> = path.map(|p| p.as_os_str().encode_wide_null());
    let ptr = wide.as_ref().map_or(PCWSTR::null(), |w| PCWSTR(w.as_ptr()));
    // A null file stops whatever is playing.
    unsafe {
        let _ = PlaySoundW(ptr, None, SND_FILENAME | SND_ASYNC | SND_NODEFAULT);
    }
}

trait WideNull {
    fn encode_wide_null(&self) -> Vec<u16>;
}

impl WideNull for std::ffi::OsStr {
    fn encode_wide_null(&self) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        self.encode_wide().chain(Some(0)).collect()
    }
}

fn speaker(rx: Receiver<Job>) {
    let sapi: Option<ISpVoice> = unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        CoCreateInstance(&SpVoice, None, CLSCTX_ALL).map_err(|e| eprintln!("tts: {e}")).ok()
    };
    let (mut models, mut voice) = (PathBuf::new(), VOICES[0].to_owned());
    let mut piper: Option<Piper> = None;
    let mut last_wav: Option<PathBuf> = None;
    while let Ok(job) = rx.recv() {
        let text = match job {
            Job::Configure(m, v) => {
                (models, voice) = (m, v);
                piper = None;
                continue;
            }
            Job::Cue(path) => {
                if !speaking() {
                    play(Some(&path));
                }
                continue;
            }
            Job::Say(text) => text,
        };
        // Stop whatever is speaking, both engines. A cue that is playing goes on until the reply is ready.
        if speaking() {
            play(None);
        }
        SPEAKING_UNTIL.store(0, Relaxed);
        if let Some(sapi) = &sapi {
            let _ = unsafe { sapi.Speak(&HSTRING::new(), (SPF_ASYNC.0 | SPF_PURGEBEFORESPEAK.0) as u32, None) };
        }
        if let Some(old) = last_wav.take() {
            let _ = std::fs::remove_file(old);
        }
        if text.trim().is_empty() {
            started(vec![]);
            continue;
        }
        if voice != "windows" {
            if piper.as_ref().is_none_or(|p| p.voice != voice) {
                piper = Piper::start(&models, &voice).map_err(|e| eprintln!("tts: {e}")).ok();
            }
            if let Some(p) = &mut piper {
                match p.speak(&text) {
                    Ok(wav) => {
                        // A newer reply came in while this one was made: skip it.
                        if let Err(e) = robotise(&wav, EFFECT.load(Relaxed) as f32 / 100.0) {
                            eprintln!("tts: effect: {e}");
                        }
                        if !newer_pending(&rx, &mut models, &mut voice, &mut piper) {
                            speaking_for(wav_duration(&wav).unwrap_or_default());
                            started(wav_beats(&wav));
                            play(Some(&wav));
                        }
                        last_wav = Some(wav);
                        continue;
                    }
                    Err(e) => {
                        eprintln!("tts: {e}");
                        piper = None;
                    }
                }
            }
        }
        if let Some(sapi) = &sapi {
            // SAPI does not say how long: about 70 ms a character.
            speaking_for(Duration::from_millis(70 * text.chars().count() as u64));
            started(text_beats(&text));
            sapi_say(sapi, &text);
        }
    }
}

/// Whether a reply is waiting; settings changes met on the way are applied.
fn newer_pending(rx: &Receiver<Job>, models: &mut PathBuf, voice: &mut String, piper: &mut Option<Piper>) -> bool {
    let mut later = None;
    while let Ok(job) = rx.try_recv() {
        match job {
            Job::Configure(m, v) => {
                (*models, *voice) = (m, v);
                *piper = None;
            }
            Job::Say(t) => later = Some(t),
            // A reply is about to play: the cue is late.
            Job::Cue(_) => {}
        }
    }
    match later {
        Some(t) => {
            // Put it back to be handled by the loop.
            send(Job::Say(t));
            true
        }
        None => false,
    }
}

/// Applies the machine effect to a 16-bit PCM WAV file in place. `strength` 0 leaves it as it is.
fn robotise(path: &std::path::Path, strength: f32) -> Result<(), String> {
    if strength <= 0.0 {
        return Ok(());
    }
    let mut bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let (rate, channels, data) = wav_layout(&bytes).ok_or("not a 16-bit PCM WAV")?;
    let samples: Vec<f32> = bytes[data.clone()]
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0)
        .collect();
    // Effects work on one channel; Piper writes mono.
    if channels != 1 {
        return Ok(());
    }
    let out = effect(&samples, rate, strength);
    for (b, s) in bytes[data].chunks_exact_mut(2).zip(out) {
        b.copy_from_slice(&((s * 32767.0).round().clamp(-32768.0, 32767.0) as i16).to_le_bytes());
    }
    std::fs::write(path, bytes).map_err(|e| e.to_string())
}

/// Sample rate, channels and the byte range of the samples, for 16-bit PCM.
fn wav_layout(b: &[u8]) -> Option<(u32, u16, std::ops::Range<usize>)> {
    if b.len() < 12 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return None;
    }
    let (mut at, mut format) = (12, None);
    while at + 8 <= b.len() {
        let id = &b[at..at + 4];
        let size = u32::from_le_bytes(b[at + 4..at + 8].try_into().ok()?) as usize;
        let body = at + 8;
        if id == b"fmt " && size >= 16 {
            let tag = u16::from_le_bytes([b[body], b[body + 1]]);
            let channels = u16::from_le_bytes([b[body + 2], b[body + 3]]);
            let rate = u32::from_le_bytes(b[body + 4..body + 8].try_into().ok()?);
            let bits = u16::from_le_bytes([b[body + 14], b[body + 15]]);
            if tag != 1 || bits != 16 {
                return None;
            }
            format = Some((rate, channels));
        } else if id == b"data" {
            let (rate, channels) = format?;
            return Some((rate, channels, body..(body + size).min(b.len()) & !1));
        }
        at = body + size + (size & 1);
    }
    None
}

/// The machine voice: `strength` from 0 (none) to 1 (strongest still clear).
fn effect(x: &[f32], rate: u32, strength: f32) -> Vec<f32> {
    use std::f32::consts::TAU;
    let rate = rate as f32;
    let s = strength.clamp(0.0, 1.0);
    // Metallic: a comb filter with feedback, 2.5 ms (a ~400 Hz ladder of resonances).
    let comb_delay = (0.0025 * rate) as usize;
    let comb_gain = 0.55 * s;
    // Chorus: a second voice 12 ms behind, wandering by 2.5 ms at 0.9 Hz.
    let (chorus_mid, chorus_depth, chorus_rate, chorus_mix) = (0.012 * rate, 0.0025 * rate, 0.9, 0.35 * s);
    // Ring modulation at 90 Hz, a touch of it: the buzz of a machine voice.
    let (ring_freq, ring_mix) = (90.0, 0.22 * s);
    let mut comb = vec![0.0f32; x.len()];
    for n in 0..x.len() {
        let back = if n >= comb_delay { comb[n - comb_delay] } else { 0.0 };
        comb[n] = x[n] + comb_gain * back;
    }
    let mut out: Vec<f32> = (0..x.len())
        .map(|n| {
            let t = n as f32 / rate;
            let d = chorus_mid + chorus_depth * (TAU * chorus_rate * t).sin();
            let pos = n as f32 - d;
            let delayed = if pos >= 0.0 {
                let i = pos as usize;
                let f = pos - i as f32;
                comb[i] * (1.0 - f) + comb.get(i + 1).copied().unwrap_or(0.0) * f
            } else {
                0.0
            };
            let wet = comb[n] + chorus_mix * delayed;
            wet * (1.0 - ring_mix) + wet * ring_mix * (TAU * ring_freq * t).sin()
        })
        .collect();
    // Back to the original loudness, and never clipping.
    let peak = |v: &[f32]| v.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    let (before, after) = (peak(x), peak(&out));
    if after > 0.0 {
        let gain = (before / after).min(0.98 / after);
        out.iter_mut().for_each(|s| *s *= gain);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone() -> Vec<f32> {
        (0..22050).map(|n| 0.5 * (std::f32::consts::TAU * 220.0 * n as f32 / 22050.0).sin()).collect()
    }

    #[test]
    fn words_separated_by_silence_are_beats() {
        let rate = 16_000;
        let word = |ms: usize, amp: f32| -> Vec<f32> {
            (0..rate as usize * ms / 1000).map(|n| amp * (n as f32 * 0.2).sin()).collect()
        };
        let quiet = |ms: usize| vec![0.0f32; rate as usize * ms / 1000];
        let x: Vec<f32> = [quiet(100), word(250, 0.8), quiet(120), word(200, 0.4), quiet(150), word(300, 0.7)].concat();
        let b = super::beats(&x, rate);
        assert_eq!(b.len(), 3, "{b:?}");
        for (beat, start) in b.iter().zip([100, 470, 820]) {
            assert!((beat.0 as i32 - start).abs() <= 40, "{b:?}");
        }
        assert!(b[1].1 < b[0].1, "the quieter word is a weaker beat: {b:?}");
        assert!(super::beats(&quiet(500), rate).is_empty());
        assert_eq!(super::text_beats("Hi there, Max").iter().map(|b| b.0).collect::<Vec<_>>(), [0, 210, 700]);
    }

    #[test]
    fn no_effect_at_zero_and_no_clipping_at_full() {
        let x = tone();
        let none = effect(&x, 22050, 0.0);
        assert!(x.iter().zip(&none).all(|(a, b)| (a - b).abs() < 0.03 * 0.5 + 1e-3));
        let full = effect(&x, 22050, 1.0);
        assert_eq!(full.len(), x.len());
        assert!(full.iter().all(|s| s.abs() <= 0.98 + 1e-6));
        // Changed, but not beyond recognition: still mostly the same signal.
        let diff: f32 = x.iter().zip(&full).map(|(a, b)| (a - b).abs()).sum::<f32>() / x.len() as f32;
        assert!(diff > 0.01, "the effect did something");
    }

    #[test]
    fn wav_files_are_processed_in_place() {
        let rate = 22050u32;
        let pcm: Vec<u8> = tone().iter().flat_map(|s| ((s * 32767.0) as i16).to_le_bytes()).collect();
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + pcm.len() as u32).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(rate.to_le_bytes());
        wav.extend((rate * 2).to_le_bytes());
        wav.extend(2u16.to_le_bytes());
        wav.extend(16u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend((pcm.len() as u32).to_le_bytes());
        wav.extend(&pcm);
        let path = std::env::temp_dir().join(format!("sidekick-fx-{}.wav", std::process::id()));
        std::fs::write(&path, &wav).unwrap();
        robotise(&path, 0.6).unwrap();
        let after = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(after.len(), wav.len());
        assert_eq!(after[..44], wav[..44], "header kept");
        assert_ne!(after[44..], wav[44..], "samples changed");
    }
}

fn sapi_say(sapi: &ISpVoice, text: &str) {
    // An English voice whatever the Windows language.
    let xml = format!("<voice required=\"Language=409\">{}</voice>", escape(text));
    let flags = (SPF_ASYNC.0 | SPF_PURGEBEFORESPEAK.0 | SPF_IS_XML.0) as u32;
    if let Err(e) = unsafe { sapi.Speak(&HSTRING::from(xml), flags, None) } {
        eprintln!("tts: {e}");
    }
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

#[cfg(test)]
mod samples {
    /// Writes `<SIDEKICK_FX_WAV>` with the effect at 40% and 100% beside it, to listen to.
    #[test]
    #[ignore = "needs a Piper recording in SIDEKICK_FX_WAV"]
    fn render_samples() {
        let src = std::path::PathBuf::from(std::env::var("SIDEKICK_FX_WAV").unwrap());
        for pct in [40, 100] {
            let out = src.with_file_name(format!("fx{pct}.wav"));
            std::fs::copy(&src, &out).unwrap();
            super::robotise(&out, pct as f32 / 100.0).unwrap();
            println!("{}", out.display());
        }
    }
}
