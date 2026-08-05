//! Tests against bytes off the air, not bytes we invented.
//!
//! The fixtures are slices of an NHK 総合 recording made by the ferrite stack
//! (Tokyo, August 2026): the caption PID, the superimpose PID, and a PAT+PMT
//! pair. Synthetic vectors in the unit tests check the parsers' arithmetic;
//! these check that the arithmetic matches what a broadcaster actually sends,
//! which is where every assumption in this crate has failed so far.

use arib_caption::model::{Caption, CaptionKind, Duration};
use arib_caption::pes::{self, DataGroup, DataUnitKind, Tmd};
use arib_caption::render::ass;
use arib_caption::render::timeline::Timeline;
use arib_caption::ts::{PacketSplitter, PesAssembler, ServiceScanner, TS_PACKET_SIZE};
use arib_caption::{Decoder, Options};

const CAPTION_TS: &[u8] = include_bytes!("fixtures/caption.ts");
const SUPERIMPOSE_TS: &[u8] = include_bytes!("fixtures/superimpose.ts");
const PSI_TS: &[u8] = include_bytes!("fixtures/psi.ts");
const DRCS_TS: &[u8] = include_bytes!("fixtures/drcs.ts");

fn packets(bytes: &[u8]) -> Vec<[u8; TS_PACKET_SIZE]> {
    let mut splitter = PacketSplitter::new();
    splitter.feed(bytes);
    let mut out = Vec::new();
    while let Some(p) = splitter.next_packet() {
        out.push(p);
    }
    out
}

fn pes_packets(bytes: &[u8], pid: u16) -> Vec<arib_caption::ts::PesPacket> {
    let mut asm = PesAssembler::new(pid);
    let mut out = Vec::new();
    for packet in packets(bytes) {
        if let Some(p) = asm.push(&packet) {
            out.push(p);
        }
    }
    if let Some(p) = asm.flush() {
        out.push(p);
    }
    assert_eq!(asm.discontinuities, 0, "fixture should be a clean capture");
    out
}

/// The caption PID and the superimpose PID are told apart by the PMT's
/// component tag, and the PMT does not fit in one TS packet.
#[test]
fn finds_caption_pids_in_the_pmt() {
    let mut scanner = ServiceScanner::new();
    for packet in packets(PSI_TS) {
        scanner.push(&packet);
    }
    assert_eq!(scanner.caption_pid(), Some(0x130));
    assert_eq!(scanner.superimpose_pid(), Some(0x138));
    let streams = scanner.streams();
    assert_eq!(streams.len(), 2);
    assert_eq!(streams[0].service_id, 1024);
    assert_eq!(streams[0].component_tag, Some(0x30));
    assert_eq!(streams[1].component_tag, Some(0x38));
}

/// Every PES on the caption PID parses, carries a PTS, and belongs to the
/// Japanese caption service.
#[test]
fn every_caption_pes_parses() {
    let pes_list = pes_packets(CAPTION_TS, 0x130);
    assert!(pes_list.len() > 20, "got {} PES packets", pes_list.len());

    let mut management = 0usize;
    let mut statements = 0usize;
    let mut last_pts = i64::MIN;

    for packet in &pes_list {
        let pts = packet.pts_ms().expect("caption PES carries a PTS");
        assert!(pts >= last_pts, "PTS went backwards: {last_pts} → {pts}");
        last_pts = pts;

        let parsed = pes::parse(&packet.payload).expect("parses");
        assert_eq!(parsed.kind, arib_caption::CaptionKind::Caption);
        match parsed.group {
            DataGroup::Management(m) => {
                management += 1;
                assert_eq!(m.tmd, Tmd::Free);
                assert_eq!(m.languages.len(), 1);
                let lang = m.languages[0];
                assert_eq!(&lang.iso639, b"jpn");
                assert_eq!(lang.language_id, 1);
                // Writing format 8 → the 960x540 horizontal plane, which is
                // what full-seg captions use.
                assert_eq!(lang.format, 8);
                assert_eq!(lang.tcs, 0, "JIS coding, not UCS");
            }
            DataGroup::Statement(s) => {
                statements += 1;
                assert_eq!(s.language_id, 1);
                let units: Vec<_> = s.units().map(|u| u.expect("unit parses")).collect();
                assert!(!units.is_empty(), "a statement carries at least one unit");
                assert!(units.iter().all(|u| u.kind == DataUnitKind::StatementBody
                    || matches!(u.kind, DataUnitKind::Drcs1 | DataUnitKind::Drcs2)));
            }
        }
    }

    // Management data repeats about once a second whether or not anything is
    // being said, so both kinds are present in any real slice.
    assert!(management > 0, "no management data");
    assert!(statements > 0, "no statement data");
}

/// Superimpose arrives as private_stream_2, which has no PES header extension
/// and therefore no PTS. Parsing it as private_stream_1 loses the first bytes
/// of the data group and the stream reads as empty.
#[test]
fn superimpose_is_private_stream_2() {
    let pes_list = pes_packets(SUPERIMPOSE_TS, 0x138);
    assert!(!pes_list.is_empty(), "no superimpose PES reassembled");

    for packet in &pes_list {
        assert_eq!(packet.pts_ms(), None, "private_stream_2 has no PTS");
        let parsed = pes::parse(&packet.payload).expect("parses");
        assert_eq!(parsed.kind, arib_caption::CaptionKind::Superimpose);
        if let DataGroup::Management(m) = parsed.group {
            assert_eq!(&m.languages[0].iso639, b"jpn");
        }
    }
}

/// Decode every caption in the fixture with the options a text renderer would
/// use, and check them against what NHK actually put on screen.
fn decode_fixture(options: Options) -> Vec<Caption> {
    let mut decoder = Decoder::new(CaptionKind::Caption, options);
    let mut captions = Vec::new();
    for packet in pes_packets(CAPTION_TS, 0x130) {
        match decoder.decode(&packet.payload, packet.pts_ms()) {
            Ok(Some(caption)) => captions.push(caption),
            Ok(None) => {}
            Err(e) => panic!("decode failed: {e}"),
        }
    }
    captions
}

#[test]
fn decodes_captions_to_japanese_text() {
    let captions = decode_fixture(Options::default());
    assert_eq!(captions.len(), 33, "caption count changed");

    let first = &captions[0];
    assert_eq!(first.text, "国内アーティスト楽曲の多くが➡");
    assert_eq!(first.language_str(), "jpn");
    // 960x540 is the plane writing format 8 selects.
    assert_eq!((first.plane_width, first.plane_height), (960, 540));
    // Every caption in this stream starts by clearing the previous one.
    assert!(first.clear_screen);
    assert_eq!(first.pts_ms, Some(13_427_175));

    // The continuation arrow (➡, U+27A1) is an ARIB additional symbol: it only
    // decodes if the gaiji table is aligned, and it ends most lines here.
    let arrows = captions.iter().filter(|c| c.text.ends_with('➡')).count();
    assert_eq!(arrows, 9, "lines ending with the continuation arrow");
    // ⁉ (U+2049) is another, from a different row of the same table.
    assert!(captions.iter().any(|c| c.text.contains('⁉')));

    // Timing: most captions run until the next one, a few carry a duration.
    assert_eq!(captions[2].duration, Duration::Millis(2300));
    assert!(
        captions
            .iter()
            .filter(|c| matches!(c.duration, Duration::Indefinite))
            .count()
            > 20
    );

    // Ordering is the PES order, and PTS never goes backwards.
    let mut last = i64::MIN;
    for c in &captions {
        let pts = c.pts_ms.expect("caption has a PTS");
        assert!(pts >= last);
        last = pts;
    }
}

/// Ruby is furigana: a half-size region riding above the line it annotates.
/// It must stay out of `text`, or a reading gets spliced into the sentence.
#[test]
fn ruby_is_placed_but_not_spoken() {
    let captions = decode_fixture(Options::default());
    let with_ruby: Vec<_> = captions
        .iter()
        .filter(|c| c.regions.iter().any(|r| r.is_ruby))
        .collect();
    assert!(!with_ruby.is_empty(), "fixture has no ruby");

    for caption in with_ruby {
        for region in caption.regions.iter().filter(|r| r.is_ruby) {
            let ruby: String = region
                .chars
                .iter()
                .filter_map(|c| c.text())
                .collect::<Vec<_>>()
                .join("");
            assert!(!ruby.is_empty(), "a ruby region with no characters");
            assert!(
                !caption.text.contains(&ruby),
                "ruby {ruby:?} leaked into the text {:?}",
                caption.text
            );
            // Ruby is drawn at half size, which is how it was recognized.
            let ch = &region.chars[0];
            assert!(ch.char_horizontal_scale <= 0.5 || ch.char_width == 18);
        }
    }
}

/// Every character lands inside the caption plane, and a region's width is the
/// sum of the cells in it — the two invariants a renderer relies on.
#[test]
fn geometry_stays_inside_the_plane() {
    for caption in decode_fixture(Options::default()) {
        for region in &caption.regions {
            let sum: i32 = region.chars.iter().map(|c| c.section_width()).sum();
            assert_eq!(region.width, sum, "region width does not match its chars");
            assert!(region.height > 0);
            for ch in &region.chars {
                assert!(
                    ch.x >= 0 && ch.x < caption.plane_width,
                    "x {} off plane",
                    ch.x
                );
                assert!(
                    ch.y >= 0 && ch.y < caption.plane_height,
                    "y {} off plane",
                    ch.y
                );
                assert!(ch.section_width() > 0 && ch.section_height() > 0);
            }
        }
    }
}

/// The MSZ substitution is a rendering choice, not a decoding one: the same
/// bytes give fullwidth punctuation for a text track and halfwidth for a
/// renderer drawing real half-width cells.
#[test]
fn msz_substitution_is_a_rendering_choice() {
    let fullwidth = decode_fixture(Options::default());
    let halfwidth = decode_fixture(Options {
        replace_msz_fullwidth_japanese: true,
        ..Options::default()
    });

    let fw = &fullwidth[1].text;
    let hw = &halfwidth[1].text;
    assert_eq!(fw, "アニメ関連。");
    assert_eq!(hw, "アニメ関連｡");
    assert_ne!(fw, hw);
}

/// The ASS renderer against the same bytes: a script libass can draw, whose
/// coordinates are the ones NHK sent.
///
/// The interesting property is not the format but the layout. ARIB positions
/// every cell, so a region's characters must abut exactly — and where a region
/// mixes half-width and full-width cells, the two runs it splits into have to
/// meet where the first one ends. A run whose `\fsp` were wrong would land the
/// second one on top of the first, or leave a hole; nothing in the file would
/// look wrong, and it would only show up on screen.
#[test]
fn renders_an_ass_script_whose_runs_meet_on_the_grid() {
    // The option a text track wants and an ASS script does not: half-width
    // cells are drawn as squeezed fullwidth glyphs, not halfwidth characters.
    let captions = decode_fixture(Options {
        replace_msz_fullwidth_ascii: false,
        ..Options::default()
    });
    let mut line: Timeline<Caption> = Timeline::new();
    let mut events = Vec::new();
    for caption in &captions {
        let shown = (!caption.is_empty()).then(|| caption.clone());
        if let Some(event) = line.push(caption, shown) {
            events.push(event);
        }
    }
    if let Some(event) = line.flush() {
        events.push(event);
    }
    assert!(events.len() > 20, "{} events", events.len());

    let script = ass::to_file(&events, &ass::Options::default());
    assert!(script.contains("PlayResX: 960"));
    assert!(script.contains("PlayResY: 540"));
    assert!(script.contains(ass::DEFAULT_FONT));
    assert!(script.contains("国内アーティスト楽曲の多くが"));
    // Half-width is the norm in a Japanese caption, so the squeeze had better
    // be there.
    assert!(script.contains("\\fscx50"), "no half-width cells rendered");

    // Walk the model the same way the renderer does and check the pen: every
    // cell starts where the one before it ended.
    for caption in &captions {
        for region in &caption.regions {
            let mut pen = region.x;
            for ch in &region.chars {
                assert_eq!(ch.x, pen, "cell out of step in region at {}", region.y);
                pen += ch.section_width();
            }
            assert_eq!(pen, region.x + region.width);
        }
    }

    // And the events are in order, none of them of zero length.
    let mut last_end: Option<i64> = None;
    for event in &events {
        if let Some(last_end) = last_end {
            assert!(event.start_ms >= last_end, "events overlap");
        }
        assert!(event.end_ms > event.start_ms);
        last_end = Some(event.end_ms);
    }
}

/// A DRCS glyph off the air: 逢, which this broadcast defined as a bitmap
/// rather than send as a character, and which reads as 〓 in every text form.
///
/// Two things are being checked. That the bitmap is unpacked the way it was
/// transmitted — 2 bits per pixel, MSB first, no row padding — which nothing
/// else in the crate would notice getting wrong, because a wrong bit order is
/// still a plausible-looking `Vec<u8>`. And that the ASS renderer draws it
/// instead of substituting it.
#[test]
fn draws_a_drcs_glyph_that_no_font_has() {
    let mut decoder = Decoder::new(
        CaptionKind::Caption,
        Options {
            replace_msz_fullwidth_ascii: false,
            ..Options::default()
        },
    );
    let mut captions = Vec::new();
    for packet in pes_packets(DRCS_TS, 0x130) {
        if let Ok(Some(caption)) = decoder.decode(&packet.payload, packet.pts_ms()) {
            captions.push(caption);
        }
    }
    assert_eq!(captions.len(), 1);
    let caption = &captions[0];
    assert_eq!(caption.text, "〓引で屋敷の外に出ていたからね。");
    assert_eq!(caption.drcs.len(), 1);

    let glyph = caption.drcs.values().next().unwrap();
    assert_eq!((glyph.width, glyph.height), (36, 36));
    assert_eq!((glyph.depth, glyph.depth_bits), (4, 2));
    // The key a replacement table would be written against. It is over the
    // bytes as transmitted, so it must not move when the unpacking changes.
    assert_eq!(glyph.md5, "08ec83c4deb42158db4ed82c203a284e");

    // 逢 has an empty first column and ink in the second — the case that says
    // the bits are being read in the right order and from the right end. Every
    // row is sent twice, which is why the glyph is 36 tall and 18 rows of
    // detail; the renderer's rectangle merge is what that pays for.
    assert_eq!(glyph.level(0, 0), 0);
    assert_eq!(glyph.level(4, 0), 3, "the top-left stroke of the 辶");
    assert_eq!(glyph.level(4, 1), 3, "the row below repeats it");
    assert!(
        (0..36).all(|x| glyph.level(x, 0) == glyph.level(x, 1)),
        "rows are sent in pairs"
    );
    // Only the two extreme levels are used: a stencil sent at 2 bits.
    assert!((0..36).all(|y| (0..36).all(|x| matches!(glyph.level(x, y), 0 | 3))));

    let mut line: Timeline<Caption> = Timeline::new();
    let event = {
        line.push(caption, Some(caption.clone()));
        line.flush().expect("one event")
    };
    let script = ass::to_file(&[event], &ass::Options::default());
    assert!(
        !script.contains('〓'),
        "the glyph was substituted, not drawn"
    );
    // Drawn into a 36-wide cell from a 36-wide bitmap, so 1:1.
    assert!(script.contains("\\fscx100\\fscy100"), "{script}");
    // And the words around it are still words.
    assert!(script.contains("引で屋敷の外に出ていたからね"), "{script}");
}
