//! Renderers: what to do with a decoded [`crate::model::Caption`].
//!
//! Each one keeps a different amount of what the broadcast sent, because each
//! answers a different question:
//!
//! - [`vtt`] — text and timing, for a subtitle track a browser can toggle.
//!   Position survives only as "this one was at the top".
//! - `ass` (next) — placement, colour and size as well, for a sidecar beside a
//!   recording where a player will honour them.
//! - `bitmap` (after that) — every pixel, including DRCS glyphs no font has,
//!   for the recording that should look exactly like the broadcast.
//!
//! They share the model and nothing else. A decoder change is visible to all
//! three; a renderer change is visible to none of the others.

pub mod vtt;
