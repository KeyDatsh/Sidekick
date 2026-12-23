//! The models: one Whisper for both directions, Silero VAD, and two Opus-MT translators.

use std::path::Path;

use ct2rs::{tokenizers::sentencepiece::Tokenizer, ComputeType, Config, Device, TranslationOptions, Translator};
use whisper_rs::{
    FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperState, WhisperVadContext,
    WhisperVadContextParams,
};

use crate::{
    segmenter::{RATE, WINDOW},
    Res,
};

pub const WHISPER: &str = "ggml-large-v3-turbo.bin";
pub const VAD: &str = "ggml-silero-v6.2.0.bin";
/// Subtitles, EN→UK. Covers several languages: the `>>ukr<<` prefix picks Ukrainian.
pub const EN_UK: &str = "opus-mt-tc-big-en-zle";
/// Pause mode, UK→EN.
pub const UK_EN: &str = "opus-mt-tc-big-zle-en";
pub const ALL: [&str; 4] = [WHISPER, VAD, EN_UK, UK_EN];
/// Voice commands need no translation.
pub const VOICE: [&str; 2] = [WHISPER, VAD];

#[derive(Clone, Copy, PartialEq)]
pub enum Lang {
    En,
    Uk,
}

pub struct Speech {
    // `state` borrows from the context inside whisper.cpp; keep the context alive alongside.
    _whisper: WhisperContext,
    state: WhisperState,
    vad: WhisperVadContext,
    vad_path: String,
    /// Words to expect, as Whisper's initial prompt: names it would otherwise spell by ear.
    pub vocab: String,
    /// Voice commands: the language the user speaks. Its reading is the command, the other one only a
    /// hint for the assistant. None: the more confident reading wins.
    pub prefer: Option<Lang>,
    /// None in voice mode: commands are not translated.
    en_uk: Option<Translator<Tokenizer>>,
    uk_en: Option<Translator<Tokenizer>>,
}

impl Speech {
    /// `translate`: false for voice commands, which need only Whisper and the VAD.
    pub fn load(models: &Path, translate: bool) -> Res<Speech> {
        let path = |f: &str| models.join(f).to_string_lossy().into_owned();
        let mut params = WhisperContextParameters::default();
        params.flash_attn(true);
        let whisper = WhisperContext::new_with_params(&path(WHISPER), params)?;
        let state = whisper.create_state()?;
        let mut vad_params = WhisperVadContextParams::new();
        // Tiny model, called every ~100 ms: GPU launches would cost more than they save.
        vad_params.set_use_gpu(false);
        vad_params.set_n_threads(2);
        let vad = WhisperVadContext::new(&path(VAD), vad_params)?;
        let config = Config { device: Device::CUDA, compute_type: ComputeType::INT8_FLOAT16, ..Config::default() };
        let translator = |name: &str| -> Res<Translator<Tokenizer>> {
            let dir = path(name);
            Ok(Translator::with_tokenizer(&dir, Tokenizer::new(&dir)?, &config)?)
        };
        let mut speech = Speech {
            _whisper: whisper,
            state,
            vad,
            vad_path: path(VAD),
            vocab: String::new(),
            prefer: None,
            en_uk: if translate { Some(translator(EN_UK)?) } else { None },
            uk_en: if translate { Some(translator(UK_EN)?) } else { None },
        };
        // The first calls on the GPU are slow: get them out of the way before the meeting starts.
        for _ in 0..2 {
            speech.recognise(&vec![0.0; RATE * 2], Lang::En)?;
            if translate {
                speech.translate("Hello.", Lang::En)?;
                speech.translate("Привіт.", Lang::Uk)?;
            }
        }
        Ok(speech)
    }

    /// Speech probability per Silero window of `audio`.
    pub fn vad(&mut self, audio: &[f32]) -> Res<Vec<f32>> {
        self.vad.detect_speech(audio)?;
        Ok(self.vad.probabilities().iter().take(audio.len() / WINDOW).copied().collect())
    }

    /// Text in `lang`. For Ukrainian (pause mode) Silero first drops the silence around the
    /// phrase: the key is held before and after speaking, and Whisper invents words for silence.
    pub fn recognise(&mut self, audio: &[f32], lang: Lang) -> Res<String> {
        Ok(self.run(audio, lang)?.0)
    }

    /// A voice command in English or Ukrainian. Recognised in both, keeping the more confident
    /// reading: Whisper's own language guess is unreliable on short phrases (it takes English
    /// for Russian), and a wrong guess gives a transliteration instead of the words.
    pub fn command(&mut self, audio: &[f32]) -> Res<String> {
        Ok(self.readings(audio)?.0)
    }

    /// The more likely reading of a command, and the other one when it says something different:
    /// the assistant can tell from the context which was meant.
    pub fn readings(&mut self, audio: &[f32]) -> Res<(String, String)> {
        let peak = audio.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        if peak < SILENT {
            // Nothing came from the microphone: muted, or taken by another app.
            return Ok((String::new(), String::new()));
        }
        let audio = louder(audio);
        let (en, en_score) = self.run_command(&audio, Lang::En)?;
        let (uk, uk_score) = self.run_command(&audio, Lang::Uk)?;
        eprintln!("voice: peak {:.0} dBFS, en {en_score:.2} «{en}», uk {uk_score:.2} «{uk}»", 20.0 * peak.log10());
        // Whisper told to write Ukrainian but writing Latin ("Ég er stór") heard no Ukrainian.
        let cyrillic = |s: &str| s.chars().any(|c| ('\u{400}'..='\u{4ff}').contains(&c));
        let uk = if !uk.is_empty() && !cyrillic(&uk) && uk_score < -0.6 { String::new() } else { uk };
        // A reading it was unsure of is a transliteration or a guess: not worth showing to the assistant.
        let (en, en_score) = if en_score < -0.6 { (String::new(), f32::MIN) } else { (en, en_score) };
        let (text, other) = match self.prefer {
            // The user's language, unless it heard nothing at all.
            Some(Lang::Uk) => if uk.is_empty() || is_hallucination(&uk) { (en, uk) } else { (uk, en) },
            Some(Lang::En) => if en.is_empty() || is_hallucination(&en) { (uk, en) } else { (en, uk) },
            None => {
                // Ukrainian heard as English comes out transliterated ("Tepar vy dajte zadaci"): letters
                // English does not have mean the English reading is wrong, whatever its score.
                let english = !en.chars().any(|c| c.is_alphabetic() && !c.is_ascii());
                if english && en_score >= uk_score { (en, uk) } else { (uk, en) }
            }
        };
        if is_hallucination(&text) {
            return Ok((String::new(), String::new()));
        }
        let same = |a: &str, b: &str| {
            let words = |s: &str| s.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
            words(a) == words(b)
        };
        let other = if other.is_empty() || is_hallucination(&other) || same(&text, &other) { String::new() } else { other };
        Ok((text, other))
    }

    /// A command: the silence around it dropped in both languages, as Whisper invents words for it.
    fn run_command(&mut self, audio: &[f32], lang: Lang) -> Res<(String, f32)> {
        self.run_with(audio, lang, true)
    }

    /// The text and how sure Whisper was of it: the mean log probability of its tokens.
    fn run(&mut self, audio: &[f32], lang: Lang) -> Res<(String, f32)> {
        self.run_with(audio, lang, lang == Lang::Uk)
    }

    fn run_with(&mut self, audio: &[f32], lang: Lang, vad: bool) -> Res<(String, f32)> {
        let mut p = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        p.set_language(Some(if lang == Lang::En { "en" } else { "uk" }));
        p.set_no_timestamps(true);
        p.set_no_context(true);
        if !self.vocab.is_empty() {
            p.set_initial_prompt(&self.vocab);
        }
        p.set_suppress_blank(true);
        // Drops "[Music]", "(laughs)" and the like.
        p.set_suppress_nst(true);
        p.set_print_progress(false);
        p.set_print_realtime(false);
        p.set_print_timestamps(false);
        if vad {
            p.set_vad_model_path(Some(&self.vad_path));
            p.enable_vad(true);
        }
        self.state.full(p, audio)?;
        let mut text = String::new();
        let (mut sum, mut n) = (0.0f32, 0);
        for segment in self.state.as_iter() {
            text.push_str(&segment.to_str_lossy()?);
            for i in 0..segment.n_tokens() {
                if let Some(token) = segment.get_token(i) {
                    sum += token.token_probability().max(1e-6).ln();
                    n += 1;
                }
            }
        }
        Ok((clean(&text), if n == 0 { f32::MIN } else { sum / n as f32 }))
    }

    /// `from`: the language of `text`; the result is in the other one.
    pub fn translate(&self, text: &str, from: Lang) -> Res<String> {
        let options = TranslationOptions::<String, String> { beam_size: 2, ..Default::default() };
        let missing = || -> Box<dyn std::error::Error> { "translation models not loaded".into() };
        let out = match from {
            Lang::En => {
                self.en_uk.as_ref().ok_or_else(missing)?.translate_batch_with_source_prefix(
                    &[text],
                    &[vec![">>ukr<<"]],
                    &options,
                    None,
                )?
            }
            Lang::Uk => self.uk_en.as_ref().ok_or_else(missing)?.translate_batch(&[text], &options, None)?,
        };
        Ok(out.into_iter().next().map(|r| r.0).unwrap_or_default())
    }
}

/// Below this peak (-66 dBFS) the microphone gave silence.
pub const SILENT: f32 = 5e-4;

/// A quiet recording raised to a normal level: Whisper hears a far or quiet microphone badly and fills
/// what it cannot hear with subtitle lines. At most 12 times louder, so noise stays noise.
pub fn louder(audio: &[f32]) -> Vec<f32> {
    let peak = audio.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    let gain = if peak > 1e-4 { (0.7 / peak).clamp(1.0, 12.0) } else { 1.0 };
    audio.iter().map(|s| (s * gain).clamp(-1.0, 1.0)).collect()
}

/// Whisper's output without what it adds to non-speech: bracketed notes and lone punctuation.
/// What Whisper writes for silence or noise: lines from the subtitles it was trained on.
pub fn is_hallucination(text: &str) -> bool {
    let t: String = text.to_lowercase().chars().filter(|c| c.is_alphabetic() || *c == ' ').collect();
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    const KNOWN: [&str; 14] = [
        "дякую за перегляд", "дякую за увагу", "спасибо за просмотр", "продовження в наступній серії",
        "субтитри", "субтитры", "редактор субтитрів", "підписуйтесь на канал", "thank you for watching",
        "thanks for watching", "please subscribe", "subtitles by", "thank you", "you",
    ];
    KNOWN.iter().any(|k| t == *k || (k.len() > 12 && t.starts_with(k)))
}

pub fn clean(text: &str) -> String {
    let mut out = String::new();
    let mut depth = 0;
    for c in text.chars() {
        match c {
            '[' | '(' => depth += 1,
            ']' | ')' if depth > 0 => depth -= 1,
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    let mut out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    for p in [".", ",", "?", "!"] {
        out = out.replace(&format!(" {p}"), p);
    }
    if out.chars().any(char::is_alphanumeric) {
        out
    } else {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::{clean, is_hallucination, louder};

    #[test]
    fn a_quiet_recording_is_raised_but_noise_is_not_blown_up() {
        let quiet = louder(&[0.07, -0.035]);
        assert!((quiet[0] - 0.7).abs() < 1e-4 && (quiet[1] + 0.35).abs() < 1e-4);
        assert_eq!(louder(&[0.9, -0.5]), vec![0.9, -0.5], "loud enough already");
        assert!((louder(&[0.001])[0] - 0.012).abs() < 1e-6, "at most 12 times");
    }

    #[test]
    fn subtitle_lines_from_silence_are_dropped() {
        assert!(is_hallucination("Дякую за перегляд!"));
        assert!(is_hallucination("Thank you."));
        assert!(is_hallucination("Субтитри зроблені спільнотою Amara.org"));
        assert!(!is_hallucination("Дякую, додай задачу на завтра."));
        assert!(!is_hallucination("Thank you, now open the report."));
    }

    #[test]
    fn whisper_noise_notes_are_dropped() {
        assert_eq!(clean(" [Music] Hello  there (laughs)."), "Hello there.");
        assert_eq!(clean(" [BLANK_AUDIO]"), "");
        assert_eq!(clean(" ..."), "");
    }
}
