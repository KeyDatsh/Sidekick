//! Voice mode (`--voice`): commands for the assistant, in English or Ukrainian.
//!
//! Push to talk: what is said while the voice key is held (`listen_down` / `listen_up` on stdin)
//! is recognised when the key comes up. Wake word (`wake_on` / `wake_off`): every phrase on the
//! microphone is recognised, and one that starts with "Jarvis" is a command; "Jarvis" alone makes
//! the next phrase the command.

use std::{
    path::Path,
    sync::mpsc::{Receiver, RecvTimeoutError, Sender},
    time::{Duration, Instant},
};

use serde::Serialize;

use crate::{
    audio::{Source, To16k},
    open, send,
    segmenter::{Segmenter, Step, WINDOW},
    speech::{self, Speech},
    Event, Pause, Res, IDLE,
};

/// After "Jarvis" alone, how long the next phrase counts as the command.
const AWAKE: Duration = Duration::from_secs(8);
/// How often the microphone's loudness is sent while listening, for the Core to follow.
const LEVEL_EVERY: Duration = Duration::from_millis(70);

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Msg<'a> {
    Loading,
    Ready { mic: &'a str },
    /// What is said so far while the key is held.
    Hearing { text: &'a str },
    /// A finished command; empty when nothing was understood. `wake`: it came after the wake word.
    /// `other`: the reading in the other language when it differs, for the assistant to weigh.
    Heard { text: &'a str, other: &'a str, wake: bool },
    /// The wake word alone: listening for the command.
    Awake,
    /// The key was held but the microphone gave only silence: muted, or taken by another app.
    Silent,
    /// How loud the microphone is while a command is being listened to, 0 to 1.
    Level { level: f32 },
}

/// Loudness of 16 kHz samples, 0 to 1: -50 dBFS and below is 0, -10 dBFS and above is 1.
pub fn level(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt();
    ((20.0 * rms.max(1e-6).log10() + 50.0) / 40.0).clamp(0.0, 1.0)
}

/// The command after the wake word, if `text` starts with it: Some("") for the wake word alone.
pub fn after_wake(text: &str) -> Option<String> {
    let lower = text.to_lowercase();
    let mut rest = lower.trim_start_matches(|c: char| !c.is_alphanumeric());
    for greeting in ["hey ", "hi ", "ok ", "okay ", "гей ", "ей "] {
        rest = rest.strip_prefix(greeting).unwrap_or(rest);
    }
    let word = ["jarvis", "джарвіс", "джарвис", "jervis", "jarvys"].into_iter().find(|w| rest.starts_with(w))?;
    // Keep the original case of the command: skip as many characters of `text` as were matched.
    let skipped = lower.chars().count() - rest.chars().count() + word.chars().count();
    let command: String = text.chars().skip(skipped).collect();
    // "Jarvisian" is not the wake word.
    if command.chars().next().is_some_and(char::is_alphanumeric) {
        return None;
    }
    Some(command.trim_matches(|c: char| !c.is_alphanumeric()).to_owned()
        + if command.trim_end().ends_with('?') { "?" } else { "" })
}

pub fn run(models: &Path, mic: &Source, lang: &str, tx: Sender<Event>, rx: Receiver<Event>) -> Res<()> {
    send(Msg::Loading);
    let missing: Vec<&str> = speech::VOICE.into_iter().filter(|f| !models.join(f).exists()).collect();
    if !missing.is_empty() {
        return Err(format!("Missing in {}: {}", models.display(), missing.join(", ")).into());
    }
    let mut speech = Speech::load(models, false)?;
    speech.prefer = match lang {
        "uk" => Some(speech::Lang::Uk),
        "en" => Some(speech::Lang::En),
        _ => None,
    };
    eprintln!("voice: language {lang}");
    let capture = open(mic, &tx, Event::Mic)?;
    drop(tx);
    eprintln!("voice: microphone {} at {} Hz", capture.device, capture.rate);
    send(Msg::Ready { mic: &capture.device });

    let mut to16k = To16k::new(capture.rate)?;
    let mut held = Pause::default();
    let mut seg = Segmenter::default();
    let mut wake = false;
    let mut awake_until: Option<Instant> = None;
    let mut loud: Vec<f32> = vec![];
    let mut level_at = Instant::now();
    loop {
        let mut events = vec![];
        match rx.recv_timeout(IDLE) {
            Ok(e) => events.push(e),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err("The microphone stopped: was it unplugged?".into()),
        }
        events.extend(rx.try_iter());
        if level_at.elapsed() >= LEVEL_EVERY && !loud.is_empty() {
            send(Msg::Level { level: (level(&loud) * 100.0).round() / 100.0 });
            loud.clear();
            level_at = Instant::now();
        }
        let mut finished = vec![];
        for event in events {
            match event {
                Event::Mic(chunk) => {
                    let s = to16k.push(&chunk)?;
                    if held.held.is_some() || awake_until.is_some_and(|t| Instant::now() < t) {
                        loud.extend_from_slice(&s);
                    }
                    held.push(&s);
                    if wake {
                        seg.push(&s);
                    }
                }
                Event::Down => held.down(0),
                Event::Up => match held.up() {
                    Some((audio, _)) => finished.push(audio),
                    None => send(Msg::Heard { text: "", other: "", wake: false }),
                },
                Event::Wake(on) => {
                    wake = on;
                    seg = Segmenter::default();
                    awake_until = None;
                }
                Event::Vocab(words) => {
                    eprintln!("voice: expecting {words}");
                    speech.vocab = words;
                }
                Event::Call(_) => {}
            }
        }
        for audio in finished {
            let peak = audio.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            if peak < speech::SILENT {
                eprintln!("voice: {:.1} s of silence from the microphone", audio.len() as f32 / 16_000.0);
                send(Msg::Silent);
                continue;
            }
            let t = Instant::now();
            let (text, other) = speech.readings(&audio)?;
            eprintln!("voice: {:.1} s command in {} ms", audio.len() as f32 / 16_000.0, t.elapsed().as_millis());
            send(Msg::Heard { text: &text, other: &other, wake: false });
        }
        if let Some((audio, _)) = held.partial() {
            let text = speech.command(&audio)?;
            send(Msg::Hearing { text: &text });
        }

        if !wake || seg.fresh() < 3 * WINDOW {
            continue;
        }
        let probs = speech.vad(seg.tail())?;
        if let Step::Final { audio, .. } = seg.step(&probs) {
            let (text, other) = speech.readings(&audio)?;
            if text.is_empty() {
                continue;
            }
            match after_wake(&text) {
                Some(command) if command.is_empty() => {
                    awake_until = Some(Instant::now() + AWAKE);
                    send(Msg::Awake);
                }
                Some(command) => {
                    awake_until = None;
                    let other = after_wake(&other).unwrap_or(other);
                    send(Msg::Heard { text: &command, other: &other, wake: true });
                }
                None if awake_until.is_some_and(|t| Instant::now() < t) => {
                    awake_until = None;
                    send(Msg::Heard { text: &text, other: &other, wake: true });
                }
                None => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{after_wake, level};

    #[test]
    fn loudness_runs_from_silence_to_shouting() {
        assert_eq!(level(&[]), 0.0);
        assert_eq!(level(&[0.0; 160]), 0.0);
        let speech: Vec<f32> = (0..1600).map(|i| 0.05 * (i as f32 * 0.2).sin()).collect();
        let l = level(&speech);
        assert!(l > 0.4 && l < 0.8, "{l}");
        assert_eq!(level(&[0.9; 160]), 1.0);
    }

    #[test]
    fn the_wake_word_starts_a_command() {
        assert_eq!(after_wake("Jarvis, what's on today?").as_deref(), Some("what's on today?"));
        assert_eq!(after_wake("Hey Jarvis. Add a task.").as_deref(), Some("Add a task"));
        assert_eq!(after_wake("Джарвіс, додай задачу").as_deref(), Some("додай задачу"));
        assert_eq!(after_wake("Jarvis.").as_deref(), Some(""));
        assert_eq!(after_wake("I told Jarvis to do it"), None);
        assert_eq!(after_wake("Jarvisian ideas"), None);
    }
}
