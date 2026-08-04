//! WebVTT: the text-and-timing renderer, for a subtitle track a browser can
//! turn on.
//!
//! The hard part is not the format, it is the timing. Most ARIB captions carry
//! no end time — [`Duration::Indefinite`] — and stay up until the next caption
//! replaces them, so a cue cannot be written when its caption is decoded. Only
//! the *next* caption (or a clear-screen, which is how a caption ends when
//! nothing follows it) says where the previous one stopped. [`CueStream`] holds
//! that one caption back and closes it when the answer arrives.

use std::fmt::Write as _;

use crate::model::{Caption, Duration};

/// A resolved subtitle cue: text with a start and an end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cue {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
    /// The caption sat in the upper half of the plane. Japanese broadcasts move
    /// captions up when something at the bottom of the frame matters — a score
    /// bar, a name caption — so a renderer that always places at the bottom
    /// covers exactly what the broadcaster was avoiding.
    pub top: bool,
}

/// How long a cue with no end time may stay on screen when nothing follows it.
///
/// A live stream can simply stop — the programme ends, the tuner is preempted —
/// leaving the last caption open forever. Somebody has to choose a number;
/// this is it.
pub const MAX_OPEN_MS: i64 = 30_000;

/// The end given to a caption that is still on screen.
///
/// Waiting for the real end is what makes a live subtitle track late: the end
/// only arrives with the *next* caption, and Japanese captions are 2 to 8
/// seconds apart. A consumer that must publish now — an HLS segmenter, whose
/// segment will be fetched within a second or two of being written — needs the
/// cue at its correct start with an approximate end, not a correct cue that
/// arrives after the moment has passed. Typical caption is 2-3 s, so this errs
/// slightly long; the real end replaces it as soon as it is known.
pub const PROVISIONAL_MS: i64 = 5_000;

/// Turns decoded captions into cues, resolving the open-ended ones.
#[derive(Debug, Default)]
pub struct CueStream {
    pending: Option<Pending>,
}

#[derive(Debug)]
struct Pending {
    start_ms: i64,
    /// Set only when the caption carried an explicit duration.
    end_ms: Option<i64>,
    text: String,
    top: bool,
}

impl CueStream {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one decoded caption. Returns the cue that this caption *closed*,
    /// if any — which is normally the one before it.
    pub fn push(&mut self, caption: &Caption) -> Option<Cue> {
        // A caption with no PTS cannot be timed. Superimpose arrives that way
        // (private_stream_2 has no PTS); it is not a subtitle track.
        let Some(pts) = caption.pts_ms else {
            return None;
        };

        let closed = self.close_at(pts);

        let text = visible_text(caption);
        if text.is_empty() {
            // Clear-screen, or a caption made only of DRCS with no replacement:
            // nothing to show, but it did end whatever was showing.
            return closed;
        }

        self.pending = Some(Pending {
            start_ms: pts,
            end_ms: match caption.duration {
                Duration::Millis(ms) => Some(pts + ms as i64),
                Duration::Indefinite => None,
            },
            text,
            top: is_top(caption),
        });
        closed
    }

    /// Close the open cue, if the stream ends.
    pub fn flush(&mut self) -> Option<Cue> {
        let pending = self.pending.take()?;
        let end = pending.end_ms.unwrap_or(pending.start_ms + MAX_OPEN_MS);
        Some(Cue {
            start_ms: pending.start_ms,
            end_ms: end,
            text: pending.text,
            top: pending.top,
        })
    }

    /// The start time of the caption still waiting for its end, if any.
    pub fn open_since(&self) -> Option<i64> {
        self.pending.as_ref().map(|p| p.start_ms)
    }

    /// The caption currently on screen as a publishable cue, its end
    /// provisional ([`PROVISIONAL_MS`]) unless the broadcast stated one.
    ///
    /// This is what a live consumer emits immediately, then supersedes with the
    /// closed cue. The alternative — waiting for the real end — is a subtitle
    /// track that runs seconds behind the picture.
    pub fn pending(&self) -> Option<Cue> {
        let pending = self.pending.as_ref()?;
        Some(Cue {
            start_ms: pending.start_ms,
            end_ms: pending
                .end_ms
                .unwrap_or(pending.start_ms + PROVISIONAL_MS),
            text: pending.text.clone(),
            top: pending.top,
        })
    }

    fn close_at(&mut self, at_ms: i64) -> Option<Cue> {
        let pending = self.pending.take()?;
        // An explicit duration wins, but never past the caption that replaced
        // it: a broadcast that says "3 s" and then sends a new line after 1 s
        // means the new line.
        let end = match pending.end_ms {
            Some(explicit) => explicit.min(at_ms),
            None => at_ms,
        };
        // Guard against a PTS that did not advance: a zero-length cue is
        // invisible and some players reject it.
        let end = end.max(pending.start_ms + 1);
        Some(Cue {
            start_ms: pending.start_ms,
            end_ms: end,
            text: pending.text,
            top: pending.top,
        })
    }
}

/// The text a subtitle track should show: the caption's text with ruby already
/// excluded by the decoder, trimmed of the trailing continuation arrow.
fn visible_text(caption: &Caption) -> String {
    // ➡ ends a line that continues in the next caption. It is a reading aid on
    // a TV screen and clutter in a subtitle track, where the next cue follows
    // immediately anyway.
    let text = caption.text.trim_end_matches('➡').trim();
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// True when every one of the caption's own regions sits in the top third of
/// the plane.
///
/// A third, not a half: this stream places ordinary dialogue anywhere from 28%
/// to 61% down the plane, because ARIB captions are positioned per line to dodge
/// whatever graphics are on screen. WebVTT can only say "up" or "down", so the
/// threshold has to be where a caption is unambiguously *not* subtitle-shaped.
fn is_top(caption: &Caption) -> bool {
    let mut any = false;
    let mut all_top = true;
    for region in caption.regions.iter().filter(|r| !r.is_ruby) {
        any = true;
        if region.y * 3 >= caption.plane_height {
            all_top = false;
        }
    }
    any && all_top
}

/// `HH:MM:SS.mmm`, the only timestamp form WebVTT accepts for hours.
pub fn timestamp(ms: i64) -> String {
    let ms = ms.max(0);
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        (ms / 60_000) % 60,
        (ms / 1000) % 60,
        ms % 1000
    )
}

fn escape(text: &str) -> String {
    // & first, or the escapes of the others get mangled.
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

impl Cue {
    /// The cue as it appears in a WebVTT file.
    pub fn to_block(&self) -> String {
        let mut out = String::new();
        let _ = write!(out, "{} --> {}", timestamp(self.start_ms), timestamp(self.end_ms));
        if self.top {
            // Two lines down from the top, which clears the channel logos that
            // sit in the corner.
            let _ = write!(out, " line:1");
        }
        let _ = writeln!(out);
        let _ = writeln!(out, "{}", escape(&self.text));
        out
    }
}

/// A whole WebVTT file: the header plus every cue. For a recording sidecar,
/// where all the cues are known.
pub fn to_file(cues: &[Cue]) -> String {
    let mut out = String::from("WEBVTT\n\n");
    for cue in cues {
        out.push_str(&cue.to_block());
        out.push('\n');
    }
    out
}

/// One WebVTT segment of an HLS subtitle rendition.
///
/// Cue times are the caption's own presentation timestamps — the PTS of the TS
/// the captions came out of — and `X-TIMESTAMP-MAP` is what tells the player
/// so. `MPEGTS:0,LOCAL:00:00:00.000` declares "cue time zero is PTS zero",
/// which is exactly true when the times are PTS, and lets the player subtract
/// the stream's own initial PTS to reach its media timeline. It only holds if
/// the video segments keep their input timestamps (`ffmpeg -copyts`); without
/// that the video restarts at zero and every cue lands hours late.
pub fn to_segment(cues: &[Cue]) -> String {
    let mut out = String::from("WEBVTT\nX-TIMESTAMP-MAP=MPEGTS:0,LOCAL:00:00:00.000\n\n");
    for cue in cues {
        out.push_str(&cue.to_block());
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CaptionRegion, Duration};

    fn caption(pts_ms: i64, text: &str, duration: Duration) -> Caption {
        Caption {
            text: text.into(),
            pts_ms: Some(pts_ms),
            duration,
            regions: vec![CaptionRegion {
                y: 480,
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn an_open_caption_ends_where_the_next_one_starts() {
        let mut stream = CueStream::new();
        assert_eq!(
            stream.push(&caption(1_000, "ひとつめ", Duration::Indefinite)),
            None,
            "the first caption closes nothing"
        );
        let cue = stream
            .push(&caption(3_500, "ふたつめ", Duration::Indefinite))
            .expect("the first cue is now closed");
        assert_eq!(cue.start_ms, 1_000);
        assert_eq!(cue.end_ms, 3_500);
        assert_eq!(cue.text, "ひとつめ");
        assert_eq!(stream.open_since(), Some(3_500));
    }

    #[test]
    fn a_clear_screen_ends_the_caption_before_it() {
        let mut stream = CueStream::new();
        stream.push(&caption(1_000, "きえます", Duration::Indefinite));
        let mut clear = caption(2_000, "", Duration::Indefinite);
        clear.regions.clear();
        clear.clear_screen = true;
        let cue = stream.push(&clear).expect("closed by the clear");
        assert_eq!((cue.start_ms, cue.end_ms), (1_000, 2_000));
        assert_eq!(stream.open_since(), None);
    }

    #[test]
    fn an_explicit_duration_is_honoured_but_never_overruns() {
        let mut stream = CueStream::new();
        stream.push(&caption(1_000, "みじかい", Duration::Millis(2_000)));
        // Nothing follows for a while: the explicit end stands.
        let cue = stream
            .push(&caption(10_000, "つぎ", Duration::Indefinite))
            .unwrap();
        assert_eq!(cue.end_ms, 3_000);

        // Something follows sooner than the stated duration: it wins.
        let mut stream = CueStream::new();
        stream.push(&caption(1_000, "みじかい", Duration::Millis(5_000)));
        let cue = stream
            .push(&caption(2_000, "つぎ", Duration::Indefinite))
            .unwrap();
        assert_eq!(cue.end_ms, 2_000);
    }

    /// The caption on screen is publishable before its end is known — the
    /// point being that a live consumer never has to wait for the next caption.
    #[test]
    fn the_pending_caption_is_publishable_with_a_provisional_end() {
        let mut stream = CueStream::new();
        assert!(stream.pending().is_none());

        stream.push(&caption(1_000, "いま出ている", Duration::Indefinite));
        let open = stream.pending().expect("a pending cue");
        assert_eq!(open.start_ms, 1_000);
        assert_eq!(open.end_ms, 1_000 + PROVISIONAL_MS);
        assert_eq!(open.text, "いま出ている");

        // A stated duration is not provisional at all.
        let mut stream = CueStream::new();
        stream.push(&caption(1_000, "みじかい", Duration::Millis(2_000)));
        assert_eq!(stream.pending().unwrap().end_ms, 3_000);

        // Once it closes, the real end supersedes it and nothing is pending.
        let closed = stream
            .push(&caption(1_500, "つぎ", Duration::Indefinite))
            .expect("closed");
        assert_eq!(closed.end_ms, 1_500);
        assert_eq!(stream.pending().unwrap().start_ms, 1_500);
    }

    #[test]
    fn flush_bounds_a_cue_nothing_ever_closed() {
        let mut stream = CueStream::new();
        stream.push(&caption(1_000, "さいご", Duration::Indefinite));
        let cue = stream.flush().expect("flushed");
        assert_eq!(cue.end_ms, 1_000 + MAX_OPEN_MS);
        assert!(stream.flush().is_none());
    }

    #[test]
    fn the_continuation_arrow_is_dropped() {
        let mut stream = CueStream::new();
        stream.push(&caption(0, "つづく➡", Duration::Indefinite));
        let cue = stream.push(&caption(1_000, "つぎ", Duration::Indefinite)).unwrap();
        assert_eq!(cue.text, "つづく");
    }

    #[test]
    fn top_captions_get_a_line_setting() {
        let mut top = caption(0, "うえ", Duration::Indefinite);
        top.regions[0].y = 40;
        let mut stream = CueStream::new();
        stream.push(&top);
        let cue = stream.push(&caption(1_000, "した", Duration::Indefinite)).unwrap();
        assert!(cue.top);
        assert!(cue.to_block().contains("line:1"), "{}", cue.to_block());
    }

    #[test]
    fn markup_in_caption_text_is_escaped() {
        let cue = Cue {
            start_ms: 0,
            end_ms: 1_000,
            text: "<b> & </b>".into(),
            top: false,
        };
        assert!(cue.to_block().contains("&lt;b&gt; &amp; &lt;/b&gt;"));
    }

    #[test]
    fn a_file_and_a_segment_differ_by_the_timestamp_map() {
        let cues = vec![Cue {
            start_ms: 13_427_175,
            end_ms: 13_429_243,
            text: "国内アーティスト楽曲の多くが".into(),
            top: false,
        }];
        let file = to_file(&cues);
        assert!(file.starts_with("WEBVTT\n\n"));
        assert!(file.contains("03:43:47.175 --> 03:43:49.243"));

        let segment = to_segment(&cues);
        assert!(segment.contains("X-TIMESTAMP-MAP=MPEGTS:0,LOCAL:00:00:00.000"));
        assert!(segment.contains("03:43:47.175 --> 03:43:49.243"));
    }
}
