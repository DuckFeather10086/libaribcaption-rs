//! `arib-caption` — decode the captions of a transport stream.
//!
//! Usage:
//!   arib-caption text  [--pid 0x130] [--limit N] < stream.ts
//!   arib-caption vtt   [--pid 0x130]             < stream.ts > subs.vtt
//!   arib-caption cues  [--pid 0x130]             < stream.ts
//!   arib-caption dump  [--pid 0x130] [--limit N] < stream.ts
//!   arib-caption pids                            < stream.ts
//!
//! `text` is for reading, `vtt` writes a subtitle file for a recording, `cues`
//! streams one JSON object per cue for a program that is segmenting a live
//! stream, and `dump` shows the data groups underneath — which is what to look
//! at when the text comes out empty.
//!
//! With no `--pid` the caption PID comes from the PMT: it differs per service,
//! and the superimpose stream looks identical apart from its component tag.

use std::io::{self, Read, Write};

use arib_caption::model::{Caption, CaptionKind, Duration};
use arib_caption::pes::{self, DataGroup, DataUnitKind};
use arib_caption::render::vtt::{self, Cue, CueStream};
use arib_caption::ts::{PacketSplitter, PesAssembler, PesPacket, ServiceScanner};
use arib_caption::{Decoder, Options};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = args.first().map(String::as_str).unwrap_or("text");
    let mut pid: Option<u16> = None;
    let mut limit: Option<usize> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--pid" => {
                let Some(v) = args.get(i + 1).and_then(|v| parse_u16(v)) else {
                    fail("--pid wants a number, e.g. --pid 0x130");
                };
                pid = Some(v);
                i += 2;
            }
            "--limit" => {
                let Some(v) = args.get(i + 1).and_then(|v| v.parse().ok()) else {
                    fail("--limit wants a count");
                };
                limit = Some(v);
                i += 2;
            }
            "-h" | "--help" => {
                usage();
                return;
            }
            other => fail(&format!("unknown argument {other}")),
        }
    }

    match command {
        "text" => text(pid, limit),
        "vtt" => write_vtt(pid),
        "cues" => cues(pid),
        "dump" => dump(pid, limit),
        "pids" => pids(),
        "-h" | "--help" => usage(),
        other => fail(&format!("unknown command {other}")),
    }
}

fn usage() {
    println!("arib-caption text [--pid 0x130] [--limit N] < stream.ts");
    println!("arib-caption vtt  [--pid 0x130] < stream.ts > subs.vtt");
    println!("arib-caption cues [--pid 0x130] < stream.ts");
    println!("arib-caption dump [--pid 0x130] [--limit N] < stream.ts");
    println!("arib-caption pids < stream.ts");
}

fn fail(msg: &str) -> ! {
    eprintln!("arib-caption: {msg}");
    std::process::exit(2);
}

fn parse_u16(s: &str) -> Option<u16> {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u16::from_str_radix(hex, 16).ok()
    } else {
        s.parse().ok()
    }
}

// ── commands ────────────────────────────────────────────────────────

/// Captions as lines a person can read, with their timing and what the
/// decoder found in them.
fn text(pid: Option<u16>, limit: Option<usize>) {
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let mut shown = 0usize;

    let stats = for_each_caption(pid, |caption| {
        let pts = caption
            .pts_ms
            .map(vtt::timestamp)
            .unwrap_or_else(|| "--:--:--.---".into());
        let dur = match caption.duration {
            Duration::Indefinite => "until next".to_string(),
            Duration::Millis(ms) => format!("{:.1}s", ms as f32 / 1000.0),
        };
        let mut flags = Vec::new();
        if caption.clear_screen {
            flags.push("clear".to_string());
        }
        if !caption.drcs.is_empty() {
            flags.push(format!("drcs={}", caption.drcs.len()));
        }
        let ruby = caption.regions.iter().filter(|r| r.is_ruby).count();
        if ruby > 0 {
            flags.push(format!("ruby={ruby}"));
        }
        let flags = if flags.is_empty() {
            String::new()
        } else {
            format!(" [{}]", flags.join(" "))
        };
        // Where the text sits in the caption plane. Worth printing: everything
        // a renderer does with position depends on it, and it is invisible in
        // the text itself.
        let at = caption
            .regions
            .iter()
            .filter(|r| !r.is_ruby)
            .map(|r| format!("{},{}", r.x, r.y))
            .collect::<Vec<_>>()
            .join(" ");
        let _ = writeln!(
            out,
            "{pts} +{dur} {}x{} at={at}{flags} {}",
            caption.plane_width,
            caption.plane_height,
            caption.text.replace('\n', " / ")
        );
        shown += 1;
        !matches!(limit, Some(n) if shown >= n)
    });

    let _ = writeln!(out, "# {shown} captions, {} errors", stats.errors);
}

/// A WebVTT file for the whole stream — the sidecar form, for a recording.
fn write_vtt(pid: Option<u16>) {
    let mut stream = CueStream::new();
    let mut cues: Vec<Cue> = Vec::new();
    for_each_caption(pid, |caption| {
        if let Some(cue) = stream.push(&caption) {
            cues.push(cue);
        }
        true
    });
    if let Some(cue) = stream.flush() {
        cues.push(cue);
    }
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let _ = out.write_all(vtt::to_file(&cues).as_bytes());
    eprintln!("arib-caption: {} cues", cues.len());
}

/// One JSON object per cue, flushed as it is known.
///
/// This is the live form: a segmenter that owns the playlist reads these and
/// writes the WebVTT segments itself, because only it knows where the segment
/// boundaries are.
///
/// Each caption is printed **twice**: once the moment it appears, with
/// `"open":true` and a provisional end, and again with `"open":false` when the
/// next caption (or a clear-screen) says where it really ended. Both carry the
/// same `start_ms`, which is the key a consumer replaces on. Printing only the
/// closed form is what makes a live subtitle track late — the end arrives with
/// the next caption, and Japanese captions are 2 to 8 seconds apart, by which
/// time the segment the cue belonged in has already been fetched.
fn cues(pid: Option<u16>) {
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let mut stream = CueStream::new();

    let emit = |out: &mut dyn Write, cue: &Cue, open: bool| {
        // Five fields and no dependency: escape what JSON requires and nothing
        // more.
        let _ = writeln!(
            out,
            r#"{{"start_ms":{},"end_ms":{},"open":{},"top":{},"text":"{}"}}"#,
            cue.start_ms,
            cue.end_ms,
            open,
            cue.top,
            json_escape(&cue.text)
        );
        // A consumer is waiting on this line to write a segment; buffering it
        // would put the subtitle behind the picture.
        let _ = out.flush();
    };

    for_each_caption(pid, |caption| {
        if let Some(cue) = stream.push(&caption) {
            emit(&mut out, &cue, false);
        }
        if let Some(cue) = stream.pending() {
            emit(&mut out, &cue, true);
        }
        true
    });
    if let Some(cue) = stream.flush() {
        emit(&mut out, &cue, false);
    }
}

fn json_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = std::fmt::Write::write_fmt(&mut out, format_args!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

/// The caption and superimpose PIDs the PMT declares.
fn pids() {
    let mut scanner = ServiceScanner::new();
    for_each_packet(|packet| {
        scanner.push(packet);
        true
    });
    if scanner.streams().is_empty() {
        eprintln!("arib-caption: no caption stream in the PMT");
        std::process::exit(1);
    }
    let stdout = io::stdout();
    let mut out = stdout.lock();
    for s in scanner.streams() {
        let kind = if s.is_superimpose() {
            "superimpose"
        } else {
            "caption"
        };
        let tag = s
            .component_tag
            .map(|t| format!("0x{t:02x}"))
            .unwrap_or_else(|| "-".into());
        let _ = writeln!(
            out,
            "pid=0x{:04x} service=0x{:04x} component_tag={} {}",
            s.pid, s.service_id, tag, kind
        );
    }
}

/// One line per data group: what it is, when it plays, what it holds.
fn dump(pid: Option<u16>, limit: Option<usize>) {
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let mut groups = 0usize;
    let mut errors = 0usize;

    for_each_pes(pid, |packet| {
        let parsed = match pes::parse(&packet.payload) {
            Ok(p) => p,
            Err(e) => {
                let _ = writeln!(out, "!! {e} ({} bytes)", packet.payload.len());
                errors += 1;
                return true;
            }
        };
        groups += 1;
        let pts = packet
            .pts_ms()
            .map(|ms| format!("{}.{:03}", ms / 1000, ms % 1000))
            .unwrap_or_else(|| "-".into());
        let seq = match parsed.header.group {
            pes::Group::A => 'A',
            pes::Group::B => 'B',
        };
        match &parsed.group {
            DataGroup::Management(m) => {
                let langs: Vec<String> = m
                    .languages
                    .iter()
                    .map(|l| {
                        format!(
                            "{}(id={} fmt={} tcs={} dmf=0x{:x})",
                            String::from_utf8_lossy(&l.iso639),
                            l.language_id,
                            l.format,
                            l.tcs,
                            l.dmf
                        )
                    })
                    .collect();
                let _ = writeln!(
                    out,
                    "pts={pts} seq={seq} mgmt tmd={:?} langs=[{}] {}",
                    m.tmd,
                    langs.join(" "),
                    units(m.units())
                );
            }
            DataGroup::Statement(s) => {
                let _ = writeln!(
                    out,
                    "pts={pts} seq={seq} stmt lang={} tmd={:?} {}",
                    s.language_id,
                    s.tmd,
                    units(s.units())
                );
            }
        }
        !matches!(limit, Some(n) if groups >= n)
    });

    let _ = writeln!(out, "# {groups} data groups, {errors} unparseable");
}

fn units(iter: pes::DataUnits<'_>) -> String {
    let mut parts = Vec::new();
    for unit in iter {
        match unit {
            Ok(u) => {
                let name = match u.kind {
                    DataUnitKind::StatementBody => "body".to_string(),
                    DataUnitKind::Drcs1 => "drcs1".to_string(),
                    DataUnitKind::Drcs2 => "drcs2".to_string(),
                    DataUnitKind::Bitmap => "bitmap".to_string(),
                    DataUnitKind::ColorMap => "colormap".to_string(),
                    DataUnitKind::GeometricShape => "geometric".to_string(),
                    DataUnitKind::AdditionalSound => "sound".to_string(),
                    DataUnitKind::Unknown(p) => format!("unknown(0x{p:02x})"),
                };
                parts.push(format!("{name}({})", u.bytes.len()));
            }
            Err(e) => parts.push(format!("!{e}")),
        }
    }
    if parts.is_empty() {
        "units=-".into()
    } else {
        format!("units={}", parts.join(","))
    }
}

// ── plumbing ────────────────────────────────────────────────────────

#[derive(Default)]
struct Stats {
    errors: usize,
}

/// Decode captions from stdin, handing each to `f` until it returns false.
fn for_each_caption(pid: Option<u16>, mut f: impl FnMut(Caption) -> bool) -> Stats {
    let mut decoder = Decoder::new(CaptionKind::Caption, Options::default());
    let mut stats = Stats::default();
    for_each_pes(pid, |packet| {
        match decoder.decode(&packet.payload, packet.pts_ms()) {
            Ok(Some(caption)) => f(caption),
            Ok(None) => true,
            Err(e) => {
                eprintln!("arib-caption: {e}");
                stats.errors += 1;
                true
            }
        }
    });
    stats
}

/// Reassemble the caption PID's PES packets from stdin, finding the PID in the
/// PMT if one was not given.
fn for_each_pes(pid: Option<u16>, mut f: impl FnMut(&PesPacket) -> bool) {
    let mut scanner = ServiceScanner::new();
    let mut assembler = pid.map(PesAssembler::new);
    let mut found_any = assembler.is_some();

    for_each_packet(|packet| {
        if assembler.is_none() {
            scanner.push(packet);
            if let Some(found) = scanner.caption_pid() {
                eprintln!("arib-caption: caption pid 0x{found:04x} (from PMT)");
                assembler = Some(PesAssembler::new(found));
                found_any = true;
            }
        }
        let Some(asm) = assembler.as_mut() else {
            return true;
        };
        match asm.push(packet) {
            Some(pes_packet) => f(&pes_packet),
            None => true,
        }
    });

    if let Some(asm) = assembler.as_mut() {
        if let Some(pes_packet) = asm.flush() {
            f(&pes_packet);
        }
    }
    if !found_any {
        eprintln!("arib-caption: no caption stream found (try --pid)");
        std::process::exit(1);
    }
}

/// Feed every TS packet on stdin to `f`, stopping early if it returns false.
fn for_each_packet(mut f: impl FnMut(&[u8]) -> bool) {
    let mut splitter = PacketSplitter::new();
    let mut stdin = io::stdin().lock();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = match stdin.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                eprintln!("arib-caption: read: {e}");
                std::process::exit(1);
            }
        };
        splitter.feed(&buf[..n]);
        while let Some(packet) = splitter.next_packet() {
            if !f(&packet) {
                return;
            }
        }
    }
}
