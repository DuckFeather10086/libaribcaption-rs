//! `arib-caption` — read a transport stream, report what its caption stream
//! carries.
//!
//! Usage:
//!   arib-caption dump [--pid 0x130] [--limit N] < stream.ts
//!   arib-caption pids < stream.ts
//!
//! With no `--pid` the caption PID is found in the PMT, which is what a caller
//! feeding a live service stream wants: the PID differs per service, and the
//! superimpose stream looks identical apart from its component tag.
//!
//! This is the data-layer tool. It does not decode text yet — that arrives with
//! the statement-body decoder — so what it prints is structure: one line per
//! data group, with its PTS, kind, and data units.

use std::io::{self, Read, Write};

use arib_caption::pes::{self, DataGroup, DataUnitKind};
use arib_caption::ts::{PacketSplitter, PesAssembler, ServiceScanner};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = args.first().map(String::as_str).unwrap_or("dump");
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
        "dump" => dump(pid, limit),
        "pids" => pids(),
        "-h" | "--help" => usage(),
        other => fail(&format!("unknown command {other}")),
    }
}

fn usage() {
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

/// Read the whole stream once, printing the caption and superimpose PIDs the
/// PMT declares.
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
    let out = io::stdout();
    let mut out = out.lock();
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

fn dump(pid: Option<u16>, limit: Option<usize>) {
    let mut scanner = ServiceScanner::new();
    let mut assembler = pid.map(PesAssembler::new);
    let mut groups = 0usize;
    let mut errors = 0usize;
    let stdout = io::stdout();
    let mut out = stdout.lock();

    for_each_packet(|packet| {
        if assembler.is_none() {
            scanner.push(packet);
            if let Some(found) = scanner.caption_pid() {
                let _ = writeln!(out, "# caption pid 0x{found:04x} (from PMT)");
                assembler = Some(PesAssembler::new(found));
            }
        }
        let Some(asm) = assembler.as_mut() else {
            return true;
        };
        if let Some(packet) = asm.push(packet) {
            match report(&mut out, &packet) {
                Ok(()) => groups += 1,
                Err(()) => errors += 1,
            }
            if let Some(limit) = limit {
                if groups >= limit {
                    return false;
                }
            }
        }
        true
    });

    if let Some(asm) = assembler.as_mut() {
        if let Some(packet) = asm.flush() {
            match report(&mut out, &packet) {
                Ok(()) => groups += 1,
                Err(()) => errors += 1,
            }
        }
        let _ = writeln!(
            out,
            "# {groups} data groups, {errors} unparseable, {} discontinuities",
            asm.discontinuities
        );
    } else {
        eprintln!("arib-caption: no caption stream found (try --pid)");
        std::process::exit(1);
    }
}

/// One line per data group: what it is, when it plays, what it holds.
fn report(out: &mut impl Write, packet: &arib_caption::ts::PesPacket) -> Result<(), ()> {
    let parsed = match pes::parse(&packet.payload) {
        Ok(p) => p,
        Err(e) => {
            let _ = writeln!(out, "!! {e} ({} bytes)", packet.payload.len());
            return Err(());
        }
    };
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
    Ok(())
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
