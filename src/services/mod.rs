//! Fachlogik ohne GUI-Bezug: jede Funktion der App als eigenes Modul.

pub mod autostart;
pub mod calc;
pub mod clipboard;
pub mod clock;
pub mod games;
pub mod gpu;
pub mod hwinfo;

pub mod icons;
pub mod launcher;
pub mod minecraft;
pub mod monitor;
pub mod nbt;
pub mod note_blocks;
pub mod notes;
pub mod pdf;
pub mod pdh;
pub mod perf_parse;
pub mod power;
pub mod smart;
pub mod spotify;
pub mod startup;
// Handy-Synchronisierung (Alpha, Tab „Geräte“): liegt im Ordner `devices`.
#[path = "../../devices/sync.rs"]
pub mod sync;

pub mod winsys;
#[path = "../../devices/wol.rs"]
pub mod wol;
