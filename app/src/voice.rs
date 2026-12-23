//! Voice commands: a second copy of the speech worker in `--voice` mode (Whisper and the VAD only,
//! about 1.6 GB of video memory) runs while voice is on in the settings. Holding the voice key records
//! a command; with the wake word on, "Jarvis, …" anywhere does too. What is heard goes to the assistant,
//! or answers its yes-or-no question.

use std::{
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{Mutex, MutexGuard},
};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};

use crate::{agent, tts, App};

#[derive(Deserialize, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Msg {
    Loading,
    Ready { mic: String },
    Hearing { text: String },
    Heard {
        text: String,
        #[serde(default)]
        other: String,
        wake: bool,
    },
    Awake,
    /// Only silence came from the microphone while the key was held.
    Silent,
    Level { level: f32 },
    Error { message: String },
}

#[derive(Serialize, Clone, Default, Debug)]
pub struct Status {
    pub running: bool,
    pub ready: bool,
    pub note: String,
    pub error: bool,
}

#[derive(Default)]
pub struct VoiceState {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    status: Status,
    wake: bool,
    /// Counts starts, so a stopped worker's last lines are ignored.
    generation: u64,
}

impl VoiceState {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn status(&self) -> Status {
        self.lock().status.clone()
    }
}

fn set_status(handle: &AppHandle, inner: &mut Inner, status: Status) {
    inner.status = status.clone();
    let _ = handle.emit("voice_status", status);
}

fn send(inner: &mut Inner, line: &str) -> bool {
    let Some(stdin) = &mut inner.stdin else { return false };
    stdin.write_all(format!("{line}\n").as_bytes()).and_then(|()| stdin.flush()).is_ok()
}

/// Starts the worker if it is not running. `wake`: listen for "Jarvis".
pub fn start(handle: &AppHandle, models: PathBuf, mic: &str, language: &str, wake: bool) -> Result<(), String> {
    let app = handle.state::<App>();
    let mut inner = app.voice.lock();
    inner.wake = wake;
    if inner.child.is_some() {
        send(&mut inner, if wake { "wake_on" } else { "wake_off" });
        return Ok(());
    }
    let mut command = Command::new(crate::meeting::worker_path()?);
    command.arg("--models").arg(&models).arg("--voice").arg("--lang").arg(language);
    if !mic.trim().is_empty() {
        command.arg("--mic").arg(mic.trim());
    }
    // For testing: a recording in place of the microphone.
    if let Some(wav) = std::env::var_os("SIDEKICK_VOICE_WAV") {
        command.arg("--mic-wav").arg(wav);
    }
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(app.data_dir.join("voice.log"))
        .map_err(|e| e.to_string())?;
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(log);
    crate::meeting::cuda_path(&mut command);
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command.spawn().map_err(|e| format!("Could not start voice recognition: {e}"))?;
    let stdout = child.stdout.take().ok_or("no stdout")?;
    inner.stdin = child.stdin.take();
    inner.child = Some(child);
    inner.generation += 1;
    let generation = inner.generation;
    set_status(handle, &mut inner, Status { running: true, ready: false, note: "Loading the speech model…".into(), error: false });
    drop(inner);

    let handle = handle.clone();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            match serde_json::from_str::<Msg>(&line) {
                Ok(msg) => on_message(&handle, generation, msg),
                Err(e) => eprintln!("voice worker: {e}: {line}"),
            }
        }
        exited(&handle, generation);
    });
    Ok(())
}

fn on_message(handle: &AppHandle, generation: u64, msg: Msg) {
    // Many a second: straight to the windows, without the lock.
    if let Msg::Level { level } = msg {
        let _ = handle.emit("mic_level", level);
        return;
    }
    let app = handle.state::<App>();
    let mut inner = app.voice.lock();
    if inner.generation != generation {
        return;
    }
    match msg {
        Msg::Loading => {}
        Msg::Ready { mic } => {
            let wake = inner.wake;
            if wake {
                send(&mut inner, "wake_on");
            }
            let words = vocab(&app);
            if !words.is_empty() {
                send(&mut inner, &format!("vocab {words}"));
            }
            let note = format!("Listening on {mic}{}", if wake { ". Say “Jarvis, …”" } else { "" });
            set_status(handle, &mut inner, Status { running: true, ready: true, note, error: false });
        }
        Msg::Level { .. } => {}
        Msg::Error { message } => set_status(handle, &mut inner, Status { running: true, ready: false, note: message, error: true }),
        Msg::Hearing { text } => {
            drop(inner);
            agent::set_listening(handle, Some(text));
        }
        Msg::Silent => {
            drop(inner);
            agent::set_listening(handle, None);
            tts::say("I hear nothing from the microphone. Is it muted, or used by another app?");
        }
        Msg::Awake => {
            drop(inner);
            agent::set_listening(handle, Some(String::new()));
            tts::say("Yes?");
        }
        Msg::Heard { text, other, wake } => {
            drop(inner);
            if wake {
                crate::cues::play(crate::cues::Cue::Heard);
            }
            agent::set_listening(handle, None);
            if text.trim().is_empty() {
                if !wake {
                    tts::say("Sorry, I didn't catch that.");
                }
                return;
            }
            if other.trim().is_empty() || agent::view(handle).confirm.is_some() {
                agent::submit(handle, text);
            } else {
                // Two readings of the same words: Claude picks the one that makes sense.
                // The chat shows only what was heard; the second reading is for Claude alone.
                let shown = text.clone();
                agent::submit_with(handle, format!("{text}\n[Speech recognition also heard: {other}]"), &shown);
            }
        }
    }
}

fn exited(handle: &AppHandle, generation: u64) {
    let app = handle.state::<App>();
    let mut inner = app.voice.lock();
    if inner.generation != generation {
        return;
    }
    inner.stdin = None;
    let code = inner.child.take().and_then(|mut c| c.wait().ok()).and_then(|s| s.code());
    let mut status = Status { running: false, ready: false, ..inner.status.clone() };
    if !status.error {
        status.note = format!("Voice recognition stopped (code {}). Details in voice.log.", code.map_or("?".into(), |c| c.to_string()));
        status.error = true;
    }
    set_status(handle, &mut inner, status);
}

/// A hint for Whisper with the names of projects and clients, which it would spell by ear.
fn vocab(app: &App) -> String {
    let projects = app.db().projects().unwrap_or_default();
    let mut names: Vec<String> = vec!["Jarvis".into(), "Sidekick".into()];
    for p in projects {
        for n in [p.name, p.client] {
            let n = n.replace(['\n', '\r'], " ").trim().to_owned();
            if !n.is_empty() && !names.contains(&n) {
                names.push(n);
            }
        }
    }
    format!("{}.", names.join(", "))
}

/// The projects changed: the names Whisper expects follow.
pub fn refresh_vocab(handle: &AppHandle) {
    let app = handle.state::<App>();
    let words = vocab(&app);
    send(&mut app.voice.lock(), &format!("vocab {words}"));
}

pub fn stop(handle: &AppHandle) {
    let app = handle.state::<App>();
    let mut inner = app.voice.lock();
    inner.generation += 1;
    inner.stdin = None;
    if let Some(mut child) = inner.child.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    set_status(handle, &mut inner, Status::default());
}

/// The voice key went down or up.
pub fn key(handle: &AppHandle, down: bool) {
    let app = handle.state::<App>();
    let mut inner = app.voice.lock();
    if down {
        tts::stop();
    }
    let (running, ready) = (inner.status.running, inner.status.ready);
    let sent = ready && send(&mut inner, if down { "listen_down" } else { "listen_up" });
    drop(inner);
    if sent {
        crate::cues::play(if down { crate::cues::Cue::Listen } else { crate::cues::Cue::Heard });
    }
    if down {
        if sent {
            agent::set_listening(handle, Some(String::new()));
        } else if !running {
            tts::say("Voice commands are off. Turn them on in the settings.");
        } else if !ready {
            tts::say("One moment, the speech model is still loading.");
        } else {
            tts::say("Voice recognition is not responding.");
        }
    }
}
