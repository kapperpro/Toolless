//! Geräte: Verbindung zur Handy-App „Toolless Mobile“. Zeigt Adressen dieses PCs, den
//! Kopplungscode und die gekoppelten Handys.

use std::time::Duration;

use eframe::egui::{self, Align, Layout, RichText, Ui};

use crate::{
    app::Shared,
    i18n::{t, td},
    services::{
        notes::now_ms,
        sync::{self, Firewall},
    },
    theme,
};

#[derive(Default)]
pub struct DevicesView {
    /// Wartet auf Bestätigung: Gerät entfernen (ID).
    confirm_remove: Option<String>,
}

impl DevicesView {
    pub fn ui(&mut self, ui: &mut Ui, shared: &mut Shared) {
        let p = shared.palette;
        let state = shared.sync.state();
        // Restzeit des Codes läuft sichtbar herunter.
        ui.ctx().request_repaint_after(Duration::from_secs(1));

        ui.label(
            theme::secondary(
                &p,
                t("Verbinde die Handy-App „Toolless Mobile“, um Notizen, Snippets und Spotify auf dem Handy zu nutzen. Im selben WLAN findet die App diesen PC von selbst; von unterwegs verbindet sie sich über Tailscale."),
            )
            .size(13.0),
        );
        ui.add_space(8.0);

        if let Some(error) = &state.error {
            ui.label(RichText::new(td(error.clone())).color(p.danger).size(13.0));
            ui.add_space(6.0);
        }

        // ── Firewall: ohne Freigabe verwirft Windows alle Anfragen vom Handy ──
        if matches!(state.firewall, Firewall::Missing | Firewall::Blocked) {
            theme::card(&p).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(t("Die Windows-Firewall blockiert das Handy"))
                                .strong()
                                .color(p.danger),
                        );
                        let detail = if state.firewall == Firewall::Blocked {
                            t("Windows hat Toolless gesperrt (z. B. nach „Abbrechen“ in der Firewall-Abfrage). Das Handy erreicht den PC deshalb nicht.")
                        } else {
                            t("Es fehlt eine Freigabe für Port 47800 und 47801. Das Handy erreicht den PC deshalb nicht.")
                        };
                        ui.label(theme::secondary(&p, detail).size(12.5));
                        ui.label(
                            theme::secondary(
                                &p,
                                t("Die Freigabe gilt nur für Geräte im eigenen Netz und im Tailscale-Netz. Windows fragt einmal nach Administratorrechten."),
                            )
                            .size(12.5),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if theme::primary_button(ui, &p, t("Firewall freigeben"), true).clicked() {
                            shared.sync.open_firewall();
                        }
                    });
                });
            });
            ui.add_space(8.0);
        }

        ui.columns(2, |columns| {
            // ── Kopplungscode ──
            theme::card(&p).show(&mut columns[0], |ui| {
                ui.set_width(ui.available_width());
                theme::card_title(ui, t("Kopplungscode"));
                ui.add_space(4.0);
                let grouped = format!("{} {}", &state.code[..3], &state.code[3..]);
                ui.label(RichText::new(grouped).size(40.0).strong().monospace());
                let remaining = state.code_remaining().as_secs();
                ui.label(
                    theme::secondary(
                        &p,
                        td(format!(
                            "Gültig noch {}:{:02} · gilt für ein Gerät",
                            remaining / 60,
                            remaining % 60
                        )),
                    )
                    .size(12.5),
                );
                ui.add_space(6.0);
                if ui.button(t("Neuer Code")).clicked() {
                    shared.sync.new_code();
                }
            });

            // ── Adressen dieses PCs ──
            theme::card(&p).show(&mut columns[1], |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    theme::card_title(ui, t("Dieser PC"));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button(t("Aktualisieren")).clicked() {
                            let handle = shared.sync.clone();
                            std::thread::spawn(move || {
                                handle.refresh_network();
                                handle.check_firewall();
                            });
                        }
                    });
                });
                ui.add_space(4.0);
                let unknown = t("nicht gefunden").to_owned();
                let rows = [
                    (t("Name"), state.name.clone()),
                    (
                        t("Status"),
                        if state.running {
                            t("bereit").to_owned()
                        } else {
                            t("nicht gestartet").to_owned()
                        },
                    ),
                    (
                        t("IP im WLAN"),
                        state.lan_ip.map_or(unknown.clone(), |ip| ip.to_string()),
                    ),
                    (
                        t("Tailscale-IP"),
                        state
                            .tailscale_ip
                            .map_or(t("Tailscale nicht aktiv").to_owned(), |ip| ip.to_string()),
                    ),
                    (t("Port"), sync::HTTP_PORT.to_string()),
                    (
                        t("Firewall"),
                        match state.firewall {
                            Firewall::Open => t("freigegeben").to_owned(),
                            Firewall::Missing => t("nicht freigegeben").to_owned(),
                            Firewall::Blocked => t("gesperrt").to_owned(),
                            Firewall::Working => t("wird geprüft …").to_owned(),
                            Firewall::Unknown => t("unbekannt").to_owned(),
                        },
                    ),
                    (
                        t("MAC-Adresse"),
                        state.mac.clone().unwrap_or(unknown.clone()),
                    ),
                    (t("Broadcast"), state.broadcast.clone().unwrap_or(unknown)),
                ];
                egui::Grid::new("sync-addresses")
                    .num_columns(2)
                    .spacing(egui::vec2(16.0, 4.0))
                    .show(ui, |ui| {
                        for (label, value) in rows {
                            ui.label(theme::secondary(&p, label).size(12.5));
                            ui.add(
                                egui::Label::new(RichText::new(value).size(13.0)).selectable(true),
                            );
                            ui.end_row();
                        }
                    });
            });
        });
        ui.add_space(10.0);

        // ── Gekoppelte Geräte ──
        theme::card(&p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            theme::card_title(ui, t("Gekoppelte Geräte"));
            ui.add_space(4.0);
            if state.devices.is_empty() {
                ui.label(
                    theme::secondary(
                        &p,
                        t("Noch kein Handy gekoppelt. Öffne die App, wähle diesen PC und gib den Code ein."),
                    )
                    .size(12.5),
                );
            }
            let mut remove: Option<String> = None;
            for device in &state.devices {
                ui.separator();
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new(device.name.as_str()).strong());
                        let online = now_ms().saturating_sub(device.last_seen) < 30_000;
                        let status = if online {
                            td(format!("verbunden über {}", t(device.via())))
                        } else {
                            td(format!("zuletzt {}", format_ago(device.last_seen)))
                        };
                        ui.label(
                            theme::secondary(
                                &p,
                                format!("{status} · {}", device.last_ip),
                            )
                            .size(12.5),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if self.confirm_remove.as_deref() == Some(device.id.as_str()) {
                            if theme::primary_button(ui, &p, t("Wirklich entfernen"), true).clicked() {
                                remove = Some(device.id.clone());
                            }
                            if ui.button(t("Abbrechen")).clicked() {
                                self.confirm_remove = None;
                            }
                        } else if ui.button(t("Entfernen")).clicked() {
                            self.confirm_remove = Some(device.id.clone());
                        }
                    });
                });
            }
            if let Some(id) = remove {
                shared.sync.remove_device(&id);
                self.confirm_remove = None;
            }
        });

        ui.add_space(8.0);
        ui.label(
            theme::secondary(
                &p,
                t("Im WLAN wird unverschlüsselt übertragen, über Tailscale verschlüsselt."),
            )
            .size(12.0),
        );
    }
}

/// „vor 5 Min.“ usw.
fn format_ago(time_ms: u64) -> String {
    if time_ms == 0 {
        return t("nie").to_owned();
    }
    let seconds = now_ms().saturating_sub(time_ms) / 1000;
    let (amount, de, en) = match seconds {
        0..=59 => (seconds, "s", "s"),
        60..=3599 => (seconds / 60, "Min.", "min"),
        3600..=86_399 => (seconds / 3600, "Std.", "h"),
        _ => (seconds / 86_400, "Tagen", "days"),
    };
    if crate::i18n::is_english() {
        format!("{amount} {en} ago")
    } else {
        format!("vor {amount} {de}")
    }
}
