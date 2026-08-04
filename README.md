# libaribcaption-rs

ARIB STD-B24 closed-caption decoder in pure Rust — a port of the decoder
half of [libaribcaption](https://github.com/xqq/libaribcaption), with the
caption model and the renderers deliberately kept apart.

```text
TS ──► ts::PesAssembler ──► pes::parse ──► decoder::Decoder ──► model::Caption
                                                                    │
                                             render::vtt (live) ◄────┤
                                        render::ass (recordings) ◄───┤
                                      render::bitmap (recordings) ◄──┘
```

`model::Caption` is the contract: positions, sizes, colours, ruby flags and
DRCS glyphs — everything the broadcast sent. Each renderer then decides how
much of that to keep. WebVTT keeps text and timing (a subtitle track a
browser can toggle), ASS keeps the placement as well (a sidecar beside a
recording), and a pixel renderer keeps all of it.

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
- `model` — the caption model the decoder will fill in.

Not yet:

- `decoder` — the statement-body state machine: graphic set designation, C0 /
  C1 / CSI control codes, colours, sizes, DRCS definition, region and ruby
  derivation.
- `render::{vtt,ass,bitmap}`.

## Using it

```bash
# what caption streams does this service carry?
arib-caption pids < recording.ts

# structure of the caption stream: one line per data group
arib-caption dump < recording.ts
arib-caption dump --pid 0x130 --limit 20 < recording.ts
```

```text
pts=13162.043 seq=A mgmt tmd=Free langs=[jpn(id=1 fmt=8 tcs=0 dmf=0xa)] units=-
pts=13162.177 seq=A stmt lang=1 tmd=Free units=body(1),body(92)
```

## Tests

```bash
cargo test
```

`tests/broadcast.rs` runs against slices of a real NHK 総合 recording
(`tests/fixtures/`), which is where the assumptions get checked: an ISDB PMT
does not fit in one TS packet, and superimpose arrives as private_stream_2
with no PTS. Both were found that way, not by reading the standard.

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
