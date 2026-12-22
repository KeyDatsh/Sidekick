//! Short sound cues, like the HUD's own small sounds: listening starts and ends, a question waits for
//! a yes or no, a protocol finished or failed, the mode changed, a reminder is due. They are made
//! here, sine tones with soft edges, written once to WAV files in the temp folder and played by the
//! voice's thread, so a cue never cuts off a reply and a reply always cuts off a cue. Setting `sound_cues`.

use std::{
    f32::consts::TAU,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        OnceLock,
    },
};

use crate::tts;

const RATE: u32 = 22_050;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cue {
    /// The microphone opened: two rising notes.
    Listen,
    /// The microphone closed: two falling notes.
    Heard,
    /// A question waits: two amber pulses.
    Authorize,
    /// A protocol finished: a bright rising chord.
    Done,
    /// Something failed: a low falling buzz.
    Error,
    /// The mode changed: one soft ping.
    Mode,
    /// A reminder or a heads-up: three quick notes.
    Alert,
}

const ALL: [Cue; 7] = [Cue::Listen, Cue::Heard, Cue::Authorize, Cue::Done, Cue::Error, Cue::Mode, Cue::Alert];

static ON: AtomicBool = AtomicBool::new(true);
static FILES: OnceLock<Option<PathBuf>> = OnceLock::new();

pub fn set_enabled(on: bool) {
    ON.store(on, Relaxed);
}

/// Plays a cue, unless cues are off or a reply is being spoken.
pub fn play(cue: Cue) {
    if !ON.load(Relaxed) {
        return;
    }
    let Some(dir) = FILES.get_or_init(write_all) else { return };
    tts::cue(dir.join(file_name(cue)));
}

fn file_name(cue: Cue) -> String {
    format!("{cue:?}.wav").to_lowercase()
}

/// Writes every cue to the temp folder; None when it cannot (then there are no cues).
fn write_all() -> Option<PathBuf> {
    let dir = std::env::temp_dir().join(format!("sidekick-cues-{}", env!("CARGO_PKG_VERSION")));
    std::fs::create_dir_all(&dir).map_err(|e| eprintln!("cues: {e}")).ok()?;
    for cue in ALL {
        if let Err(e) = write_wav(&dir.join(file_name(cue)), &render(cue)) {
            eprintln!("cues: {e}");
            return None;
        }
    }
    Some(dir)
}

/// A note: frequency from `f0` gliding to `f1`, starting at `at` seconds, lasting `len`, with a quick
/// attack and an exponential fade. A soft octave above gives it the HUD's glassy sound.
struct Note {
    at: f32,
    len: f32,
    f0: f32,
    f1: f32,
    gain: f32,
}

fn note(at: f32, len: f32, f0: f32, f1: f32, gain: f32) -> Note {
    Note { at, len, f0, f1, gain }
}

fn notes(cue: Cue) -> Vec<Note> {
    match cue {
        Cue::Listen => vec![note(0.0, 0.07, 880.0, 990.0, 0.5), note(0.075, 0.11, 1320.0, 1400.0, 0.5)],
        Cue::Heard => vec![note(0.0, 0.07, 1320.0, 1250.0, 0.45), note(0.075, 0.11, 880.0, 820.0, 0.45)],
        Cue::Authorize => vec![note(0.0, 0.12, 660.0, 660.0, 0.5), note(0.17, 0.16, 660.0, 700.0, 0.5)],
        Cue::Done => vec![
            note(0.0, 0.32, 523.0, 523.0, 0.3),
            note(0.05, 0.3, 784.0, 784.0, 0.28),
            note(0.1, 0.36, 1047.0, 1060.0, 0.26),
        ],
        Cue::Error => vec![note(0.0, 0.14, 330.0, 300.0, 0.5), note(0.15, 0.22, 262.0, 220.0, 0.5)],
        Cue::Mode => vec![note(0.0, 0.2, 740.0, 760.0, 0.45)],
        Cue::Alert => vec![
            note(0.0, 0.08, 988.0, 988.0, 0.45),
            note(0.1, 0.08, 1175.0, 1175.0, 0.45),
            note(0.2, 0.16, 1480.0, 1480.0, 0.45),
        ],
    }
}

fn render(cue: Cue) -> Vec<f32> {
    let notes = notes(cue);
    let end = notes.iter().map(|n| n.at + n.len).fold(0.0, f32::max) + 0.02;
    let mut out = vec![0.0f32; (end * RATE as f32) as usize];
    for n in &notes {
        let start = (n.at * RATE as f32) as usize;
        let count = (n.len * RATE as f32) as usize;
        let mut phase = 0.0f32;
        for i in 0..count {
            let t = i as f32 / RATE as f32;
            let k = t / n.len;
            let f = n.f0 + (n.f1 - n.f0) * k;
            phase += TAU * f / RATE as f32;
            let attack = (t / 0.006).min(1.0);
            let fade = (-4.0 * k).exp() * (1.0 - k).powf(0.5);
            let s = phase.sin() + 0.25 * (2.0 * phase).sin() + 0.08 * (3.0 * phase).sin();
            if let Some(o) = out.get_mut(start + i) {
                *o += n.gain * attack * fade * s;
            }
        }
    }
    // Never louder than a third of full scale: cues sit under the voice.
    let peak = out.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    if peak > 0.0 {
        let scale = 0.33 / peak;
        out.iter_mut().for_each(|s| *s *= scale);
    }
    out
}

fn write_wav(path: &Path, samples: &[f32]) -> std::io::Result<()> {
    let data_len = (samples.len() * 2) as u32;
    let mut b = Vec::with_capacity(44 + data_len as usize);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data_len).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes()); // PCM
    b.extend_from_slice(&1u16.to_le_bytes()); // mono
    b.extend_from_slice(&RATE.to_le_bytes());
    b.extend_from_slice(&(RATE * 2).to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        b.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    std::fs::write(path, b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cues_are_short_quiet_and_valid_wavs() {
        let dir = std::env::temp_dir().join("sidekick-cues-test");
        std::fs::create_dir_all(&dir).unwrap();
        for cue in ALL {
            let samples = render(cue);
            let secs = samples.len() as f32 / RATE as f32;
            assert!(secs > 0.05 && secs < 0.6, "{cue:?} lasts {secs} s");
            let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            assert!(peak > 0.3 && peak <= 0.34, "{cue:?} peak {peak}");
            let path = dir.join(file_name(cue));
            write_wav(&path, &samples).unwrap();
            let bytes = std::fs::read(&path).unwrap();
            assert_eq!(&bytes[..4], b"RIFF");
            assert_eq!(bytes.len(), 44 + samples.len() * 2);
        }
    }
}
