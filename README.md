# libaribcaption-rs

ARIB STD-B24 closed-caption decoder in pure Rust — a port of the decoder
half of [libaribcaption](https://github.com/xqq/libaribcaption), with the
caption model and the renderers deliberately kept apart.

```text
TS ──► ts::PesAssembler ──► pes::parse ──► decoder::Decoder ──► model::Caption
                                                                    │
                                             render::vtt (live) ◄────┤
                                        render::ass (recordings) ◄───┤
                                       render::json (a renderer  ◄───┤
                                        in another process)          │
                                      render::bitmap (recordings) ◄──┘
```

`model::Caption` is the contract: positions, sizes, colours, ruby flags and
DRCS glyphs — everything the broadcast sent. Each renderer then decides how
much of that to keep. WebVTT keeps text and timing (a subtitle track a
browser can toggle), ASS keeps the placement as well (a sidecar beside a
recording), JSON keeps all of it by rendering none of it — the model itself,
for a consumer that will draw the caption somewhere this process cannot reach
— and a pixel renderer keeps all of it as pixels.

No C dependencies, no bindings: the stack this belongs to cross-compiles to
arm64 as a one-liner and should keep doing so.

## Status

Implemented:

- `ts` — enough MPEG-TS to work from a service stream: PES reassembly for one
  PID, PSI section reassembly across packets, and caption/superimpose PID
  discovery from the PMT's component tag.
- `pes` — the independent-PES layer: data group (management / statement),
  language info, writing format, TMD and OTM/STM timecodes, and the data unit
  loop (statement body, DRCS, bitmap, …).
- `decoder` — the statement-body state machine: graphic set designation and
  invocation, C0 / C1 / CSI control codes, the colour table, character sizes,
  DRCS glyph definition, positioning, and region / ruby derivation.
- `b24` — the coded character set: code sets, control codes, the CLUT, and the
  conversion to Unicode including the ARIB additional symbols and their PUA
  aliases.
- `model` — what all of the above produces.
- `render::timeline` — when a caption ends, which most of them do not say.
  Shared by every timed renderer, because two copies of it would drift.
- `render::vtt` — text and timing, as a file or as one HLS segment.
- `render::ass` — position, colour, cell size and ruby as well: `PlayRes` is
  the caption plane, so the model's coordinates are written out unchanged.
  DRCS glyphs are drawn as vector outlines, one rectangle per run of set
  pixels, so a character no font has still appears.
- `render::json` — no rendering at all: `model::Caption` serialised whole, DRCS
  bitmaps base64'd exactly as transmitted, defaults omitted. `cues --regions`
  attaches it to each live cue, which is how ferrite's browser overlay draws
  ARIB captions on a canvas over live TV.

Not yet:

- `render::bitmap` — every pixel, for a rendition that needs no player support
  at all. ASS now covers what it was mainly wanted for.
- DRCS glyph → Unicode replacement (a table keyed by the glyph's MD5). It still
  matters for the *text* forms, where a DRCS character reads as 〓;
  `arib-caption drcs` prints each glyph so a table can be built from what a
  stream actually sends.
- Enclosures (ARIB's ruled boxes around a cell) are in the model. The ASS
  renderer does not draw them; `render::json` passes them on and ferrite's
  browser overlay does.

## Using it

```bash
# what caption streams does this service carry?
arib-caption pids < recording.ts

# the captions themselves
arib-caption text < recording.ts

# a sidecar for a recording: words only, or words where they were sent
arib-caption vtt < recording.ts > recording.vtt
arib-caption ass < recording.ts > recording.ass

# the live form: one JSON cue per line, flushed as it is known. --regions adds
# the whole caption model to each line — cells, colours, sizes, DRCS bitmaps —
# for a consumer that will draw the caption itself rather than show the words.
arib-caption cues --regions < stream.ts

# the glyphs this stream defined for itself, drawn
arib-caption drcs < recording.ts

# and the structure underneath, for when text comes out empty
arib-caption dump --pid 0x130 --limit 20 < recording.ts
```

A sidecar's times have to be the player's, and a caption's PTS is not: it is
hours into the broadcast day. `--anchor` decides what zero means — by default
the earliest audio/video PTS in the file, which is how a demuxer decides it
too. `--anchor raw` keeps broadcast PTS, which is what the live `cues` form
needs, since there `X-TIMESTAMP-MAP` does the reconciling instead.

`ass` wants a rounded gothic, as ARIB specifies and a television draws. The
default is `Rounded Mplus 1c` — note the name: Google Fonts lists that family
as *M PLUS Rounded 1c*, but the installed `.ttf` says `Rounded Mplus 1c`, and
fontconfig matches the latter. `--font` overrides it.

```text
$ arib-caption text < recording.ts
03:43:47.175 +until next 960x540 regions=1 [clear] 国内アーティスト楽曲の多くが➡
03:43:49.243 +until next 960x540 regions=1 [clear] アニメ関連。
03:43:51.379 +2.3s 960x540 regions=2 [clear] いまやアニソンは…
03:44:06.194 +until next 960x540 regions=2 [clear ruby=1] 「MUSIC AWARDS JAPAN ２０２６」。

$ arib-caption dump < recording.ts
pts=13162.043 seq=A mgmt tmd=Free langs=[jpn(id=1 fmt=8 tcs=0 dmf=0xa)] units=-
pts=13162.177 seq=A stmt lang=1 tmd=Free units=body(1),body(92)
```

`+until next` is the common case and the reason a renderer cannot emit a cue
the moment it decodes one: most ARIB captions have no end time and run until
the next caption replaces them.

## Tests

```bash
cargo test
```

`tests/broadcast.rs` runs against slices of real NHK 総合 recordings
(`tests/fixtures/`), which is where the assumptions get checked: an ISDB PMT
does not fit in one TS packet, and superimpose arrives as private_stream_2
with no PTS. Both were found that way, not by reading the standard.

`fixtures/drcs.ts` is five packets carrying one caption whose first character
is a DRCS glyph — 逢, which the broadcast sent as a 36×36 bitmap rather than as
a character. Real DRCS is rare in full-seg captions and it is the only sample
in hours of recordings, which is exactly why it is kept: a bitmap unpacked with
the wrong bit order is still a plausible `Vec<u8>`, and nothing but a glyph you
can recognize will tell you.

## Where it's used

[`ferrite`](https://github.com/DuckFeather10086/ferrite) — the Go daemon for a
self-hosted ISDB-T stack — pipes a descrambled service TS in and serves the
result as a subtitle track. Sibling crates:
[`libaribb24-rs`](https://github.com/DuckFeather10086/libaribb24-rs) (B24
*text*, for EIT and SDT strings),
[`dvb-rs`](https://github.com/DuckFeather10086/dvb-rs) (tuning and PID taps),
[`libaribb25-rs`](https://github.com/DuckFeather10086/libaribb25-rs) (B25
descrambling).

## License

MIT OR Apache-2.0, matching upstream's terms.
