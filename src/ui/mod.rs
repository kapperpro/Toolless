//! Oberflächen der einzelnen Module. Jede Ansicht hält nur ihren Eingabezustand;
//! die Fachlogik liegt in `crate::services`.

pub mod blackout;
pub mod calculator;
pub mod clipboard;
pub mod clock;
#[path = "../../devices/ui.rs"]
pub mod devices;
pub mod games;
pub mod icons;
pub mod launcher;
pub mod minecraft;
pub mod monitor;
pub mod notes;
pub mod spotify;
pub mod system;
pub mod welcome;
