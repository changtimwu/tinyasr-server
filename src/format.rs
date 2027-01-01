//! Words -> text, segments and subtitles.

use std::fmt::Write;

use tinyasr::Word;

/// A segment ends after this long even inside a sentence (s), to stay readable as a subtitle.
const MAX_SEGMENT: f32 = 7.0;
/// A pause this long ends a segment (s).
const PAUSE: f32 = 1.0;

/// Chinese and Japanese characters and punctuation: no space between two of them.
fn is_cjk(c: char) -> bool {
    matches!(c, '\u{3000}'..='\u{30ff}' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{ff00}'..='\u{ffef}' | '\u{20000}'..='\u{3ffff}')
}

/// TinyASR cuts words at spaces, so Japanese comes as one "word" of several sentences. Cuts those after each 。？！;
/// the times inside are estimated from the number of characters.
pub fn split_sentences(w: Word) -> Vec<Word> {
    let parts: Vec<&str> = w.text.split_inclusive(['。', '？', '！']).collect();
    if parts.len() < 2 {
        return vec![w];
    }
    let per_char = (w.end - w.start) / w.text.chars().count() as f32;
    let mut out: Vec<Word> = Vec::new();
    let mut at = 0;
    for p in parts {
        let n = p.chars().count();
        // closing marks stay with their sentence
        match out.last_mut() {
            Some(last) if p.chars().all(|c| !c.is_alphanumeric()) => {
                last.text.push_str(p);
                last.end = w.start + per_char * (at + n) as f32;
            }
            _ => out.push(Word { text: p.into(), start: w.start + per_char * at as f32, end: w.start + per_char * (at + n) as f32, join: w.join || at > 0 }),
        }
        at += n;
    }
    out
}

/// Appends words to `text`, with spaces where the language writes them.
pub fn append(text: &mut String, words: &[Word]) {
    for w in words {
        let unspaced = |c: Option<char>| c.is_some_and(is_cjk);
        if !w.join && !text.is_empty() && !(unspaced(text.chars().last()) && unspaced(w.text.chars().next())) {
            text.push(' ');
        }
        text.push_str(&w.text);
    }
}

pub fn text(words: &[Word]) -> String {
    let mut s = String::new();
    append(&mut s, words);
    s
}

fn ends_sentence(word: &str) -> bool {
    word.trim_end_matches(['"', '\'', '”', '’', '»', ')', '」', '』']).ends_with(['.', '?', '!', '…', '。', '？', '！', '।', '؟', '۔', '።', '။', '។'])
}

/// Sentences, cut further at pauses and at `MAX_SEGMENT`.
pub fn segments(words: &[Word]) -> Vec<&[Word]> {
    let mut out = Vec::new();
    let mut from = 0;
    for i in 1..=words.len() {
        let cut = match words.get(i) {
            None => true,
            Some(next) => ends_sentence(&words[i - 1].text) || next.start - words[i - 1].end >= PAUSE || next.end - words[from].start > MAX_SEGMENT,
        };
        if cut {
            out.push(&words[from..i]);
            from = i;
        }
    }
    out
}

fn time(s: f32, decimal: char) -> String {
    let ms = (s.max(0.0) as f64 * 1000.0).round() as u64;
    format!("{:02}:{:02}:{:02}{decimal}{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

pub fn srt(words: &[Word]) -> String {
    let mut s = String::new();
    for (i, g) in segments(words).iter().enumerate() {
        let _ = write!(s, "{}\n{} --> {}\n{}\n\n", i + 1, time(g[0].start, ','), time(g[g.len() - 1].end, ','), text(g));
    }
    s
}

pub fn vtt(words: &[Word]) -> String {
    let mut s = String::from("WEBVTT\n\n");
    for g in segments(words) {
        // the only characters with a meaning in WebVTT text
        let t = text(g).replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        let _ = write!(s, "{} --> {}\n{t}\n\n", time(g[0].start, '.'), time(g[g.len() - 1].end, '.'));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(text: &str, start: f32, end: f32, join: bool) -> Word {
        Word { text: text.into(), start, end, join }
    }

    #[test]
    fn spaces_follow_the_join_flag() {
        assert_eq!(text(&[w("Hi", 0.0, 0.1, false), w("there.", 0.1, 0.2, false)]), "Hi there.");
        assert_eq!(text(&[w("今", 0.0, 0.1, false), w("日", 0.1, 0.2, true)]), "今日");
    }

    #[test]
    fn japanese_has_no_spaces_and_is_cut_into_sentences() {
        let s = split_sentences(w("はい。いい天気？！そう", 1.0, 12.0, false));
        let got: Vec<_> = s.iter().map(|w| (w.text.as_str(), w.start, w.end)).collect();
        assert_eq!(got, [("はい。", 1.0, 4.0), ("いい天気？！", 4.0, 10.0), ("そう", 10.0, 12.0)]);
        assert_eq!(text(&[w("はい。", 0.0, 1.0, false), w("次", 1.0, 2.0, false), w("OK", 2.0, 3.0, false)]), "はい。次 OK");
        assert_eq!(text(&s), "はい。いい天気？！そう");
        assert_eq!(text(&[w("네.", 0.0, 1.0, false), w("좋아요", 1.0, 2.0, false)]), "네. 좋아요");
    }

    #[test]
    fn segments_cut_at_sentences_pauses_and_length() {
        let s = [w("One.", 0.0, 0.5, false), w("Two", 0.6, 1.0, false), w("three", 2.5, 3.0, false), w("four", 3.0, 9.0, false), w("five", 9.0, 9.9, false)];
        let got: Vec<String> = segments(&s).into_iter().map(text).collect();
        assert_eq!(got, ["One.", "Two", "three four", "five"]);
        assert!(segments(&[]).is_empty());
    }

    #[test]
    fn subtitles() {
        let s = [w("A<b", 3661.5, 3662.0, false)];
        assert_eq!(srt(&s), "1\n01:01:01,500 --> 01:01:02,000\nA<b\n\n");
        assert_eq!(vtt(&s), "WEBVTT\n\n01:01:01.500 --> 01:01:02.000\nA&lt;b\n\n");
        assert_eq!(vtt(&[]), "WEBVTT\n\n");
    }
}
