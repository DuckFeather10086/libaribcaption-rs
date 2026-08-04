//! Tests against bytes off the air, not bytes we invented.
//!
//! The fixtures are slices of an NHK 総合 recording made by the ferrite stack
//! (Tokyo, August 2026): the caption PID, the superimpose PID, and a PAT+PMT
//! pair. Synthetic vectors in the unit tests check the parsers' arithmetic;
//! these check that the arithmetic matches what a broadcaster actually sends,
//! which is where every assumption in this crate has failed so far.

use arib_caption::pes::{self, DataGroup, DataUnitKind, Tmd};
use arib_caption::ts::{PacketSplitter, PesAssembler, ServiceScanner, TS_PACKET_SIZE};

const CAPTION_TS: &[u8] = include_bytes!("fixtures/caption.ts");
const SUPERIMPOSE_TS: &[u8] = include_bytes!("fixtures/superimpose.ts");
const PSI_TS: &[u8] = include_bytes!("fixtures/psi.ts");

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
                assert!(units
                    .iter()
                    .all(|u| u.kind == DataUnitKind::StatementBody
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
