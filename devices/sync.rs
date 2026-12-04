//! Synchronisierung mit der Handy-App „Toolless Mobile“.
//!
//! Toolless öffnet einen kleinen HTTP-Server (Port [`HTTP_PORT`]) und hört auf Suchanfragen im
//! WLAN (UDP-Port [`DISCOVERY_PORT`]). Ein Handy koppelt sich einmal mit dem sechsstelligen Code,
//! der im Tab „Geräte“ steht, und bekommt dafür einen Schlüssel. Danach darf es Notizen und
//! Snippets lesen und ändern und Spotify steuern – im selben WLAN direkt, von unterwegs über die
//! Tailscale-Adresse des PCs.
//!
//! Hinweis: Im Heimnetz läuft die Verbindung über unverschlüsseltes HTTP. Über Tailscale ist sie
//! durch den WireGuard-Tunnel verschlüsselt.

use std::{
    collections::HashMap,
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket},
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Condvar, Mutex, MutexGuard,
    },
    thread,
    time::{Duration, Instant},
};

use eframe::egui;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    crypto,
    db::Db,
    services::{
        clipboard::{self, ClipItem},
        notes::{now_ms, Note, NoteStore},
        spotify::{Command as SpotifyCommand, SpotifyHandle},
    },
};

/// Port der HTTP-Schnittstelle.
pub const HTTP_PORT: u16 = 47800;
/// Port, auf dem Toolless Suchanfragen aus dem WLAN beantwortet.
pub const DISCOVERY_PORT: u16 = 47801;
/// Inhalt einer Suchanfrage der Handy-App.
const DISCOVERY_REQUEST: &[u8] = b"TOOLLESS_DISCOVER";
/// So lange gilt ein Kopplungscode.
const CODE_LIFETIME: Duration = Duration::from_secs(10 * 60);
/// Nach so vielen falschen Codes wird ein neuer erzeugt.
const MAX_FAILED_ATTEMPTS: u32 = 5;
/// Größte erlaubte Anfrage (Notizen mit viel Text).
const MAX_REQUEST: usize = 4 * 1024 * 1024;
const PROTOCOL_VERSION: u32 = 1;

/// Ein gekoppeltes Handy.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairedDevice {
    pub id: String,
    pub name: String,
    token: String,
    /// Millisekunden seit 1970.
    pub paired_at: u64,
    pub last_seen: u64,
    /// Adresse der letzten Anfrage.
    pub last_ip: String,
}

impl PairedDevice {
    /// „Tailscale“ oder „WLAN“, je nach Adresse der letzten Anfrage.
    pub fn via(&self) -> &'static str {
        match self.last_ip.parse::<Ipv4Addr>() {
            Ok(ip) if is_tailscale(ip) => "Tailscale",
            Ok(_) => "WLAN",
            Err(_) => "–",
        }
    }
}

/// Ob die Windows-Firewall Verbindungen vom Handy durchlässt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Firewall {
    /// Noch nicht geprüft oder Prüfung nicht möglich.
    #[default]
    Unknown,
    /// Prüfung oder Freigabe läuft gerade.
    Working,
    /// Die Toolless-Regeln sind vorhanden, keine Sperre.
    Open,
    /// Es fehlt eine Freigabe – Windows verwirft Anfragen vom Handy.
    Missing,
    /// Windows hat Toolless ausdrücklich gesperrt (z. B. nach „Abbrechen“ in der Firewall-Abfrage).
    Blocked,
}

/// Zustand, den der Tab „Geräte“ anzeigt.
#[derive(Debug, Clone, Default)]
pub struct SyncState {
    /// Fehler beim Start (z. B. Port belegt).
    pub error: Option<String>,
    pub running: bool,
    pub code: String,
    code_created: Option<Instant>,
    failed_attempts: u32,
    pub devices: Vec<PairedDevice>,
    pub lan_ip: Option<Ipv4Addr>,
    pub tailscale_ip: Option<Ipv4Addr>,
    /// MAC-Adresse der Netzwerkkarte im Heimnetz (für Wake on LAN am Handy).
    pub mac: Option<String>,
    pub broadcast: Option<String>,
    pub name: String,
    pub firewall: Firewall,
}

impl SyncState {
    /// Restlaufzeit des Kopplungscodes.
    pub fn code_remaining(&self) -> Duration {
        self.code_created
            .map(|created| CODE_LIFETIME.saturating_sub(created.elapsed()))
            .unwrap_or_default()
    }
}

struct Inner {
    state: Mutex<SyncState>,
    /// Eingeschaltet in den Einstellungen; aus = alle Anfragen werden abgewiesen.
    enabled: std::sync::atomic::AtomicBool,
    /// Server und Suche laufen (werden erst beim ersten Einschalten gestartet).
    started: std::sync::atomic::AtomicBool,
    /// Energiezustand für die Handy-App: „running“ oder „sleeping“ (kurz vor dem Ruhezustand).
    power: Mutex<&'static str>,
    /// Weckt wartende Anfragen, sobald sich [`Inner::power`] ändert.
    power_changed: Condvar,
    /// Zählt Änderungen an Notizen und Snippets durch ein Handy; die Ansichten laden dann neu.
    generation: AtomicU64,
    devices_path: PathBuf,
}

/// Griff der GUI auf den Sync-Server.
#[derive(Clone)]
pub struct SyncHandle {
    inner: Arc<Inner>,
}

fn lock(inner: &Inner) -> MutexGuard<'_, SyncState> {
    inner
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Was der Server zum Arbeiten braucht.
struct Context {
    handle: SyncHandle,
    db: Arc<Db>,
    notes: NoteStore,
    spotify: SpotifyHandle,
    repaint: egui::Context,
}

impl SyncHandle {
    /// Startet Server und Suche im Hintergrund. Fehler landen in [`SyncState::error`].
    pub fn start(
        db: Arc<Db>,
        notes: NoteStore,
        spotify: SpotifyHandle,
        data_dir: PathBuf,
        repaint: egui::Context,
    ) -> Self {
        let devices_path = data_dir.join("devices.dat");
        let devices = crypto::read_file(&devices_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Vec<PairedDevice>>(&bytes).ok())
            .unwrap_or_default();
        let state = SyncState {
            devices,
            name: computer_name(),
            ..SyncState::default()
        };
        let handle = SyncHandle {
            inner: Arc::new(Inner {
                state: Mutex::new(state),
                generation: AtomicU64::new(0),
                enabled: std::sync::atomic::AtomicBool::new(true),
                started: std::sync::atomic::AtomicBool::new(true),
                power: Mutex::new("running"),
                power_changed: Condvar::new(),
                devices_path,
            }),
        };
        handle.new_code();
        // Ruhezustand melden: Windows ruft uns kurz vor dem Einschlafen und nach dem Aufwachen auf.
        power_events::register(handle.clone());

        let context = Arc::new(Context {
            handle: handle.clone(),
            db,
            notes,
            spotify,
            repaint,
        });

        // Firewall prüfen (PowerShell, im Hintergrund).
        {
            let handle = handle.clone();
            let _ = thread::Builder::new()
                .name("sync-firewall".into())
                .spawn(move || handle.check_firewall());
        }

        // Adressen und MAC ermitteln (PowerShell dauert etwas, daher im Hintergrund).
        {
            let handle = handle.clone();
            let _ = thread::Builder::new()
                .name("sync-network".into())
                .spawn(move || loop {
                    handle.refresh_network();
                    thread::sleep(Duration::from_secs(60));
                });
        }

        match TcpListener::bind(("0.0.0.0", HTTP_PORT)) {
            Ok(listener) => {
                lock(&handle.inner).running = true;
                let context = Arc::clone(&context);
                let _ = thread::Builder::new()
                    .name("sync-http".into())
                    .spawn(move || serve(listener, context));
            }
            Err(err) => {
                lock(&handle.inner).error =
                    Some(format!("Port {HTTP_PORT} ist belegt oder gesperrt: {err}"));
            }
        }
        if let Ok(socket) = UdpSocket::bind(("0.0.0.0", DISCOVERY_PORT)) {
            let context = Arc::clone(&context);
            let _ = thread::Builder::new()
                .name("sync-discovery".into())
                .spawn(move || answer_discovery(socket, context));
        }
        handle
    }

    /// Griff ohne laufenden Server – solange die Alpha-Funktion ausgeschaltet ist.
    pub fn inactive() -> Self {
        SyncHandle {
            inner: Arc::new(Inner {
                state: Mutex::new(SyncState::default()),
                enabled: std::sync::atomic::AtomicBool::new(false),
                started: std::sync::atomic::AtomicBool::new(false),
                generation: AtomicU64::new(0),
                power: Mutex::new("running"),
                power_changed: Condvar::new(),
                devices_path: PathBuf::new(),
            }),
        }
    }

    /// Läuft der Server schon?
    pub fn started(&self) -> bool {
        self.inner.started.load(Ordering::Relaxed)
    }

    /// Ein- oder ausschalten. Aus: Anfragen und Suche werden abgewiesen (der Port bleibt bis
    /// zum nächsten Start von Toolless belegt).
    pub fn set_enabled(&self, enabled: bool) {
        self.inner.enabled.store(enabled, Ordering::Relaxed);
    }

    fn enabled(&self) -> bool {
        self.inner.enabled.load(Ordering::Relaxed)
    }

    pub fn state(&self) -> SyncState {
        lock(&self.inner).clone()
    }

    /// Ändert sich, sobald ein Handy Notizen oder Snippets geändert hat.
    pub fn generation(&self) -> u64 {
        self.inner.generation.load(Ordering::Relaxed)
    }

    fn bump(&self) {
        self.inner.generation.fetch_add(1, Ordering::Relaxed);
    }

    /// Erzeugt einen neuen Kopplungscode.
    pub fn new_code(&self) {
        let mut bytes = [0u8; 4];
        fill_random(&mut bytes);
        let number = u32::from_le_bytes(bytes) % 1_000_000;
        let mut state = lock(&self.inner);
        state.code = format!("{number:06}");
        state.code_created = Some(Instant::now());
        state.failed_attempts = 0;
    }

    /// Entfernt ein gekoppeltes Gerät; sein Schlüssel gilt sofort nicht mehr.
    pub fn remove_device(&self, id: &str) {
        let mut state = lock(&self.inner);
        state.devices.retain(|device| device.id != id);
        save_devices(&self.inner.devices_path, &state.devices);
    }

    /// Liest LAN- und Tailscale-Adresse sowie die MAC-Adresse neu.
    pub fn refresh_network(&self) {
        let lan = local_ip_towards("192.168.0.1:9").filter(|ip| !is_tailscale(*ip));
        let lan = lan.or_else(|| local_ip_towards("10.0.0.1:9").filter(|ip| !is_tailscale(*ip)));
        let tailscale = local_ip_towards("100.100.100.100:53").filter(|ip| is_tailscale(*ip));
        // PowerShell nur, wenn sich die Adresse geändert hat oder die MAC noch fehlt.
        let known = {
            let state = lock(&self.inner);
            state.lan_ip == lan && state.mac.is_some()
        };
        let (mac, broadcast) = if known {
            (None, None)
        } else {
            lan.map(adapter_details).unwrap_or((None, None))
        };
        let mut state = lock(&self.inner);
        state.lan_ip = lan;
        state.tailscale_ip = tailscale;
        if mac.is_some() {
            state.mac = mac;
        }
        if broadcast.is_some() {
            state.broadcast = broadcast;
        }
    }

    fn power(&self) -> &'static str {
        *self
            .inner
            .power
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn set_power(&self, power: &'static str) {
        *self
            .inner
            .power
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = power;
        self.inner.power_changed.notify_all();
    }

    /// Wartet höchstens `timeout`, bis sich der Energiezustand von `current` ändert.
    fn wait_power_change(&self, current: &str, timeout: Duration) -> &'static str {
        let guard = self
            .inner
            .power
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (guard, _) = self
            .inner
            .power_changed
            .wait_timeout_while(guard, timeout, |power| *power == current)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard
    }

    /// Liest, ob die Firewall-Regeln vorhanden sind. Braucht keine Administratorrechte.
    pub fn check_firewall(&self) {
        lock(&self.inner).firewall = Firewall::Working;
        let status = firewall::check();
        lock(&self.inner).firewall = status;
    }

    /// Legt die Firewall-Regeln an (Windows fragt nach Administratorrechten) und prüft danach neu.
    /// Läuft im Hintergrund, das Fenster bleibt bedienbar.
    pub fn open_firewall(&self) {
        let handle = self.clone();
        lock(&self.inner).firewall = Firewall::Working;
        let _ = thread::Builder::new()
            .name("sync-firewall".into())
            .spawn(move || {
                firewall::open();
                handle.check_firewall();
            });
    }

    /// Prüft den Schlüssel einer Anfrage und vermerkt die Adresse des Geräts.
    fn authorize(&self, token: &str, peer: IpAddr) -> Option<String> {
        if token.is_empty() {
            return None;
        }
        let mut state = lock(&self.inner);
        let device = state
            .devices
            .iter_mut()
            .find(|device| constant_time_eq(device.token.as_bytes(), token.as_bytes()))?;
        device.last_seen = now_ms();
        device.last_ip = peer.to_string();
        Some(device.id.clone())
    }

    /// Koppelt ein Gerät, wenn der Code stimmt.
    fn pair(&self, code: &str, name: &str, peer: IpAddr) -> Result<PairedDevice, &'static str> {
        let mut state = lock(&self.inner);
        let expired = state.code_remaining().is_zero();
        if expired || !constant_time_eq(state.code.as_bytes(), code.trim().as_bytes()) {
            state.failed_attempts += 1;
            let rotate = state.failed_attempts >= MAX_FAILED_ATTEMPTS || expired;
            drop(state);
            if rotate {
                self.new_code();
            }
            return Err(if expired {
                "Der Code ist abgelaufen. In Toolless steht ein neuer."
            } else {
                "Der Code stimmt nicht."
            });
        }
        let mut token = [0u8; 32];
        fill_random(&mut token);
        let mut id = [0u8; 8];
        fill_random(&mut id);
        let device = PairedDevice {
            id: hex(&id),
            name: name.trim().chars().take(60).collect::<String>(),
            token: hex(&token),
            paired_at: now_ms(),
            last_seen: now_ms(),
            last_ip: peer.to_string(),
        };
        state.devices.push(device.clone());
        save_devices(&self.inner.devices_path, &state.devices);
        drop(state);
        // Ein Code gilt nur einmal.
        self.new_code();
        Ok(device)
    }

    /// Angaben über diesen PC, die das Handy für Verbindung und Wake on LAN braucht.
    fn info(&self) -> Value {
        let state = lock(&self.inner);
        json!({
            "service": "toolless",
            "protocol": PROTOCOL_VERSION,
            "version": env!("CARGO_PKG_VERSION"),
            "name": state.name,
            "port": HTTP_PORT,
            "lanIp": state.lan_ip.map(|ip| ip.to_string()),
            "tailscaleIp": state.tailscale_ip.map(|ip| ip.to_string()),
                        "mac": state.mac,
            "broadcast": state.broadcast,
            "power": self.power(),
        })
    }
}

fn save_devices(path: &std::path::Path, devices: &[PairedDevice]) {
    if let Ok(json) = serde_json::to_vec(devices) {
        let _ = crypto::write_file(path, &json);
    }
}

// ───────── Suche im WLAN ─────────

fn answer_discovery(socket: UdpSocket, context: Arc<Context>) {
    let mut buffer = [0u8; 256];
    loop {
        let Ok((length, peer)) = socket.recv_from(&mut buffer) else {
            thread::sleep(Duration::from_millis(200));
            continue;
        };
        if !context.handle.enabled() || !buffer[..length].starts_with(DISCOVERY_REQUEST) {
            continue;
        }
        if let Ok(reply) = serde_json::to_vec(&context.handle.info()) {
            let _ = socket.send_to(&reply, peer);
        }
    }
}

// ───────── HTTP ─────────

/// Eine gelesene HTTP-Anfrage.
#[derive(Debug, PartialEq)]
struct Request {
    method: String,
    path: String,
    /// Kopfzeilen mit kleingeschriebenem Namen.
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl Request {
    fn bearer(&self) -> &str {
        self.headers
            .get("authorization")
            .and_then(|value| value.strip_prefix("Bearer "))
            .map(str::trim)
            .unwrap_or("")
    }

    fn json(&self) -> Option<Value> {
        serde_json::from_slice(&self.body).ok()
    }
}

/// Ergebnis des Einlesens: fertig, braucht mehr Daten oder ist ungültig.
#[derive(Debug, PartialEq)]
enum Parsed {
    Done(Request),
    Incomplete,
    Invalid,
}

/// Wertet die bisher empfangenen Bytes aus.
fn parse_request(data: &[u8]) -> Parsed {
    let Some(head_end) = data.windows(4).position(|window| window == b"\r\n\r\n") else {
        return if data.len() > 64 * 1024 {
            Parsed::Invalid
        } else {
            Parsed::Incomplete
        };
    };
    let Ok(head) = std::str::from_utf8(&data[..head_end]) else {
        return Parsed::Invalid;
    };
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or("").split_whitespace();
    let (Some(method), Some(target)) = (first.next(), first.next()) else {
        return Parsed::Invalid;
    };
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }
    let length = match headers.get("content-length") {
        Some(value) => match value.parse::<usize>() {
            Ok(length) if length <= MAX_REQUEST => length,
            _ => return Parsed::Invalid,
        },
        None => 0,
    };
    let body_start = head_end + 4;
    if data.len() < body_start + length {
        return Parsed::Incomplete;
    }
    let path = target.split('?').next().unwrap_or("/").to_owned();
    Parsed::Done(Request {
        method: method.to_ascii_uppercase(),
        path,
        headers,
        body: data[body_start..body_start + length].to_vec(),
    })
}

fn serve(listener: TcpListener, context: Arc<Context>) {
    for stream in listener.incoming().flatten() {
        let context = Arc::clone(&context);
        let _ = thread::Builder::new()
            .name("sync-client".into())
            .spawn(move || handle_connection(stream, &context));
    }
}

fn handle_connection(mut stream: TcpStream, context: &Context) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let peer = stream
        .peer_addr()
        .map(|addr| addr.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    let mut data = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    let request = loop {
        match parse_request(&data) {
            Parsed::Done(request) => break request,
            Parsed::Invalid => return respond(&mut stream, 400, &json!({"error": "bad request"})),
            Parsed::Incomplete => {}
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(read) => data.extend_from_slice(&chunk[..read]),
        }
        if data.len() > MAX_REQUEST + 64 * 1024 {
            return respond(&mut stream, 413, &json!({"error": "too large"}));
        }
    };
    let (status, body) = route(&request, peer, context);
    match body {
        Body::Json(value) => respond(&mut stream, status, &value),
        Body::Png(bytes) => respond_raw(&mut stream, status, "image/png", &bytes),
    }
}

enum Body {
    Json(Value),
    Png(Vec<u8>),
}

fn ok(value: Value) -> (u16, Body) {
    (200, Body::Json(value))
}

fn error(status: u16, message: &str) -> (u16, Body) {
    (status, Body::Json(json!({ "error": message })))
}

fn route(request: &Request, peer: IpAddr, context: &Context) -> (u16, Body) {
    let parts: Vec<&str> = request
        .path
        .trim_matches('/')
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    let method = request.method.as_str();
    let handle = &context.handle;
    if !handle.enabled() {
        return error(
            503,
            "Die Handy-Synchronisierung ist in Toolless ausgeschaltet.",
        );
    }

    // Ohne Schlüssel erlaubt: Angaben zum PC und das Koppeln.
    match (method, parts.as_slice()) {
        ("GET", ["api", "info"]) => return ok(handle.info()),
        ("POST", ["api", "pair"]) => {
            let Some(body) = request.json() else {
                return error(400, "JSON erwartet");
            };
            let code = body["code"].as_str().unwrap_or("");
            let name = body["deviceName"].as_str().unwrap_or("Handy");
            context.repaint.request_repaint();
            return match handle.pair(code, name, peer) {
                Ok(device) => {
                    let mut info = handle.info();
                    info["token"] = json!(device.token);
                    info["deviceId"] = json!(device.id);
                    ok(info)
                }
                Err(message) => error(403, message),
            };
        }
        _ => {}
    }

    if handle.authorize(request.bearer(), peer).is_none() {
        return error(401, "Nicht gekoppelt");
    }
    context.repaint.request_repaint();

    match (method, parts.as_slice()) {
        ("GET", ["api", "ping"]) => ok(json!({ "ok": true, "power": handle.power() })),
        // Lange Anfrage: antwortet, sobald der PC einschläft (oder nach 25 s).
        ("GET", ["api", "power", "wait", current]) => {
            let power = handle.wait_power_change(current, Duration::from_secs(25));
            ok(json!({ "power": power }))
        }
        // Bild aus einer Notiz (als PNG, höchstens 1600 Pixel breit).
        ("GET", ["api", "notes", "image", name]) => {
            if name.contains(['/', '\\']) || name.contains("..") {
                return error(400, "Ungültiger Name");
            }
            let Ok(image) = context.notes.load_image(name) else {
                return error(404, "Bild nicht gefunden");
            };
            let image = image::DynamicImage::ImageRgba8(image);
            let image = if image.width() > 1600 || image.height() > 1600 {
                image.thumbnail(1600, 1600)
            } else {
                image
            };
            let rgba = image.to_rgba8();
            match encode_png(rgba.as_raw(), rgba.width() as usize, rgba.height() as usize) {
                Some(png) => (200, Body::Png(png)),
                None => error(500, "Bild nicht lesbar"),
            }
        }

        // ── Notizen ──
        ("GET", ["api", "notes"]) => match context.notes.list() {
            Ok(notes) => ok(Value::Array(notes.iter().map(note_json).collect())),
            Err(err) => error(500, &err.to_string()),
        },
        ("POST", ["api", "notes"]) => {
            let Some(body) = request.json() else {
                return error(400, "JSON erwartet");
            };
            match context.notes.create(
                body["category"].as_str().unwrap_or(""),
                body["title"].as_str().unwrap_or(""),
                body["body"].as_str().unwrap_or(""),
            ) {
                Ok(note) => {
                    handle.bump();
                    ok(note_json(&note))
                }
                Err(err) => error(500, &err.to_string()),
            }
        }
        ("PUT", ["api", "notes", id]) => {
            let Some(body) = request.json() else {
                return error(400, "JSON erwartet");
            };
            let Ok(notes) = context.notes.list() else {
                return error(500, "Notizen nicht lesbar");
            };
            let Some(mut note) = notes.into_iter().find(|note| note.id == *id) else {
                return error(404, "Notiz nicht gefunden");
            };
            // Wurde die Notiz am PC geändert, seit das Handy sie geladen hat?
            if let Some(base) = body["baseUpdatedAt"].as_u64() {
                if note.updated_at > base {
                    return (409, Body::Json(note_json(&note)));
                }
            }
            if let Some(title) = body["title"].as_str() {
                note.title = title.to_owned();
            }
            if let Some(category) = body["category"].as_str() {
                note.category = category.trim().to_owned();
            }
            if let Some(text) = body["body"].as_str() {
                note.body = text.to_owned();
            }
            note.updated_at = now_ms();
            match context.notes.save(&note) {
                Ok(()) => {
                    handle.bump();
                    ok(note_json(&note))
                }
                Err(err) => error(500, &err.to_string()),
            }
        }
        ("DELETE", ["api", "notes", id]) => match context.notes.delete(id) {
            Ok(()) => {
                handle.bump();
                ok(json!({ "ok": true }))
            }
            Err(err) => error(500, &err.to_string()),
        },

        // ── Snippets (Zwischenablage) ──
        ("GET", ["api", "snippets"]) => match clipboard::list(&context.db) {
            Ok(items) => ok(Value::Array(items.iter().map(snippet_json).collect())),
            Err(err) => error(500, &err.to_string()),
        },
        ("POST", ["api", "snippets"]) => {
            let Some(body) = request.json() else {
                return error(400, "JSON erwartet");
            };
            match clipboard::save(
                &context.db,
                body["title"].as_str().unwrap_or(""),
                body["category"].as_str().unwrap_or(""),
                body["content"].as_str().unwrap_or(""),
            ) {
                Ok(item) => {
                    handle.bump();
                    ok(snippet_json(&item))
                }
                Err(err) => error(400, &err.to_string()),
            }
        }
        ("PUT", ["api", "snippets", id]) => {
            let (Some(body), Ok(id)) = (request.json(), id.parse::<i64>()) else {
                return error(400, "Ungültige Anfrage");
            };
            let Ok(items) = clipboard::list(&context.db) else {
                return error(500, "Snippets nicht lesbar");
            };
            let Some(mut item) = items.into_iter().find(|item| item.id == id) else {
                return error(404, "Snippet nicht gefunden");
            };
            if let Some(title) = body["title"].as_str() {
                item.title = title.to_owned();
            }
            if let Some(category) = body["category"].as_str() {
                item.category = category.to_owned();
            }
            if item.image.is_none() {
                if let Some(content) = body["content"].as_str() {
                    item.content = content.to_owned();
                }
            }
            match clipboard::update(&context.db, &item) {
                Ok(item) => {
                    handle.bump();
                    ok(snippet_json(&item))
                }
                Err(err) => error(400, &err.to_string()),
            }
        }
        ("DELETE", ["api", "snippets", id]) => {
            let Ok(id) = id.parse::<i64>() else {
                return error(400, "Ungültige ID");
            };
            match clipboard::delete(&context.db, id) {
                Ok(()) => {
                    handle.bump();
                    ok(json!({ "ok": true }))
                }
                Err(err) => error(500, &err.to_string()),
            }
        }
        // Text vom Handy in die Zwischenablage des PCs legen.
        ("POST", ["api", "clipboard"]) => {
            let Some(body) = request.json() else {
                return error(400, "JSON erwartet");
            };
            match clipboard::write_system(body["text"].as_str().unwrap_or("")) {
                Ok(()) => ok(json!({ "ok": true })),
                Err(err) => error(500, &err.to_string()),
            }
        }

        // ── Spotify ──
        ("GET", ["api", "spotify"]) => {
            context.spotify.keep_polling_remote();
            let snapshot = context.spotify.snapshot();
            let progress_extra = snapshot
                .captured_at
                .zip(snapshot.playback.as_ref())
                .filter(|(_, playback)| playback.is_playing)
                .map(|(captured, _)| captured.elapsed().as_millis() as i64)
                .unwrap_or(0);
            ok(match snapshot.playback {
                Some(playback) => json!({
                    "active": true,
                    "playing": playback.is_playing,
                    "title": playback.title,
                    "artist": playback.artist,
                    "album": playback.album,
                    "progressMs": (playback.progress_ms + progress_extra).min(playback.duration_ms.max(0)),
                    "durationMs": playback.duration_ms,
                    "source": playback.source,
                    "isSpotify": playback.is_spotify,
                    "volume": snapshot.volume,
                    "coverId": snapshot.artwork.as_ref().map(|art| art.id),
                }),
                None => json!({ "active": false }),
            })
        }
        ("GET", ["api", "spotify", "cover"]) => {
            let Some(artwork) = context.spotify.snapshot().artwork else {
                return error(404, "Kein Cover");
            };
            match encode_png(&artwork.rgba, artwork.width, artwork.height) {
                Some(png) => (200, Body::Png(png)),
                None => error(500, "Cover nicht lesbar"),
            }
        }
        ("POST", ["api", "spotify"]) => {
            let Some(body) = request.json() else {
                return error(400, "JSON erwartet");
            };
            let command = match body["action"].as_str().unwrap_or("") {
                "toggle" => SpotifyCommand::Toggle,
                "next" => SpotifyCommand::Next,
                "previous" => SpotifyCommand::Previous,
                "volume" => SpotifyCommand::Volume(body["value"].as_f64().unwrap_or(0.5) as f32),
                "seek" => SpotifyCommand::Seek(body["value"].as_i64().unwrap_or(0)),
                _ => return error(400, "Unbekannte Aktion"),
            };
            context.spotify.keep_polling_remote();
            context.spotify.send(command);
            ok(json!({ "ok": true }))
        }

        _ => error(404, "Unbekannter Pfad"),
    }
}

fn note_json(note: &Note) -> Value {
    json!({
        "id": note.id,
        "title": note.title,
        "category": note.category,
        "body": note.body,
        "updatedAt": note.updated_at,
    })
}

fn snippet_json(item: &ClipItem) -> Value {
    json!({
        "id": item.id,
        "title": item.title,
        "category": item.category,
        "content": item.content,
        "isImage": item.image.is_some(),
    })
}

fn encode_png(rgba: &[u8], width: usize, height: usize) -> Option<Vec<u8>> {
    let image = image::RgbaImage::from_raw(width as u32, height as u32, rgba.to_vec())?;
    let mut png = Vec::new();
    image::DynamicImage::ImageRgba8(image)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some(png)
}

fn respond(stream: &mut TcpStream, status: u16, value: &Value) {
    let body = serde_json::to_vec(value).unwrap_or_default();
    respond_raw(stream, status, "application/json; charset=utf-8", &body);
}

fn respond_raw(stream: &mut TcpStream, status: u16, content_type: &str, body: &[u8]) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        413 => "Payload Too Large",
        503 => "Service Unavailable",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

// ───────── Netzwerk ─────────

/// 100.64.0.0/10 – der Adressbereich von Tailscale.
fn is_tailscale(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 100 && (64..128).contains(&b)
}

/// Eigene Adresse auf dem Weg zu `target` (es wird nichts gesendet).
fn local_ip_towards(target: &str) -> Option<Ipv4Addr> {
    let target: SocketAddr = target.parse().ok()?;
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect(target).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() && !ip.is_loopback() => Some(ip),
        _ => None,
    }
}

/// MAC-Adresse und Broadcast der Netzwerkkarte mit dieser Adresse.
#[cfg(windows)]
fn adapter_details(ip: Ipv4Addr) -> (Option<String>, Option<String>) {
    use std::os::windows::process::CommandExt;
    let script = format!(
        "$a = Get-NetIPAddress -IPAddress '{ip}' -ErrorAction SilentlyContinue | Select-Object -First 1; \
         if ($a) {{ $n = Get-NetAdapter -InterfaceIndex $a.InterfaceIndex; Write-Output \"$($n.MacAddress);$($a.PrefixLength)\" }}"
    );
    let output = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(0x0800_0000)
        .output();
    let Ok(output) = output else {
        return (None, None);
    };
    let text = String::from_utf8_lossy(&output.stdout);
    parse_adapter_line(text.trim(), ip)
}

#[cfg(not(windows))]
fn adapter_details(_ip: Ipv4Addr) -> (Option<String>, Option<String>) {
    (None, None)
}

/// Wertet `AA-BB-CC-DD-EE-FF;24` aus.
fn parse_adapter_line(line: &str, ip: Ipv4Addr) -> (Option<String>, Option<String>) {
    let Some((mac, prefix)) = line.split_once(';') else {
        return (None, None);
    };
    let mac = crate::services::wol::parse_mac(mac).map(|bytes| {
        bytes
            .iter()
            .map(|byte| format!("{byte:02X}"))
            .collect::<Vec<_>>()
            .join(":")
    });
    let broadcast = prefix
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|prefix| *prefix <= 32)
        .map(|prefix| {
            let host_bits = if prefix == 32 { 0 } else { u32::MAX >> prefix };
            Ipv4Addr::from(u32::from(ip) | host_bits).to_string()
        });
    (mac, broadcast)
}

fn computer_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "PC".to_owned())
}

// ───────── Ruhezustand ─────────

/// Meldungen von Windows über Ruhezustand und Aufwachen (ohne eigenes Fenster).
#[cfg(windows)]
mod power_events {
    use std::{ffi::c_void, sync::OnceLock, time::Duration};

    use super::SyncHandle;

    type Callback = unsafe extern "system" fn(*mut c_void, u32, *mut c_void) -> u32;

    #[repr(C)]
    struct SubscribeParameters {
        callback: Callback,
        context: *mut c_void,
    }

    #[link(name = "powrprof")]
    extern "system" {
        fn PowerRegisterSuspendResumeNotification(
            flags: u32,
            recipient: *mut c_void,
            registration: *mut *mut c_void,
        ) -> u32;
    }

    const DEVICE_NOTIFY_CALLBACK: u32 = 2;
    const PBT_APMSUSPEND: u32 = 0x4;
    const PBT_APMRESUMESUSPEND: u32 = 0x7;
    const PBT_APMRESUMEAUTOMATIC: u32 = 0x12;

    static HANDLE: OnceLock<SyncHandle> = OnceLock::new();

    unsafe extern "system" fn on_power(
        _context: *mut c_void,
        kind: u32,
        _setting: *mut c_void,
    ) -> u32 {
        if let Some(handle) = HANDLE.get() {
            match kind {
                PBT_APMSUSPEND => {
                    handle.set_power("sleeping");
                    // Etwas Zeit, damit die Antwort an das Handy noch rausgeht.
                    std::thread::sleep(Duration::from_millis(800));
                }
                PBT_APMRESUMESUSPEND | PBT_APMRESUMEAUTOMATIC => handle.set_power("running"),
                _ => {}
            }
        }
        0
    }

    pub fn register(handle: SyncHandle) {
        if HANDLE.set(handle).is_err() {
            return;
        }
        // Die Parameter müssen bis zum Programmende gültig bleiben.
        let parameters = Box::leak(Box::new(SubscribeParameters {
            callback: on_power,
            context: std::ptr::null_mut(),
        }));
        let mut registration = std::ptr::null_mut();
        // SAFETY: `parameters` lebt für immer, `registration` ist ein gültiger Ausgabezeiger.
        unsafe {
            PowerRegisterSuspendResumeNotification(
                DEVICE_NOTIFY_CALLBACK,
                (parameters as *mut SubscribeParameters).cast(),
                &mut registration,
            );
        }
    }
}

#[cfg(not(windows))]
mod power_events {
    pub fn register(_handle: super::SyncHandle) {}
}

// ───────── Windows-Firewall ─────────

mod firewall {
    use super::{Firewall, DISCOVERY_PORT, HTTP_PORT};

    /// Name der Regeln in der Windows-Firewall.
    const RULE: &str = "Toolless Sync";

    /// Erlaubt sind nur Geräte im eigenen Netz und im Tailscale-Netz.
    const REMOTE: &str = "'LocalSubnet','100.64.0.0/10'";

    #[cfg(windows)]
    fn powershell(script: &str) -> Option<String> {
        use std::os::windows::process::CommandExt;
        let output = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                script,
            ])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(0x0800_0000)
            .output()
            .ok()?;
        Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    /// Sperrregeln, die Windows für toolless.exe angelegt hat (egal ob Debug- oder Release-Build).
    const BLOCK_RULES: &str = "Get-NetFirewallApplicationFilter | Where-Object { $_.Program -like '*\\toolless.exe' } | Get-NetFirewallRule | Where-Object { $_.Direction -eq 'Inbound' -and $_.Action -eq 'Block' -and $_.Enabled -eq 'True' }";

    #[cfg(windows)]
    pub fn check() -> Firewall {
        let script = format!(
            "$ErrorActionPreference = 'SilentlyContinue'; \
             $b = {BLOCK_RULES}; \
             $r = @(Get-NetFirewallRule -DisplayName '{RULE}' | Where-Object {{ $_.Enabled -eq 'True' }}); \
             if ($b) {{ 'blocked' }} elseif ($r.Count -ge 2) {{ 'open' }} else {{ 'missing' }}"
        );
        match powershell(&script).as_deref() {
            Some("open") => Firewall::Open,
            Some("blocked") => Firewall::Blocked,
            Some("missing") => Firewall::Missing,
            _ => Firewall::Unknown,
        }
    }

    /// Schreibt ein Skript in den Temp-Ordner und startet es mit Administratorrechten.
    #[cfg(windows)]
    pub fn open() {
        let script = format!(
            "$ErrorActionPreference = 'SilentlyContinue'\r\n\
             {BLOCK_RULES} | Remove-NetFirewallRule\r\n\
             Remove-NetFirewallRule -DisplayName '{RULE}'\r\n\
             New-NetFirewallRule -DisplayName '{RULE}' -Group 'Toolless' -Direction Inbound -Action Allow -Protocol TCP -LocalPort {HTTP_PORT} -RemoteAddress {REMOTE} -Profile Any | Out-Null\r\n\
             New-NetFirewallRule -DisplayName '{RULE}' -Group 'Toolless' -Direction Inbound -Action Allow -Protocol UDP -LocalPort {DISCOVERY_PORT} -RemoteAddress {REMOTE} -Profile Any | Out-Null\r\n"
        );
        let path = std::env::temp_dir().join("toolless-firewall.ps1");
        if std::fs::write(&path, script).is_err() {
            return;
        }
        // Start-Process -Verb RunAs zeigt die Windows-Abfrage für Administratorrechte.
        let launcher = format!(
            "Start-Process powershell -Verb RunAs -Wait -WindowStyle Hidden -ArgumentList '-NoProfile -ExecutionPolicy Bypass -File \"{}\"'",
            path.display()
        );
        let _ = powershell(&launcher);
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(not(windows))]
    pub fn check() -> Firewall {
        Firewall::Open
    }

    #[cfg(not(windows))]
    pub fn open() {}
}

// ───────── Hilfsfunktionen ─────────

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Zufallsbytes vom Betriebssystem.
#[cfg(windows)]
fn fill_random(buffer: &mut [u8]) {
    #[link(name = "bcrypt")]
    extern "system" {
        fn BCryptGenRandom(
            algorithm: *mut std::ffi::c_void,
            buffer: *mut u8,
            length: u32,
            flags: u32,
        ) -> i32;
    }
    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 2;
    // SAFETY: Der Puffer ist gültig und `length` entspricht seiner Größe.
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status != 0 {
        fallback_random(buffer);
    }
}

#[cfg(not(windows))]
fn fill_random(buffer: &mut [u8]) {
    let ok = std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(buffer))
        .is_ok();
    if !ok {
        fallback_random(buffer);
    }
}

/// Notlösung, falls das System keine Zufallszahlen liefert.
fn fallback_random(buffer: &mut [u8]) {
    use std::hash::{BuildHasher, Hasher};
    for (index, chunk) in buffer.chunks_mut(8).enumerate() {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
        );
        hasher.write_usize(index);
        let bytes = hasher.finish().to_le_bytes();
        chunk.copy_from_slice(&bytes[..chunk.len()]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_request_with_body() {
        let raw = b"POST /api/pair?x=1 HTTP/1.1\r\nHost: a\r\nContent-Length: 4\r\nAuthorization: Bearer abc\r\n\r\n{\"a\"";
        let Parsed::Done(request) = parse_request(raw) else {
            panic!("not parsed");
        };
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, "/api/pair");
        assert_eq!(request.body, b"{\"a\"");
        assert_eq!(request.bearer(), "abc");
    }

    #[test]
    fn waits_for_missing_body() {
        let raw = b"POST / HTTP/1.1\r\nContent-Length: 10\r\n\r\nabc";
        assert_eq!(parse_request(raw), Parsed::Incomplete);
        assert_eq!(parse_request(b"GET / HTTP/1.1\r\n"), Parsed::Incomplete);
    }

    #[test]
    fn rejects_huge_body() {
        let raw = b"POST / HTTP/1.1\r\nContent-Length: 999999999\r\n\r\n";
        assert_eq!(parse_request(raw), Parsed::Invalid);
    }

    #[test]
    fn detects_tailscale_range() {
        assert!(is_tailscale(Ipv4Addr::new(100, 101, 5, 7)));
        assert!(!is_tailscale(Ipv4Addr::new(100, 128, 0, 1)));
        assert!(!is_tailscale(Ipv4Addr::new(192, 168, 1, 2)));
    }

    #[test]
    fn parses_adapter_output() {
        let (mac, broadcast) =
            parse_adapter_line("AA-BB-CC-DD-EE-01;24", Ipv4Addr::new(192, 168, 1, 23));
        assert_eq!(mac.as_deref(), Some("AA:BB:CC:DD:EE:01"));
        assert_eq!(broadcast.as_deref(), Some("192.168.1.255"));
        assert_eq!(parse_adapter_line("", Ipv4Addr::LOCALHOST), (None, None));
    }

    #[test]
    fn compares_tokens() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
    }
}
