//! Speaks the assistant's replies in English through the Windows speech engine (SAPI). One thread owns the
//! voice: COM objects stay on the thread that made them. A new reply cuts off the one being spoken.

use std::sync::{
    mpsc::{channel, Sender},
    Mutex, OnceLock,
};

use windows::{
    core::HSTRING,
    Win32::{
        Media::Speech::{ISpVoice, SpVoice, SPF_ASYNC, SPF_IS_XML, SPF_PURGEBEFORESPEAK},
        System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED},
    },
};

static VOICE: OnceLock<Mutex<Sender<String>>> = OnceLock::new();

fn sender() -> &'static Mutex<Sender<String>> {
    VOICE.get_or_init(|| {
        let (tx, rx) = channel::<String>();
        std::thread::spawn(move || {
            let voice: windows::core::Result<ISpVoice> = unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                CoCreateInstance(&SpVoice, None, CLSCTX_ALL)
            };
            let voice = match voice {
                Ok(v) => v,
                Err(e) => return eprintln!("tts: {e}"),
            };
            let flags = (SPF_ASYNC.0 | SPF_PURGEBEFORESPEAK.0 | SPF_IS_XML.0) as u32;
            for text in rx {
                // An English voice whatever the Windows language; empty text just stops speaking.
                let xml = if text.is_empty() {
                    String::new()
                } else {
                    format!("<voice required=\"Language=409\">{}</voice>", escape(&text))
                };
                if let Err(e) = unsafe { voice.Speak(&HSTRING::from(xml), flags, None) } {
                    eprintln!("tts: {e}");
                }
            }
        });
        Mutex::new(tx)
    })
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Starts speaking `text`, cutting off whatever was being spoken.
pub fn say(text: &str) {
    let _ = sender().lock().unwrap_or_else(|e| e.into_inner()).send(text.to_owned());
}

pub fn stop() {
    say("");
}
