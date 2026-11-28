//! Optional local Pear Desktop bridge. URLSession pushes updates; no polling,
//! reconnect timers, or runtime dependencies. The worker sleeps when suspended.
use super::{http::{Client, Method}, secret};
use crate::{commands::MediaCmd, events::{AppEvent, EventSink}, state::MediaSession};
use block2::RcBlock;
use objc2::rc::Retained;
use objc2_foundation::{NSError, NSURL, NSString, NSURLSessionWebSocketMessage, NSURLSessionWebSocketTask};
use poni_core::timeline::Timeline;
use serde::Deserialize;
use std::{sync::mpsc::{self, Sender}, time::Duration};

pub const APP_ID: &str = "oyenza.pear";
#[derive(Clone, Debug)]
pub struct Status {
    pub connected: bool,
    pub message: &'static str,
}
impl Default for Status {
    fn default() -> Self { Self { connected: false, message: "Not connected" } }
}
pub enum Event {
    Status(Status),
    Media(Option<MediaSession>),
}
enum Msg {
    Watch(bool, u16),
    Connect(u16),
    Disconnect,
    Command(MediaCmd),
    Packet(u64, Option<String>),
    Stop,
}
pub struct PearService { tx: Sender<Msg>, watch: (bool, u16) }
impl PearService {
    pub fn start(sink: EventSink) -> Self { Self::with_token_path(sink, token_path()) }
    fn with_token_path(sink: EventSink, token_path: std::path::PathBuf) -> Self {
        let (tx, rx) = mpsc::channel();
        let sender = tx.clone();
        std::thread::spawn(move || {
            let Ok(client) = Client::private("Oyenza Studio") else { return };
            let mut w = Worker { client, sink, tx: sender, socket: None, generation: 0, port: 26538, token: None, media: None, active: false, token_path, last_status: None };
            while let Ok(msg) = rx.recv() {
                match msg {
                    Msg::Watch(active, port) => {
                        w.close();
                        w.active = active;
                        w.port = port;
                        if active {
                            w.token = load_token(port, &w.token_path);
                            if w.token.is_some() { w.open(); }
                            else { w.status(false, "Click Connect to approve access in Pear"); }
                        } else { w.status(false, "Connection paused"); }
                    }
                    Msg::Connect(port) => {
                        w.close(); w.active = true; w.port = port;
                        w.status(false, "Approve Oyenza Studio in Pear Desktop…");
                        w.token = load_token(port, &w.token_path);
                        if w.token.is_none() {
                            // A one-off request allows time to answer Pear's approval dialog.
                            match w.client.send(Method::Post, &format!("http://127.0.0.1:{port}/auth/oyenza-studio"), &[], None, Duration::from_secs(60)) {
                                Ok(r) if r.status == 200 => {
                                    w.token = serde_json::from_str::<serde_json::Value>(&r.body).ok().and_then(|v| v["accessToken"].as_str().map(str::to_owned));
                                    if let Some(token) = &w.token {
                                        let saved = serde_json::json!({"port": port, "token": token}).to_string();
                                        if secret::save(&w.token_path, &saved).is_err() { w.token = None; w.status(false, "Could not save Pear access token"); continue; }
                                    }
                                }
                                Ok(r) if r.status == 403 => { w.status(false, "Access denied in Pear. Click Connect to retry"); continue; }
                                _ => { w.status(false, "Open Pear and enable its API Server on this port"); continue; }
                            }
                        }
                        if w.token.is_some() { w.open(); }
                        else { w.status(false, "Pear returned an invalid access token"); }
                    }
                    Msg::Disconnect => { w.close(); w.active = false; w.token = None; let _ = secret::delete(&w.token_path); w.status(false, "Disconnected"); }
                    Msg::Command(c) if w.active && w.socket.is_some() => w.command(c),
                    Msg::Packet(generation, packet) if generation == w.generation && w.active => {
                        if let Some(packet) = packet {
                            if let Ok(update) = serde_json::from_str::<Update>(&packet) {
                                w.update(update);
                                w.receive();
                            } else { w.close(); w.status(false, "Unexpected Pear response. Reconnect to retry"); }
                        } else {
                            w.close();
                            w.status(false, "Pear disconnected. Reconnect; if access was revoked, disconnect first");
                        }
                    }
                    Msg::Stop => { w.close(); break; }
                    _ => {}
                }
            }
        });
        Self { tx, watch: (false, 0) }
    }
    pub fn watch(&mut self, active: bool, port: u16) {
        if self.watch != (active, port) { self.watch = (active, port); let _ = self.tx.send(Msg::Watch(active, port)); }
    }
    pub fn connect(&mut self, port: u16) {
        self.watch = (true, port);
        let _ = self.tx.send(Msg::Connect(port));
    }
    pub fn disconnect(&mut self) { self.watch.0 = false; let _ = self.tx.send(Msg::Disconnect); }
    pub fn command(&self, c: MediaCmd) { let _ = self.tx.send(Msg::Command(c)); }
}
impl Drop for PearService { fn drop(&mut self) { let _ = self.tx.send(Msg::Stop); } }
fn token_path() -> std::path::PathBuf { crate::paths::cache_dir().join("pear-token.bin") }
fn load_token(port: u16, path: &std::path::Path) -> Option<String> {
    let data: serde_json::Value = serde_json::from_str(&secret::load(path)?).ok()?;
    (data["port"].as_u64()? == u64::from(port)).then(|| data["token"].as_str().map(str::to_owned)).flatten()
}
struct Worker {
    client: Client, sink: EventSink, tx: Sender<Msg>,
    socket: Option<Retained<NSURLSessionWebSocketTask>>, generation: u64,
    port: u16, token: Option<String>, media: Option<MediaSession>, active: bool, token_path: std::path::PathBuf, last_status: Option<(bool, &'static str)>,
}
impl Worker {
    fn status(&mut self, connected: bool, message: &'static str) {
        if self.last_status != Some((connected, message)) {
            self.last_status = Some((connected, message));
            self.sink.send(AppEvent::Pear(Event::Status(Status { connected, message })));
        }
    }
    fn close(&mut self) {
        self.generation += 1;
        if let Some(s) = self.socket.take() { s.cancel(); }
        self.media = None;
    }
    fn open(&mut self) {
        let Some(token) = self.token.as_ref() else { return };
        // JWT is URL-safe; refuse unexpected characters before putting it in a URL.
        if !token.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) { self.status(false, "Invalid Pear token. Disconnect and connect again"); return; }
        let url = NSURL::URLWithString(&NSString::from_str(&format!("ws://127.0.0.1:{}/api/v1/ws?token={token}", self.port))).unwrap();
        let socket = self.client.websocket(&url);
        socket.setMaximumMessageSize(1024 * 1024);
        socket.resume();
        self.socket = Some(socket);
        self.receive();
    }
    fn receive(&self) {
        let Some(socket) = &self.socket else { return };
        let tx = self.tx.clone(); let generation = self.generation;
        let cb = RcBlock::new(move |message: *mut NSURLSessionWebSocketMessage, error: *mut NSError| {
            let packet = if error.is_null() { unsafe { message.as_ref() }.and_then(|m| m.string()).map(|s| s.to_string()) } else { None };
            let _ = tx.send(Msg::Packet(generation, packet));
        });
        unsafe { socket.receiveMessageWithCompletionHandler(&cb); }
    }
    fn command(&mut self, c: MediaCmd) {
        let (path, body) = match c {
            MediaCmd::PlayPause => ("toggle-play", None), MediaCmd::Next => ("next", None), MediaCmd::Prev => ("previous", None),
            MediaCmd::Seek(t) if t.is_finite() && t >= 0.0 => ("seek-to", Some(serde_json::json!({"seconds": t}).to_string())),
            _ => return,
        };
        let auth = format!("Bearer {}", self.token.as_deref().unwrap_or(""));
        match self.client.send(Method::Post, &format!("http://127.0.0.1:{}/api/v1/{path}", self.port), &[("Authorization", &auth)], body.as_deref(), Duration::from_secs(3)) {
            Ok(r) if (200..300).contains(&r.status) => {}
            _ => { self.close(); self.status(false, "Pear command failed. Reconnect to retry"); }
        }
    }
    /// Pear's initial WebSocket state can precede its song-info callback,
    /// even though the HTTP endpoint already knows the current (paused) song.
    fn current_song(&self) -> Result<Option<Song>, ()> {
        let auth = format!("Bearer {}", self.token.as_deref().ok_or(())?);
        for endpoint in ["song", "song-info"] {
            let r = self.client.send(Method::Get, &format!("http://127.0.0.1:{}/api/v1/{endpoint}", self.port),
                &[("Authorization", &auth)], None, Duration::from_secs(3)).map_err(|_| ())?;
            match r.status {
                200 => return serde_json::from_str::<Song>(&r.body).map(|s| Some(s).filter(|s| !s.title.trim().is_empty())).map_err(|_| ()),
                204 => return Ok(None),
                404 if endpoint == "song" => continue, // Older Pear versions used song-info.
                _ => return Err(()),
            }
        }
        Err(())
    }
    fn update(&mut self, mut u: Update) {
        u.song = u.song.filter(|s| !s.title.trim().is_empty());
        let metadata_event = u.kind == "PLAYER_INFO" || u.kind == "VIDEO_CHANGED" || u.song.is_some();
        // Seed each connection from the current song: the WebSocket's cached
        // PLAYER_INFO can be empty or stale. Position ticks never trigger HTTP.
        if u.kind == "PLAYER_INFO" || (u.song.is_none() && (metadata_event || (self.media.is_none() && u.kind == "PLAYER_STATE_CHANGED"))) {
            if let Ok(song) = self.current_song() {
                u.song = song;
                u.is_playing = None;
                u.position = None;
            }
        }
        if metadata_event || u.song.is_some() {
            let previous = self.media.take();
            self.media = u.song.filter(|s| !s.title.is_empty()).map(|s| {
                let album = s.album.unwrap_or_default();
                let key = MediaSession::make_track_key(&s.title, &s.artist, &album);
                let art = previous.as_ref().filter(|m| m.track_key == key).and_then(|m| m.art.clone()).or_else(|| {
                    let url = s.image_src.as_deref().filter(|s| s.starts_with("https://"))?;
                    let (status, bytes) = self.client.get_bytes(url, Duration::from_secs(3), 2 * 1024 * 1024, |_| {}).ok()?;
                    (status == 200).then(|| super::thumbs::decode(&bytes, 240)).flatten()
                });
                let art_color = art.as_ref().map(|a| a.accent_color());
                MediaSession {
                    app_id: APP_ID.into(), app_name: "Pear Desktop".into(),
                    track_key: key,
                    title: s.title, artist: s.artist, album, art, art_color,
                    timeline: Timeline { duration_s: finite(s.song_duration), position_s: finite(s.elapsed_seconds), sampled_at: crate::clock::mono(), playing: !s.is_paused, rate: 1.0 },
                    can_prev: true, can_next: true, can_play_pause: true, can_seek: true,
                }
            });
        }
        if let Some(m) = &mut self.media {
            let now = crate::clock::mono();
            m.timeline.position_s = u.position.map(finite).unwrap_or_else(|| m.timeline.position_at(now));
            m.timeline.sampled_at = now;
            if let Some(playing) = u.is_playing { m.timeline.playing = playing; }
        }
        self.status(true, if self.media.is_some() { "Connected to Pear Desktop" } else { "Connected. Start or resume a song in Pear" });
        self.sink.send(AppEvent::Pear(Event::Media(self.media.clone())));
    }
}
fn finite(n: f64) -> f64 { if n.is_finite() { n.max(0.0) } else { 0.0 } }
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Song {
    title: String, #[serde(default)] artist: String, album: Option<String>, image_src: Option<String>,
    #[serde(default)] song_duration: f64, #[serde(default)] elapsed_seconds: f64, #[serde(default)] is_paused: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Update { #[serde(rename = "type")] kind: String, song: Option<Song>, position: Option<f64>, is_playing: Option<bool> }

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::{BufRead, BufReader}, process::{Child, Command, Stdio}, sync::mpsc::Receiver, time::Instant};

    struct Mock { child: Child, log: Receiver<serde_json::Value>, port: u16, dir: std::path::PathBuf }
    impl Mock {
        fn start(deny: bool) -> Self { Self::with_mode(if deny { "deny" } else { "normal" }) }
        fn with_mode(mode: &str) -> Self {
            let mut cmd = Command::new("python3");
            cmd.arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/pear_mock.py"));
            cmd.arg(mode);
            let mut child = cmd.stdout(Stdio::piped()).spawn().unwrap();
            let out = child.stdout.take().unwrap();
            let (tx, log) = mpsc::channel::<serde_json::Value>();
            std::thread::spawn(move || {
                for line in BufReader::new(out).lines().map_while(Result::ok) {
                    if let Ok(v) = serde_json::from_str(&line) { if tx.send(v).is_err() { break; } }
                }
            });
            let ready = log.recv_timeout(Duration::from_secs(5)).unwrap();
            let port = ready["port"].as_u64().unwrap() as u16;
            let dir = std::env::temp_dir().join(format!("oyenza-pear-test-{}-{port}", std::process::id()));
            Self { child, log, port, dir }
        }
        fn logged(&self, kind: &str) -> serde_json::Value {
            let end = Instant::now() + Duration::from_secs(5);
            loop {
                let v = self.log.recv_timeout(end.saturating_duration_since(Instant::now())).unwrap();
                if v["kind"] == kind { return v; }
            }
        }
    }
    impl Drop for Mock {
        fn drop(&mut self) { let _ = self.child.kill(); let _ = self.child.wait(); let _ = std::fs::remove_dir_all(&self.dir); }
    }
    fn event(rx: &Receiver<AppEvent>, accept: impl Fn(&Event) -> bool) -> Event {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            if let AppEvent::Pear(e) = rx.recv_timeout(end.saturating_duration_since(Instant::now())).unwrap() {
                if accept(&e) { return e; }
            }
        }
    }
    #[test]
    fn approval_push_controls_suspend_resume_and_forget() {
        let mock = Mock::start(false);
        let path = mock.dir.join("token.bin");
        let (tx, rx) = mpsc::channel();
        let mut service = PearService::with_token_path(EventSink::new(tx), path.clone());
        // Starting the service alone asks for nothing.
        assert!(mock.log.recv_timeout(Duration::from_millis(100)).is_err());
        service.connect(mock.port);
        mock.logged("auth");
        let Event::Media(Some(m)) = event(&rx, |e| matches!(e, Event::Media(Some(_)))) else { panic!() };
        assert_eq!((m.title.as_str(), m.artist.as_str(), m.album.as_str()), ("First song", "Test artist", "Test album"));
        assert!(m.timeline.playing);
        assert_eq!(m.timeline.duration_s, 180.0);
        assert!(load_token(mock.port, &path).is_some());
        assert!(load_token(mock.port.wrapping_add(1), &path).is_none());
        service.command(MediaCmd::Seek(42.0));
        let c = mock.logged("command");
        assert_eq!(c["path"], "/api/v1/seek-to");
        assert_eq!(c["body"]["seconds"], 42.0);
        event(&rx, |e| matches!(e, Event::Media(Some(m)) if m.timeline.position_s == 42.0));
        service.command(MediaCmd::PlayPause);
        event(&rx, |e| matches!(e, Event::Media(Some(m)) if !m.timeline.playing));
        service.command(MediaCmd::Next);
        event(&rx, |e| matches!(e, Event::Media(Some(m)) if m.title == "Next song"));
        service.watch(false, mock.port);
        event(&rx, |e| matches!(e, Event::Status(s) if s.message == "Connection paused"));
        mock.logged("closed");
        // Sleeping state cannot send controls or reconnect.
        service.command(MediaCmd::Next);
        assert!(mock.log.recv_timeout(Duration::from_millis(100)).is_err());
        service.watch(true, mock.port);
        mock.logged("socket");
        event(&rx, |e| matches!(e, Event::Media(Some(_))));
        service.disconnect();
        event(&rx, |e| matches!(e, Event::Status(s) if s.message == "Disconnected"));
        assert!(!path.exists());
        drop(service);
    }
    #[test]
    fn empty_initial_snapshot_loads_the_current_song_without_polling() {
        for mode in ["empty-initial", "empty-paused", "old-endpoint", "stale-initial"] {
            let mock = Mock::with_mode(mode);
            let (tx, rx) = mpsc::channel();
            let mut service = PearService::with_token_path(EventSink::new(tx), mock.dir.join("token.bin"));
            service.connect(mock.port);
            mock.logged("snapshot");
            let Event::Media(Some(m)) = event(&rx, |e| matches!(e, Event::Media(Some(_)))) else { panic!() };
            assert_eq!(m.title, "First song");
            assert!((m.timeline.position_s - 12.0).abs() < 0.01);
            assert_eq!(m.timeline.playing, mode != "empty-paused");
            // The fixture sends several position ticks after the snapshot.
            event(&rx, |e| matches!(e, Event::Media(Some(m)) if m.timeline.position_s == 15.0));
            assert!(mock.log.recv_timeout(Duration::from_millis(100)).is_err());
            service.disconnect();
            event(&rx, |e| matches!(e, Event::Status(s) if s.message == "Disconnected"));
        }
    }

    /// Uses existing approval only; reads metadata without changing playback.
    #[test]
    #[ignore = "requires a running, already-connected Pear Desktop"]
    fn running_pear_metadata_readonly() {
        let path = token_path();
        let stored: serde_json::Value = serde_json::from_str(&secret::load(&path).expect("existing Pear token")).unwrap();
        let port = stored["port"].as_u64().unwrap() as u16;
        let (tx, rx) = mpsc::channel();
        let mut service = PearService::with_token_path(EventSink::new(tx), path);
        service.watch(true, port);
        let Event::Media(Some(m)) = event(&rx, |e| matches!(e, Event::Media(Some(_)))) else { panic!() };
        assert!(!m.title.trim().is_empty());
        assert_eq!(m.app_id, APP_ID);
        drop(service);
    }

    #[test]
    fn rejected_approval_never_saves_a_token_or_opens_a_socket() {
        let mock = Mock::start(true);
        let path = mock.dir.join("token.bin");
        let (tx, rx) = mpsc::channel();
        let mut service = PearService::with_token_path(EventSink::new(tx), path.clone());
        service.connect(mock.port);
        event(&rx, |e| matches!(e, Event::Status(s) if s.message.starts_with("Access denied")));
        mock.logged("auth");
        assert!(!path.exists());
        assert!(mock.log.recv_timeout(Duration::from_millis(100)).is_err());
    }
}
