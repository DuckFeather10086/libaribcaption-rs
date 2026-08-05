//! Just enough MPEG-TS to find the caption PID and reassemble its PES packets.
//!
//! This exists because the caption stream reaches us as a transport stream and
//! nothing else in the pipeline will hand it over decoded: ferrite feeds a
//! service TS from its fanout, and a recording on disk is the same bytes. A
//! full demuxer is not needed — one PID, one PES per presentation, and the PTS
//! that goes with it.
//!
//! [`ServiceScanner`] answers "which PID carries the captions", which cannot be
//! assumed: it differs per service, and the superimpose stream sits on its own
//! PID with the same stream type. The PMT's component tag is what separates
//! them (ARIB TR-B14: 0x30..0x37 caption, 0x38..0x3F superimpose).

pub const TS_PACKET_SIZE: usize = 188;
const SYNC_BYTE: u8 = 0x47;

/// A reassembled PES packet from one PID.
#[derive(Clone, Debug)]
pub struct PesPacket {
    /// Presentation timestamp in 90 kHz units, if the PES carried one.
    pub pts_90k: Option<u64>,
    /// The PES payload — for caption streams this starts at `data_identifier`,
    /// which is what [`crate::pes::parse`] wants.
    pub payload: Vec<u8>,
}

impl PesPacket {
    /// PTS in milliseconds.
    pub fn pts_ms(&self) -> Option<i64> {
        self.pts_90k.map(|p| (p / 90) as i64)
    }
}

/// Reassembles PES packets for a single PID.
///
/// Feed it whole 188-byte packets; it yields a [`PesPacket`] when one is
/// complete. The last packet of a stream needs [`PesAssembler::flush`], since
/// completion is normally recognized by the next packet's PUSI.
#[derive(Debug)]
pub struct PesAssembler {
    pid: u16,
    buf: Vec<u8>,
    /// `PES_packet_length` of the PES being assembled, when it was non-zero.
    /// Private streams always set it, so this is the normal path and a caption
    /// PES completes without waiting for whatever comes next.
    expect: Option<usize>,
    started: bool,
    /// PTS of the PES under assembly, read from its header.
    pts: Option<u64>,
    continuity: Option<u8>,
    /// Packets dropped because the continuity counter jumped — a signal for
    /// the caller that the tuner is losing bytes, not that parsing is broken.
    pub discontinuities: u64,
}

impl PesAssembler {
    pub fn new(pid: u16) -> Self {
        Self {
            pid,
            buf: Vec::with_capacity(4096),
            expect: None,
            started: false,
            pts: None,
            continuity: None,
            discontinuities: 0,
        }
    }

    pub fn pid(&self) -> u16 {
        self.pid
    }

    /// Push one TS packet. Packets for other PIDs are ignored.
    pub fn push(&mut self, packet: &[u8]) -> Option<PesPacket> {
        if packet.len() != TS_PACKET_SIZE || packet[0] != SYNC_BYTE {
            return None;
        }
        let pid = (((packet[1] & 0x1f) as u16) << 8) | packet[2] as u16;
        if pid != self.pid {
            return None;
        }
        let pusi = packet[1] & 0x40 != 0;
        let adaptation = packet[3] & 0x20 != 0;
        let has_payload = packet[3] & 0x10 != 0;
        let cc = packet[3] & 0x0f;

        if !has_payload {
            return None;
        }

        let mut offset = 4usize;
        if adaptation {
            let len = packet[4] as usize;
            offset += 1 + len;
            if offset >= TS_PACKET_SIZE {
                return None;
            }
        }
        let payload = &packet[offset..];

        // Continuity: a gap means the PES under assembly has a hole in it, so
        // drop it rather than hand a decoder bytes that shifted underneath it.
        if let Some(prev) = self.continuity {
            let expected = (prev + 1) & 0x0f;
            if cc != expected {
                self.discontinuities += 1;
                if !pusi {
                    self.reset();
                    self.continuity = Some(cc);
                    return None;
                }
            }
        }
        self.continuity = Some(cc);

        let mut out = None;
        if pusi {
            // A new PES starts here; whatever was pending is as complete as it
            // will ever be.
            out = self.take();
            self.start(payload);
        } else if self.started {
            self.buf.extend_from_slice(payload);
        }

        if out.is_none() {
            if let Some(expect) = self.expect {
                if self.buf.len() >= expect {
                    self.buf.truncate(expect);
                    out = self.take();
                }
            }
        }
        out
    }

    /// Finish the PES currently under assembly, if any.
    pub fn flush(&mut self) -> Option<PesPacket> {
        self.take()
    }

    fn reset(&mut self) {
        self.buf.clear();
        self.expect = None;
        self.started = false;
        self.pts = None;
    }

    fn start(&mut self, payload: &[u8]) {
        self.reset();
        // packet_start_code_prefix 00 00 01, then stream_id.
        if payload.len() < 6 || payload[0] != 0x00 || payload[1] != 0x00 || payload[2] != 0x01 {
            return;
        }
        let stream_id = payload[3];
        let pes_packet_length = ((payload[4] as usize) << 8) | payload[5] as usize;

        // Captions come as private_stream_1 (0xBD), which carries the ordinary
        // PES header — flags, header length, and the PTS the caption is timed
        // by. Superimpose comes as private_stream_2 (0xBF), which by definition
        // has no header extension at all: the data group starts immediately
        // after the length, and there is no PTS, since a superimpose is shown
        // on arrival. Reading 0xBF as if it were 0xBD swallows the first bytes
        // of the data group and the stream looks empty.
        let body_start = match stream_id {
            0xbf => 6usize,
            0xbd => {
                if payload.len() < 9 {
                    return;
                }
                let header_len = payload[8] as usize;
                let start = 9 + header_len;
                if start > payload.len() {
                    return;
                }
                if payload[7] & 0x80 != 0 && header_len >= 5 && payload.len() >= 14 {
                    self.pts = parse_pts(&payload[9..14]);
                }
                start
            }
            // Anything else on this PID is not ours (padding, or a stream the
            // PMT mislabelled).
            _ => return,
        };

        self.started = true;
        // PES_packet_length counts the bytes after its own two, so the body is
        // that minus the header this stream_id carries.
        let consumed = body_start - 6;
        self.expect = if pes_packet_length > consumed {
            Some(pes_packet_length - consumed)
        } else {
            None
        };
        self.buf.extend_from_slice(&payload[body_start..]);
    }

    fn take(&mut self) -> Option<PesPacket> {
        if !self.started || self.buf.is_empty() {
            self.reset();
            return None;
        }
        let payload = std::mem::take(&mut self.buf);
        let pts_90k = self.pts;
        self.reset();
        Some(PesPacket { pts_90k, payload })
    }
}

/// The presentation timestamp of a packet that starts an audio or video PES,
/// in milliseconds — nothing, for any other packet.
///
/// This is how a sidecar renderer finds the zero a player will use. Caption
/// times are broadcast PTS, hours into the day; a player's timeline for a
/// transport stream starts at the earliest PTS the file contains, which is
/// what the *media* streams carry. Taking the minimum over the head of the
/// file is exactly how a demuxer decides it, so an `.ass` or `.vtt` timed
/// against it lines up with the picture.
///
/// Only stream ids 0xC0–0xEF are considered: audio and video. Private streams
/// (captions among them) are deliberately excluded — the first caption can be
/// minutes into a recording, which would put the whole sidecar that far out.
pub fn pes_pts_ms(packet: &[u8]) -> Option<i64> {
    let (_, payload, pusi) = payload_of(packet)?;
    if !pusi || payload.len() < 14 || payload[0..3] != [0x00, 0x00, 0x01] {
        return None;
    }
    if !(0xc0..=0xef).contains(&payload[3]) {
        return None;
    }
    // PTS_DTS_flags, then the fixed position the PTS occupies when set.
    if payload[7] & 0x80 == 0 || (payload[8] as usize) < 5 {
        return None;
    }
    parse_pts(&payload[9..14]).map(|pts| (pts / 90) as i64)
}

/// 33-bit PTS split across 5 bytes with marker bits between the pieces.
fn parse_pts(b: &[u8]) -> Option<u64> {
    if b.len() < 5 {
        return None;
    }
    Some(
        (((b[0] >> 1) & 0x07) as u64) << 30
            | (b[1] as u64) << 22
            | (((b[2] >> 1) & 0x7f) as u64) << 15
            | (b[3] as u64) << 7
            | ((b[4] >> 1) as u64),
    )
}

/// A caption-carrying elementary stream found in the PMT.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptionStream {
    pub pid: u16,
    pub service_id: u16,
    /// The stream_identifier_descriptor's component tag, which is what
    /// distinguishes captions (0x30..0x37) from superimpose (0x38..0x3F).
    pub component_tag: Option<u8>,
}

impl CaptionStream {
    pub fn is_superimpose(&self) -> bool {
        matches!(self.component_tag, Some(tag) if (0x38..=0x3f).contains(&tag))
    }
}

/// Finds caption PIDs by reading PAT and PMT off the stream.
///
/// Sections are reassembled across packets, which is not optional: an ISDB PMT
/// carrying the ARIB descriptors runs past 184 bytes routinely — NHK's is 210 —
/// so a scanner that only reads sections fitting in one packet finds nothing at
/// all on a real broadcast.
#[derive(Debug, Default)]
pub struct ServiceScanner {
    pmt_pids: Vec<(u16, u16)>, // (program_number, pmt_pid)
    readers: Vec<(u16, SectionReader)>,
    found: Vec<CaptionStream>,
}

impl ServiceScanner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed a TS packet. Returns the caption streams known so far.
    pub fn push(&mut self, packet: &[u8]) -> &[CaptionStream] {
        let Some((pid, payload, pusi)) = payload_of(packet) else {
            return &self.found;
        };
        let is_pat = pid == 0;
        let is_pmt = self.pmt_pids.iter().any(|&(_, p)| p == pid);
        if !is_pat && !is_pmt {
            return &self.found;
        }

        // Collect first, parse after: the reader borrow has to end before
        // parse_pat can touch self.pmt_pids.
        let sections = {
            let reader = match self.readers.iter().position(|&(p, _)| p == pid) {
                Some(i) => &mut self.readers[i].1,
                None => {
                    self.readers.push((pid, SectionReader::default()));
                    &mut self.readers.last_mut().unwrap().1
                }
            };
            let mut sections = Vec::new();
            reader.push(payload, pusi, &mut sections);
            sections
        };
        for section in sections {
            if is_pat {
                self.parse_pat(&section);
            } else {
                self.parse_pmt(&section);
            }
        }
        &self.found
    }

    pub fn streams(&self) -> &[CaptionStream] {
        &self.found
    }

    /// The caption (not superimpose) PID, if one has been seen.
    pub fn caption_pid(&self) -> Option<u16> {
        self.found
            .iter()
            .find(|s| !s.is_superimpose())
            .map(|s| s.pid)
    }

    /// The superimpose PID, if one has been seen.
    pub fn superimpose_pid(&self) -> Option<u16> {
        self.found
            .iter()
            .find(|s| s.is_superimpose())
            .map(|s| s.pid)
    }

    fn parse_pat(&mut self, section: &[u8]) {
        if section.is_empty() || section[0] != 0x00 {
            return;
        }
        let Some(body) = section_body(section) else {
            return;
        };
        // program_number(2) + PMT PID(2) per entry, after the 5 bytes of
        // table-specific header that section_body already skipped.
        for entry in body.chunks_exact(4) {
            let program = ((entry[0] as u16) << 8) | entry[1] as u16;
            let pid = (((entry[2] & 0x1f) as u16) << 8) | entry[3] as u16;
            if program != 0 && !self.pmt_pids.iter().any(|&(pr, _)| pr == program) {
                self.pmt_pids.push((program, pid));
            }
        }
    }

    fn parse_pmt(&mut self, section: &[u8]) {
        if section.is_empty() || section[0] != 0x02 {
            return;
        }
        let service_id = ((section[3] as u16) << 8) | section[4] as u16;
        let Some(body) = section_body(section) else {
            return;
        };
        if body.len() < 4 {
            return;
        }
        let program_info_length = (((body[2] & 0x0f) as usize) << 8) | body[3] as usize;
        let mut off = 4 + program_info_length;
        while off + 5 <= body.len() {
            let stream_type = body[off];
            let pid = (((body[off + 1] & 0x1f) as u16) << 8) | body[off + 2] as u16;
            let es_info_length = (((body[off + 3] & 0x0f) as usize) << 8) | body[off + 4] as usize;
            let desc_start = off + 5;
            let desc_end = desc_start + es_info_length;
            if desc_end > body.len() {
                break;
            }
            // 0x06 is PES carrying private data — captions, superimpose, and
            // the data broadcasting streams all share it, so the component tag
            // decides.
            if stream_type == 0x06 {
                let component_tag = component_tag(&body[desc_start..desc_end]);
                if matches!(component_tag, Some(tag) if (0x30..=0x3f).contains(&tag)) {
                    let stream = CaptionStream {
                        pid,
                        service_id,
                        component_tag,
                    };
                    if !self.found.contains(&stream) {
                        self.found.push(stream);
                    }
                }
            }
            off = desc_end;
        }
    }
}

/// Reassembles PSI sections arriving on one PID.
///
/// A section start carries a `pointer_field` saying how many bytes of the
/// *previous* section come first, which is how two tables share a packet.
#[derive(Debug, Default)]
struct SectionReader {
    buf: Vec<u8>,
    started: bool,
}

impl SectionReader {
    fn push(&mut self, payload: &[u8], pusi: bool, out: &mut Vec<Vec<u8>>) {
        let mut rest = payload;
        if pusi {
            if rest.is_empty() {
                return;
            }
            let pointer = (rest[0] as usize).min(rest.len() - 1);
            rest = &rest[1..];
            let (tail, next) = rest.split_at(pointer);
            if self.started {
                self.buf.extend_from_slice(tail);
                self.drain(out);
            }
            // A section start abandons anything still incomplete: its missing
            // bytes are never coming.
            self.buf.clear();
            self.started = !next.is_empty() && next[0] != 0xff;
            if self.started {
                self.buf.extend_from_slice(next);
            }
        } else if self.started {
            self.buf.extend_from_slice(rest);
        }
        self.drain(out);
    }

    fn drain(&mut self, out: &mut Vec<Vec<u8>>) {
        while self.started && self.buf.len() >= 3 {
            let length = (((self.buf[1] & 0x0f) as usize) << 8) | self.buf[2] as usize;
            let total = 3 + length;
            if self.buf.len() < total {
                return;
            }
            out.push(self.buf[..total].to_vec());
            self.buf.drain(..total);
            // What follows is another section or 0xFF stuffing.
            if self.buf.first().map_or(true, |&b| b == 0xff) {
                self.buf.clear();
                self.started = false;
            }
        }
    }
}

/// PID, payload and payload-unit-start flag of a TS packet that has a payload.
fn payload_of(packet: &[u8]) -> Option<(u16, &[u8], bool)> {
    if packet.len() != TS_PACKET_SIZE || packet[0] != SYNC_BYTE {
        return None;
    }
    if packet[3] & 0x10 == 0 {
        return None;
    }
    let pid = (((packet[1] & 0x1f) as u16) << 8) | packet[2] as u16;
    let pusi = packet[1] & 0x40 != 0;
    let mut offset = 4usize;
    if packet[3] & 0x20 != 0 {
        offset += 1 + packet[4] as usize;
    }
    if offset >= TS_PACKET_SIZE {
        return None;
    }
    Some((pid, &packet[offset..], pusi))
}

/// Contents of a section between its header and its CRC, or `None` if the
/// section does not fit in this packet.
fn section_body(section: &[u8]) -> Option<&[u8]> {
    if section.len() < 8 {
        return None;
    }
    let section_length = (((section[1] & 0x0f) as usize) << 8) | section[2] as usize;
    let end = 3 + section_length;
    if end > section.len() || section_length < 9 {
        return None;
    }
    // Skip the 5 bytes after section_length (table id extension, version,
    // section numbers) and stop before the 4-byte CRC.
    Some(&section[8..end - 4])
}

fn component_tag(descriptors: &[u8]) -> Option<u8> {
    let mut off = 0usize;
    while off + 2 <= descriptors.len() {
        let tag = descriptors[off];
        let len = descriptors[off + 1] as usize;
        let body = descriptors.get(off + 2..off + 2 + len)?;
        // stream_identifier_descriptor
        if tag == 0x52 && !body.is_empty() {
            return Some(body[0]);
        }
        off += 2 + len;
    }
    None
}

/// Splits a byte stream into TS packets, tolerating a stream that does not
/// start on a packet boundary.
#[derive(Debug, Default)]
pub struct PacketSplitter {
    buf: Vec<u8>,
    synced: bool,
}

impl PacketSplitter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append bytes, then call [`PacketSplitter::next_packet`] until it is None.
    pub fn feed(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    pub fn next_packet(&mut self) -> Option<[u8; TS_PACKET_SIZE]> {
        if !self.synced {
            // Resync: a sync byte that is followed by another one a packet
            // later. A single 0x47 inside video payload is common; two in step
            // is not.
            let mut i = 0usize;
            loop {
                if i + TS_PACKET_SIZE + 1 > self.buf.len() {
                    if i > 0 {
                        self.buf.drain(..i);
                    }
                    return None;
                }
                if self.buf[i] == SYNC_BYTE && self.buf[i + TS_PACKET_SIZE] == SYNC_BYTE {
                    self.buf.drain(..i);
                    self.synced = true;
                    break;
                }
                i += 1;
            }
        }
        if self.buf.len() < TS_PACKET_SIZE {
            return None;
        }
        if self.buf[0] != SYNC_BYTE {
            // Lost alignment — resync on the next call.
            self.synced = false;
            self.buf.drain(..1);
            return None;
        }
        let mut packet = [0u8; TS_PACKET_SIZE];
        packet.copy_from_slice(&self.buf[..TS_PACKET_SIZE]);
        self.buf.drain(..TS_PACKET_SIZE);
        Some(packet)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts_packet(pid: u16, pusi: bool, cc: u8, payload: &[u8]) -> [u8; TS_PACKET_SIZE] {
        let mut p = [0xffu8; TS_PACKET_SIZE];
        p[0] = SYNC_BYTE;
        p[1] = ((pid >> 8) as u8 & 0x1f) | if pusi { 0x40 } else { 0 };
        p[2] = (pid & 0xff) as u8;
        p[3] = 0x10 | (cc & 0x0f);
        p[4..4 + payload.len()].copy_from_slice(payload);
        p
    }

    /// PES header for a private_stream_1 packet with a PTS, then `body`.
    fn pes(body: &[u8], pts_90k: u64) -> Vec<u8> {
        let mut v = vec![0x00, 0x00, 0x01, 0xbd];
        let len = 3 + 5 + body.len();
        v.push((len >> 8) as u8);
        v.push((len & 0xff) as u8);
        v.push(0x80);
        v.push(0x80); // PTS present
        v.push(5); // header length
        let p = pts_90k;
        v.push(0x21 | (((p >> 30) as u8 & 0x07) << 1));
        v.push(((p >> 22) & 0xff) as u8);
        v.push((((p >> 15) & 0x7f) as u8) << 1 | 1);
        v.push(((p >> 7) & 0xff) as u8);
        v.push(((p & 0x7f) as u8) << 1 | 1);
        v.extend_from_slice(body);
        v
    }

    #[test]
    fn reassembles_one_pes_with_pts() {
        let body = [0x80u8, 0xff, 0xf0, 0x00, 0x00, 0x00, 0x00, 0x00];
        let mut asm = PesAssembler::new(0x130);
        // A PES that fits in one packet completes on PES_packet_length alone.
        let out = asm.push(&ts_packet(0x130, true, 0, &pes(&body, 90_000)));
        let pkt = out.expect("completed PES");
        assert_eq!(pkt.pts_90k, Some(90_000));
        assert_eq!(pkt.pts_ms(), Some(1000));
        assert_eq!(pkt.payload, body);
    }

    #[test]
    fn ignores_other_pids() {
        let mut asm = PesAssembler::new(0x130);
        assert!(asm
            .push(&ts_packet(0x100, true, 0, &pes(&[0x80, 0xff, 0xf0], 0)))
            .is_none());
    }

    #[test]
    fn splitter_resyncs_on_garbage_prefix() {
        let mut split = PacketSplitter::new();
        let a = ts_packet(0x130, true, 0, &[0x01]);
        let b = ts_packet(0x130, false, 1, &[0x02]);
        let mut stream = vec![0x00, 0x47, 0x11]; // junk, including a false sync
        stream.extend_from_slice(&a);
        stream.extend_from_slice(&b);
        split.feed(&stream);
        let first = split.next_packet().expect("first packet");
        assert_eq!(first[..4], a[..4]);
        let second = split.next_packet().expect("second packet");
        assert_eq!(second[..4], b[..4]);
    }
}
