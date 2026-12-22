//! Speaks the assistant's replies in English. The voice is Piper, a neural voice that runs on this PC
//! (`<models>/piper/piper.exe` and `<models>/piper/voices/<voice>.onnx`), kept running so each reply
//! starts at once; it writes a WAV per line, which winmm plays. Without Piper, or with the voice set to
//! "windows", the Windows speech engine (SAPI) speaks instead. One thread owns the voice; a new reply
//! cuts off the one being spoken.

use std::{
    io::{BufRead, BufReader, Write},
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{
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
    /// Where Piper lives and which voice to use ("windows": SAPI).
    Configure(PathBuf, String),
}

static VOICE: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();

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

/// `models`: the folder with `piper/`; `voice`: one of [`VOICES`], or "windows".
pub fn configure(models: PathBuf, voice: &str) {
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
            Job::Say(text) => text,
        };
        // Stop whatever is speaking, both engines.
        play(None);
        if let Some(sapi) = &sapi {
            let _ = unsafe { sapi.Speak(&HSTRING::new(), (SPF_ASYNC.0 | SPF_PURGEBEFORESPEAK.0) as u32, None) };
        }
        if let Some(old) = last_wav.take() {
            let _ = std::fs::remove_file(old);
        }
        if text.trim().is_empty() {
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
                        if !newer_pending(&rx, &mut models, &mut voice, &mut piper) {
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
