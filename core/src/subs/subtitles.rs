//! Parsiran titl i čitač SRT / WebVTT / ASS-SSA (isto ponašanje kao Subtitles.kt / subtitles.py).
//!
//! - Kodiranje: UTF-8 (sa ili bez BOM-a), UTF-16 (BOM), inače Windows-1250 ili Windows-1251
//!   (ćirilica ima većinu slova iznad 0xC0) — česti kod domaćih titlova.
//! - Spakovano: gzip ili zip (prvi .srt/.vtt/.ass/.ssa unutra).
//! - SubtitleTrack: kompaktni nizovi, binarna pretraga po vremenu (plejer pita na svakih ~100 ms).
//! - `lines(indices)` vraća redove sa stilom (podebljano, kurziv, podvučeno, boja) — isti podskup
//!   koji Android prikazuje preko Html.fromHtml; `text_plain(indices)` vraća čist tekst.

use regex::Regex;
use std::io::Read;
use std::sync::OnceLock;

// ------------------------------------------------------------------------------------------------
// Kotlin String.trim()/isBlank(): Char.isWhitespace() = Java isWhitespace || isSpaceChar

pub fn kt_ws(c: char) -> bool {
    matches!(c, '\u{1c}'..='\u{1f}') || (c.is_whitespace() && c != '\u{85}')
}

pub fn kt_trim(s: &str) -> &str {
    s.trim_matches(kt_ws)
}

fn kt_is_blank(s: &str) -> bool {
    s.chars().all(kt_ws)
}

/// Kotlin String.toLongOrNull(): opcioni znak + samo cifre (bez razmaka i '_').
fn to_long_or_null(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.is_empty() {
        return None;
    }
    let digits = if b[0] == b'+' || b[0] == b'-' { &b[1..] } else { b };
    if digits.is_empty() || !digits.iter().all(|c| c.is_ascii_digit()) {
        return None;
    }
    s.parse::<i64>().ok()
}

/// Kotlin equals(ignoreCase = true): znak po znak, velika ili mala slova jednaka.
fn eq_ignore_case(a: &str, b: &str) -> bool {
    let (ca, cb): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if ca.len() != cb.len() {
        return false;
    }
    ca.iter().zip(cb.iter()).all(|(x, y)| {
        if x == y {
            return true;
        }
        let (ux, uy): (Vec<char>, Vec<char>) = (x.to_uppercase().collect(), y.to_uppercase().collect());
        if ux.len() == 1 && uy.len() == 1 && ux == uy {
            return true;
        }
        let (lx, ly): (Vec<char>, Vec<char>) = (x.to_lowercase().collect(), y.to_lowercase().collect());
        lx.len() == 1 && ly.len() == 1 && lx == ly
    })
}

fn starts_with_ignore_case(s: &str, prefix: &str) -> bool {
    let n = prefix.chars().count();
    let head: String = s.chars().take(n).collect();
    head.chars().count() == n && eq_ignore_case(&head, prefix)
}

fn substring_after<'a>(s: &'a str, delim: &str) -> &'a str {
    match s.find(delim) {
        Some(i) => &s[i + delim.len()..],
        None => s,
    }
}

// ------------------------------------------------------------------------------------------------
// HTML entiteti (kao html.unescape za ono što se u titlovima stvarno pojavljuje)

fn named_entity(name: &str) -> Option<&'static str> {
    Some(match name {
        "amp" | "AMP" => "&",
        "lt" | "LT" => "<",
        "gt" | "GT" => ">",
        "quot" | "QUOT" => "\"",
        "apos" => "'",
        "nbsp" => "\u{a0}",
        "hellip" => "…",
        "mdash" => "—",
        "ndash" => "–",
        "lsquo" => "‘",
        "rsquo" => "’",
        "ldquo" => "“",
        "rdquo" => "”",
        "bdquo" => "„",
        "sbquo" => "‚",
        "laquo" => "«",
        "raquo" => "»",
        "copy" => "©",
        "reg" => "®",
        "trade" => "™",
        "deg" => "°",
        "euro" => "€",
        "iexcl" => "¡",
        "iquest" => "¿",
        "shy" => "\u{ad}",
        "middot" => "·",
        "bull" => "•",
        "times" => "×",
        "divide" => "÷",
        "frac12" => "½",
        "frac14" => "¼",
        "frac34" => "¾",
        "sup2" => "²",
        "sup3" => "³",
        "micro" => "µ",
        "para" => "¶",
        "sect" => "§",
        "pound" => "£",
        "yen" => "¥",
        "cent" => "¢",
        "eacute" => "é",
        "Eacute" => "É",
        "egrave" => "è",
        "agrave" => "à",
        "aacute" => "á",
        "ccedil" => "ç",
        "ntilde" => "ñ",
        "ouml" => "ö",
        "uuml" => "ü",
        "auml" => "ä",
        "Ouml" => "Ö",
        "Uuml" => "Ü",
        "Auml" => "Ä",
        "szlig" => "ß",
        "oacute" => "ó",
        "iacute" => "í",
        "uacute" => "ú",
        "scaron" => "š",
        "Scaron" => "Š",
        "zcaron" => "ž",
        "Zcaron" => "Ž",
        "ecirc" => "ê",
        "ocirc" => "ô",
        "acirc" => "â",
        "icirc" => "î",
        "ucirc" => "û",
        "iuml" => "ï",
        "euml" => "ë",
        _ => return None,
    })
}

pub fn html_unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let tail = &rest[1..];
        let mut done = false;
        if let Some(num) = tail.strip_prefix('#') {
            let (hex, digits) = match num.strip_prefix(['x', 'X']) {
                Some(h) => (true, h),
                None => (false, num),
            };
            let len = digits.chars().take_while(|c| if hex { c.is_ascii_hexdigit() } else { c.is_ascii_digit() }).count();
            if len > 0 {
                let v = u32::from_str_radix(&digits[..len], if hex { 16 } else { 10 }).ok();
                let ch = v.and_then(char::from_u32).filter(|c| *c != '\0').unwrap_or('\u{fffd}');
                out.push(ch);
                let consumed = 1 + 1 + (if hex { 1 } else { 0 }) + len;
                rest = &rest[consumed..];
                if let Some(r) = rest.strip_prefix(';') {
                    rest = r;
                }
                done = true;
            }
        } else {
            let len = tail.chars().take_while(|c| c.is_ascii_alphanumeric()).count();
            if len > 0 {
                if let Some(v) = named_entity(&tail[..len]) {
                    out.push_str(v);
                    rest = &rest[1 + len..];
                    if let Some(r) = rest.strip_prefix(';') {
                        rest = r;
                    }
                    done = true;
                }
            }
        }
        if !done {
            out.push('&');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out
}

// ------------------------------------------------------------------------------------------------
// Prikaz: redovi sa stilom

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Span {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    /// boja iz <font color="..."> (#rrggbb ili naziv), ako je zadata
    pub color: Option<String>,
}

pub type Line = Vec<Span>;

fn html_tag() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"<\s*(/?)\s*([A-Za-z][A-Za-z0-9]*)([^>]*)>").unwrap())
}

fn color_attr() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r#"(?i)color\s*=\s*["']?\s*([#A-Za-z0-9]+)"#).unwrap())
}

fn map_tag(name: &str) -> Option<&'static str> {
    Some(match name {
        "b" | "strong" => "b",
        "i" | "em" | "cite" | "dfn" => "i",
        "u" | "ins" => "u",
        "font" => "font",
        _ => return None,
    })
}

fn is_break_tag(name: &str) -> bool {
    matches!(name, "br" | "p" | "div")
}

/// Kao Html.fromHtml(s.replace("\n", "<br>")): redovi sa stilom (ispravno ugnježdene oznake).
pub fn to_lines(s: &str) -> Vec<Line> {
    let s = s.replace('\n', "<br>");
    let mut lines: Vec<Line> = vec![vec![]];
    let mut stack: Vec<(&'static str, Option<String>)> = vec![];
    let push_text = |lines: &mut Vec<Line>, stack: &Vec<(&'static str, Option<String>)>, t: &str| {
        if t.is_empty() {
            return;
        }
        let mut sp = Span { text: t.to_string(), ..Default::default() };
        for (tag, col) in stack {
            match *tag {
                "b" => sp.bold = true,
                "i" => sp.italic = true,
                "u" => sp.underline = true,
                "font" => {
                    if col.is_some() {
                        sp.color = col.clone();
                    }
                }
                _ => {}
            }
        }
        let line = lines.last_mut().unwrap();
        match line.last_mut() {
            Some(last) if last.bold == sp.bold && last.italic == sp.italic && last.underline == sp.underline && last.color == sp.color => {
                last.text.push_str(&sp.text)
            }
            _ => line.push(sp),
        }
    };
    let mut pos = 0;
    for m in html_tag().captures_iter(&s) {
        let all = m.get(0).unwrap();
        if all.start() > pos {
            push_text(&mut lines, &stack, &html_unescape(&s[pos..all.start()]));
        }
        pos = all.end();
        let closing = &m[1] == "/";
        let name = m[2].to_lowercase();
        if is_break_tag(&name) {
            if !closing || name != "br" {
                lines.push(vec![]);
            }
            continue;
        }
        let Some(tag) = map_tag(&name) else { continue }; // nepoznata oznaka: tekst ostaje
        if !closing {
            let col = if tag == "font" { color_attr().captures(m.get(3).map(|x| x.as_str()).unwrap_or("")).map(|c| c[1].to_string()) } else { None };
            stack.push((tag, col));
        } else if let Some(i) = stack.iter().rposition(|(t, _)| *t == tag) {
            // zatvara i oznake otvorene posle nje, pa ih ponovo otvara
            stack.remove(i);
        }
    }
    if pos < s.len() {
        push_text(&mut lines, &stack, &html_unescape(&s[pos..]));
    }
    lines
}

fn to_plain(s: &str) -> String {
    if !s.contains('<') && !s.contains('&') {
        return s.to_string();
    }
    let s = s.replace('\n', "<br>");
    let mut out = String::new();
    let mut pos = 0;
    for m in html_tag().captures_iter(&s) {
        let all = m.get(0).unwrap();
        if all.start() > pos {
            out.push_str(&html_unescape(&s[pos..all.start()]));
        }
        pos = all.end();
        let name = m[2].to_lowercase();
        if is_break_tag(&name) && (&m[1] != "/" || name != "br") {
            out.push('\n');
        }
    }
    if pos < s.len() {
        out.push_str(&html_unescape(&s[pos..]));
    }
    out
}

// ------------------------------------------------------------------------------------------------

/// Parsiran titl: kompaktni nizovi, binarna pretraga po vremenu (ms).
#[derive(Debug, Clone, Default)]
pub struct SubtitleTrack {
    starts: Vec<i64>,
    ends: Vec<i64>,
    texts: Vec<String>,
}

impl SubtitleTrack {
    pub fn new(starts: Vec<i64>, ends: Vec<i64>, texts: Vec<String>) -> SubtitleTrack {
        SubtitleTrack { starts, ends, texts }
    }
    /// Početci natpisa u ms (sortirano), za automatsku sinhronizaciju.
    pub fn cue_starts(&self) -> &[i64] {
        &self.starts
    }
    pub fn cue_ends(&self) -> &[i64] {
        &self.ends
    }
    /// Natpisi pogodni za poravnanje sa govorom: izbacuje čiste muzičke/špica redove (♪, ♫, #),
    /// čiste SDH opise zvuka u zagradama ([MUSIC PLAYING], (THEME SONG)), banere/potpise
    /// ("Subtitles by ...", "OpenSubtitles") i preduge statične natpise (> 20 s).
    pub fn speech_cues(&self) -> (Vec<i64>, Vec<i64>) {
        let mut s = Vec::with_capacity(self.starts.len());
        let mut e = Vec::with_capacity(self.ends.len());
        for i in 0..self.starts.len() {
            let dur = self.ends[i] - self.starts[i];
            if dur <= 20_000 && is_speech_cue(&self.texts[i]) {
                s.push(self.starts[i]);
                e.push(self.ends[i]);
            }
        }
        if self.starts.len() >= 20 && (s.len() < 15 || s.len() * 10 < self.starts.len() * 3) {
            return (self.starts.clone(), self.ends.clone());
        }
        if s.is_empty() {
            return (self.starts.clone(), self.ends.clone());
        }
        (s, e)
    }
    pub fn len(&self) -> usize {
        self.starts.len()
    }
    pub fn is_empty(&self) -> bool {
        self.starts.is_empty()
    }
    /// Indeksi titlova aktivnih u trenutku t (ms), rastućim redom.
    pub fn active(&self, t: f64) -> Vec<usize> {
        let idx = self.starts.partition_point(|s| (*s as f64) <= t); // bisect_right
        if idx == 0 {
            return vec![];
        }
        let idx = idx - 1;
        let stop = idx.saturating_sub(8);
        (stop..=idx).filter(|j| self.ends[*j] as f64 > t).collect()
    }
    pub fn raw_text(&self, i: usize) -> &str {
        &self.texts[i]
    }
    fn joined(&self, indices: &[usize]) -> String {
        indices.iter().map(|i| self.texts[*i].as_str()).collect::<Vec<_>>().join("\n")
    }
    /// Redovi sa stilom za prikaz.
    pub fn lines(&self, indices: &[usize]) -> Vec<Line> {
        let s = self.joined(indices);
        if s.contains('<') || s.contains('&') {
            return to_lines(&s);
        }
        s.split('\n').map(|l| if l.is_empty() { vec![] } else { vec![Span { text: l.to_string(), ..Default::default() }] }).collect()
    }
    /// Isti tekst bez oznaka (redovi odvojeni sa \n).
    pub fn text_plain(&self, indices: &[usize]) -> String {
        to_plain(&self.joined(indices))
    }
}

/// Da li natpis sadrži stvaran govor (ne čistu muziku ♪/♫/#, ne samo [SFX]/(muzika) oznaku niti potpis prevodioca).
fn is_speech_cue(raw: &str) -> bool {
    let plain = to_plain(raw);
    if plain.contains('♪') || plain.contains('♫') {
        return false;
    }
    let trimmed = plain.trim();
    if trimmed.is_empty() {
        return false;
    }
    // Mnogi stariji engleski SRT fajlovi koriste '#' umesto note ♪ za pesme
    if trimmed.lines().all(|l| {
        let t = l.trim();
        t.is_empty() || t.starts_with('#') || t.ends_with('#')
    }) {
        return false;
    }
    let lower = trimmed.to_lowercase();
    for marker in [
        "subtitles by",
        "subtitle by",
        "synced by",
        "sync and corrections",
        "corrected by",
        "opensubtitles",
        "addic7ed",
        "subscene",
        "podnapisi",
        "titlovi.com",
        "www.",
        "http://",
        "https://",
    ] {
        if lower.contains(marker) {
            return false;
        }
    }
    let mut depth_sq = 0u32;
    let mut depth_par = 0u32;
    let mut has_word = false;
    for c in plain.chars() {
        match c {
            '[' => depth_sq += 1,
            ']' => depth_sq = depth_sq.saturating_sub(1),
            '(' => depth_par += 1,
            ')' => depth_par = depth_par.saturating_sub(1),
            _ if depth_sq == 0 && depth_par == 0 && c.is_alphanumeric() => {
                has_word = true;
                break;
            }
            _ => {}
        }
    }
    has_word
}

struct Rx {
    arrow: Regex,
    ass_tag: Regex,
}

fn rx() -> &'static Rx {
    static R: OnceLock<Rx> = OnceLock::new();
    R.get_or_init(|| Rx {
        arrow: Regex::new(r"(?-u)([0-9]+:)?([0-9]{1,2}):([0-9]{2})[,.]([0-9]{1,3})\s*-->\s*([0-9]+:)?([0-9]{1,2}):([0-9]{2})[,.]([0-9]{1,3})").unwrap(),
        ass_tag: Regex::new(r"\{[^}]*\}").unwrap(),
    })
}

/// Kao `<(?!/?(?:i|b|u|font)\b)/?[^>]*>` (VTT oznake osim i/b/u/font se brišu).
fn strip_vtt_tags(s: &str) -> String {
    if !s.contains('<') {
        return s.to_string();
    }
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let allowed = |after: &str| {
        let a = after.strip_prefix('/').unwrap_or(after);
        ["font", "i", "b", "u"].iter().any(|t| {
            if a.len() >= t.len() && a.is_char_boundary(t.len()) && a[..t.len()].eq_ignore_ascii_case(t) {
                // \b posle imena
                !a[t.len()..].chars().next().map(word).unwrap_or(false)
            } else {
                false
            }
        })
    };
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let b = s.as_bytes();
    while i < b.len() {
        if b[i] == b'<' && !allowed(&s[i + 1..]) {
            if let Some(end) = s[i + 1..].find('>') {
                i = i + 1 + end + 1;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn clean(s: &str) -> String {
    kt_trim(&strip_vtt_tags(&rx().ass_tag.replace_all(s, ""))).to_string()
}

fn time(h: &str, m: &str, s: &str, ms: &str) -> i64 {
    let hours = to_long_or_null(h.strip_suffix(':').unwrap_or(h)).unwrap_or(0);
    let mut msp = ms.to_string();
    while msp.len() < 3 {
        msp.push('0');
    }
    let millis: i64 = msp[..3].parse().unwrap_or(0);
    hours * 3_600_000 + m.parse::<i64>().unwrap_or(0) * 60_000 + s.parse::<i64>().unwrap_or(0) * 1_000 + millis
}

/// "0:01:02.50" (h:mm:ss.cc)
fn ass_time(s: &str) -> Option<i64> {
    let p: Vec<&str> = s.split(':').collect();
    if p.len() != 3 {
        return None;
    }
    let h = to_long_or_null(p[0])?;
    let mi = to_long_or_null(p[1])?;
    let sec_parts: Vec<&str> = p[2].split('.').collect();
    let sec = to_long_or_null(sec_parts[0])?;
    let cs = if sec_parts.len() > 1 {
        let mut c: String = sec_parts[1].to_string();
        while c.chars().count() < 2 {
            c.push('0');
        }
        let c: String = c.chars().take(2).collect();
        to_long_or_null(&c).unwrap_or(0)
    } else {
        0
    };
    Some(h * 3_600_000 + mi * 60_000 + sec * 1_000 + cs * 10)
}

fn build(starts: Vec<i64>, ends: Vec<i64>, texts: Vec<String>) -> SubtitleTrack {
    let mut order: Vec<usize> = (0..starts.len()).collect();
    order.sort_by_key(|i| starts[*i]); // stabilno, kao sortedBy
    SubtitleTrack {
        starts: order.iter().map(|i| starts[*i]).collect(),
        ends: order.iter().map(|i| ends[*i]).collect(),
        texts: order.iter().map(|i| texts[*i].clone()).collect(),
    }
}

fn unpack(b: Vec<u8>) -> Vec<u8> {
    if b.len() > 2 && b[0] == 0x1F && b[1] == 0x8B {
        let mut out = vec![];
        if flate2::read::MultiGzDecoder::new(&b[..]).read_to_end(&mut out).is_ok() {
            return out;
        }
        return out;
    }
    if b.len() > 4 && b[0] == b'P' && b[1] == b'K' {
        if let Ok(mut z) = zip::ZipArchive::new(std::io::Cursor::new(&b[..])) {
            for i in 0..z.len() {
                let Ok(mut f) = z.by_index(i) else { continue };
                let n = f.name().to_lowercase();
                if !f.is_dir() && [".srt", ".vtt", ".ass", ".ssa"].iter().any(|e| n.ends_with(e)) {
                    let mut out = vec![];
                    if f.read_to_end(&mut out).is_ok() {
                        return out;
                    }
                }
            }
        }
    }
    b
}

pub fn decode(b: &[u8]) -> String {
    if b.len() >= 2 && b[0] == 0xFF && b[1] == 0xFE {
        return encoding_rs::UTF_16LE.decode_without_bom_handling(&b[2..]).0.into_owned();
    }
    if b.len() >= 2 && b[0] == 0xFE && b[1] == 0xFF {
        return encoding_rs::UTF_16BE.decode_without_bom_handling(&b[2..]).0.into_owned();
    }
    let start = if b.len() >= 3 && b[0] == 0xEF && b[1] == 0xBB && b[2] == 0xBF { 3 } else { 0 };
    if let Ok(s) = std::str::from_utf8(&b[start..]) {
        return s.to_string();
    }
    // Nije UTF-8: ćirilica (1251) ima većinu slova iznad 0xC0, latinica (1250) samo č/ć/đ.
    let high = b.iter().filter(|c| **c >= 0xC0).count();
    let ascii_letters = b.iter().filter(|c| c.is_ascii_alphabetic()).count();
    let letters = high + ascii_letters;
    let enc = if letters > 0 && high * 100 / letters > 30 { encoding_rs::WINDOWS_1251 } else { encoding_rs::WINDOWS_1250 };
    enc.decode_without_bom_handling(b).0.into_owned()
}

pub fn parse(data: &[u8]) -> SubtitleTrack {
    let b = unpack(data.to_vec());
    let text = decode(&b);
    let head: String = text.trim_start_matches(kt_ws).chars().take(64).collect();
    if head.starts_with("WEBVTT") {
        return parse_timed(&text);
    }
    if text.contains("[Events]") || text.contains("\nDialogue:") {
        return parse_ass(&text);
    }
    parse_timed(&text)
}

fn parse_timed(text: &str) -> SubtitleTrack {
    let (mut starts, mut ends, mut texts) = (vec![], vec![], vec![]);
    let norm = text.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = norm.split('\n').collect();
    let arrow = &rx().arrow;
    let n = lines.len();
    let mut i = 0;
    while i < n {
        let Some(m) = arrow.captures(lines[i]) else {
            i += 1;
            continue;
        };
        let g = |k: usize| m.get(k).map(|x| x.as_str()).unwrap_or("");
        let st = time(g(1), g(2), g(3), g(4));
        let en = time(g(5), g(6), g(7), g(8));
        i += 1;
        let mut parts: Vec<&str> = vec![];
        while i < n && !kt_is_blank(lines[i]) && !arrow.is_match(lines[i]) {
            parts.push(kt_trim(lines[i]));
            i += 1;
        }
        let t = clean(&parts.join("\n"));
        if !t.is_empty() && en > st {
            starts.push(st);
            ends.push(en);
            texts.push(t);
        }
    }
    build(starts, ends, texts)
}

fn parse_ass(text: &str) -> SubtitleTrack {
    let (mut starts, mut ends, mut texts) = (vec![], vec![], vec![]);
    let mut in_events = false;
    let mut fmt: Vec<String> = ["layer", "start", "end", "style", "name", "marginl", "marginr", "marginv", "effect", "text"].iter().map(|s| s.to_string()).collect();
    let norm = text.replace("\r\n", "\n").replace('\r', "\n");
    for raw in norm.split('\n') {
        let line = kt_trim(raw);
        if line.starts_with('[') {
            in_events = eq_ignore_case(line, "[Events]");
            continue;
        }
        if !in_events {
            continue;
        }
        if starts_with_ignore_case(line, "Format:") {
            fmt = substring_after(line, ":").split(',').map(|x| kt_trim(x).to_lowercase()).collect();
            continue;
        }
        if !starts_with_ignore_case(line, "Dialogue:") {
            continue;
        }
        if fmt.is_empty() {
            continue;
        }
        let parts: Vec<&str> = substring_after(line, ":").splitn(fmt.len(), ',').collect();
        if parts.len() < fmt.len() {
            continue;
        }
        let (Some(si), Some(ei), Some(ti)) = (fmt.iter().position(|x| x == "start"), fmt.iter().position(|x| x == "end"), fmt.iter().position(|x| x == "text")) else {
            continue;
        };
        let Some(st) = ass_time(kt_trim(parts[si])) else { continue };
        let Some(en) = ass_time(kt_trim(parts[ei])) else { continue };
        let body = parts[ti].replace("\\N", "\n").replace("\\n", "\n").replace("\\h", " ");
        let t = kt_trim(&rx().ass_tag.replace_all(&body, "")).to_string();
        if !t.is_empty() && en > st {
            starts.push(st);
            ends.push(en);
            texts.push(t);
        }
    }
    build(starts, ends, texts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn srt_and_styles() {
        let srt = "1\r\n00:00:01,500 --> 00:00:03,000\r\n<i>Zdravo</i> <b>svete</b>\r\nred dva\r\n\r\n2\r\n00:00:02,000 --> 00:00:04,000\r\n{\\an8}Gore &amp; dole\r\n";
        let t = parse(srt.as_bytes());
        assert_eq!(t.len(), 2);
        assert_eq!(t.cue_starts(), &[1500, 2000]);
        assert_eq!(t.active(2500.0), vec![0, 1]);
        assert_eq!(t.active(1000.0), Vec::<usize>::new());
        let l = t.lines(&[0]);
        assert_eq!(l.len(), 2);
        assert!(l[0][0].italic && l[0][0].text == "Zdravo");
        assert!(l[0][2].bold);
        assert_eq!(t.text_plain(&[1]), "Gore & dole");
    }

    #[test]
    fn ass_and_vtt() {
        let ass = "[Script Info]\nTitle: x\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:01.50,0:00:02.00,Default,,0,0,0,,{\\i1}Jedan, dva\\Ntri\n";
        let t = parse(ass.as_bytes());
        assert_eq!(t.len(), 1);
        assert_eq!(t.cue_starts(), &[1500]);
        assert_eq!(t.raw_text(0), "Jedan, dva\ntri");
        let vtt = "WEBVTT\n\n00:01.000 --> 00:02.000\n<v Ana><c.x>Hej</c> <i>ti</i>\n";
        let t = parse(vtt.as_bytes());
        assert_eq!(t.raw_text(0), "Hej <i>ti</i>");
    }

    #[test]
    fn encodings() {
        // "čćđ" u cp1250 i "Привет" u cp1251
        assert_eq!(decode(&[0xE8, 0xE6, 0xF0, b'a', b'b', b'c', b'd', b'e', b'f', b'g', b'h']), "čćđabcdefgh");
        assert_eq!(decode(&[0xCF, 0xF0, 0xE8, 0xE2, 0xE5, 0xF2]), "Привет");
        assert_eq!(html_unescape("a &lt;b&gt; &#269;&#x107; &foo; &"), "a <b> čć &foo; &");
    }
}
