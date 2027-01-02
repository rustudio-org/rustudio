//! Rustudio-only chat for live Team Create sessions.
//!
//! Messages use an optional self-hosted WebSocket relay. The relay is separate
//! from Roblox's Team Create transport and keeps history only while a room has
//! connected clients.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

const MAX_MESSAGE_CHARS: usize = 512;
const MAX_NAME_CHARS: usize = 64;
const MAX_HISTORY: usize = 100;
const MAX_ROOM_CLIENTS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TeamChatIdentity {
    pub universe: u64,
    pub place: u64,
    pub user_id: u64,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct ChatMessage {
    id: u64,
    user_id: u64,
    name: String,
    text: String,
    timestamp_ms: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ClientFrame {
    Join {
        universe: u64,
        place: u64,
        user_id: u64,
        name: String,
    },
    Send {
        text: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ServerFrame {
    History { messages: Vec<ChatMessage> },
    Message { message: ChatMessage },
    Error { message: String },
}

#[derive(Debug)]
enum ClientEvent {
    Connected,
    Message(ChatMessage),
    Error(String),
    Disconnected,
}

#[cfg(not(target_arch = "wasm32"))]
struct ChatClient {
    commands: std::sync::mpsc::SyncSender<ClientFrame>,
    events: std::sync::mpsc::Receiver<ClientEvent>,
    stopped: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(not(target_arch = "wasm32"))]
impl ChatClient {
    fn connect(
        endpoint: String,
        token: String,
        identity: TeamChatIdentity,
    ) -> Result<Self, String> {
        use std::sync::atomic::AtomicBool;

        validate_endpoint(&endpoint)?;
        if token.trim().is_empty() {
            return Err("Enter the relay access token.".into());
        }
        let (command_tx, command_rx) = std::sync::mpsc::sync_channel(32);
        let (event_tx, event_rx) = std::sync::mpsc::channel();
        let stopped = std::sync::Arc::new(AtomicBool::new(false));
        let worker_stopped = stopped.clone();
        std::thread::Builder::new()
            .name("rustudio-team-chat".into())
            .spawn(move || {
                chat_client_worker(
                    endpoint,
                    token,
                    identity,
                    command_rx,
                    event_tx,
                    worker_stopped,
                );
            })
            .map_err(|_| "Could not start Team Chat connection.".to_string())?;
        Ok(Self {
            commands: command_tx,
            events: event_rx,
            stopped,
        })
    }

    fn send(&self, text: String) -> Result<(), String> {
        validate_message(&text)?;
        self.commands
            .try_send(ClientFrame::Send { text })
            .map_err(|error| match error {
                std::sync::mpsc::TrySendError::Full(_) => {
                    "Team Chat is sending too quickly; try again in a moment.".into()
                }
                std::sync::mpsc::TrySendError::Disconnected(_) => {
                    "Team Chat connection is unavailable.".into()
                }
            })
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for ChatClient {
    fn drop(&mut self) {
        self.stopped
            .store(true, std::sync::atomic::Ordering::Release);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn chat_client_worker(
    endpoint: String,
    token: String,
    identity: TeamChatIdentity,
    commands: std::sync::mpsc::Receiver<ClientFrame>,
    events: std::sync::mpsc::Sender<ClientEvent>,
    stopped: std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    use tungstenite::client::IntoClientRequest;
    use tungstenite::http::header::{HeaderValue, AUTHORIZATION};
    use tungstenite::Message;

    let result = (|| -> Result<(), String> {
        let mut request = endpoint
            .into_client_request()
            .map_err(|error| format!("Invalid relay URL: {error}"))?;
        let authorization = format!("Bearer {token}");
        let header = HeaderValue::from_str(&authorization)
            .map_err(|_| "Relay access token contains invalid characters.".to_string())?;
        request.headers_mut().insert(AUTHORIZATION, header);
        let (mut socket, _) = tungstenite::connect(request)
            .map_err(|error| format!("Could not connect to Team Chat relay: {error}"))?;
        set_client_socket_timeouts(
            &mut socket,
            Duration::from_millis(100),
            Duration::from_secs(2),
        )?;

        send_client_frame(
            &mut socket,
            &ClientFrame::Join {
                universe: identity.universe,
                place: identity.place,
                user_id: identity.user_id,
                name: identity.name,
            },
        )?;
        let _ = events.send(ClientEvent::Connected);

        while !stopped.load(Ordering::Acquire) {
            loop {
                match commands.try_recv() {
                    Ok(frame) => send_client_frame(&mut socket, &frame)?,
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => return Ok(()),
                }
            }

            match socket.read() {
                Ok(Message::Text(text)) => match serde_json::from_str::<ServerFrame>(&text) {
                    Ok(ServerFrame::History { messages }) => {
                        for message in messages {
                            let _ = events.send(ClientEvent::Message(message));
                        }
                    }
                    Ok(ServerFrame::Message { message }) => {
                        let _ = events.send(ClientEvent::Message(message));
                    }
                    Ok(ServerFrame::Error { message }) => {
                        let _ = events.send(ClientEvent::Error(message));
                    }
                    Err(error) => {
                        return Err(format!("Invalid Team Chat relay response: {error}"));
                    }
                },
                Ok(Message::Close(_)) => return Ok(()),
                Ok(Message::Ping(payload)) => {
                    socket
                        .send(Message::Pong(payload))
                        .map_err(|error| format!("Team Chat connection failed: {error}"))?;
                }
                Ok(_) => {}
                Err(tungstenite::Error::Io(error))
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(error) => return Err(format!("Team Chat connection failed: {error}")),
            }
        }
        let _ = socket.close(None);
        Ok(())
    })();

    if let Err(error) = result {
        let _ = events.send(ClientEvent::Error(error));
    }
    let _ = events.send(ClientEvent::Disconnected);
}

#[cfg(not(target_arch = "wasm32"))]
fn send_client_frame(
    socket: &mut tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<std::net::TcpStream>>,
    frame: &ClientFrame,
) -> Result<(), String> {
    let text = serde_json::to_string(frame)
        .map_err(|error| format!("Could not encode Team Chat message: {error}"))?;
    socket
        .send(tungstenite::Message::text(text))
        .map_err(|error| format!("Could not send Team Chat message: {error}"))
}

#[cfg(not(target_arch = "wasm32"))]
fn set_client_socket_timeouts(
    socket: &mut tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<std::net::TcpStream>>,
    read: std::time::Duration,
    write: std::time::Duration,
) -> Result<(), String> {
    use tungstenite::stream::MaybeTlsStream;

    let stream = match socket.get_mut() {
        MaybeTlsStream::Plain(stream) => stream,
        MaybeTlsStream::Rustls(stream) => &mut stream.sock,
        #[allow(unreachable_patterns)]
        _ => return Err("Unsupported Team Chat relay transport.".into()),
    };
    stream
        .set_read_timeout(Some(read))
        .and_then(|()| stream.set_write_timeout(Some(write)))
        .map_err(|error| format!("Could not configure Team Chat connection: {error}"))
}

#[derive(Default)]
pub struct TeamChatState {
    pub open: bool,
    relay_url: String,
    token: String,
    message_input: String,
    messages: VecDeque<ChatMessage>,
    #[cfg(not(target_arch = "wasm32"))]
    client: Option<ChatClient>,
    status: String,
    active_identity: Option<TeamChatIdentity>,
}

impl TeamChatState {
    pub fn new() -> Self {
        Self {
            relay_url: std::env::var("RUSTUDIO_CHAT_URL").unwrap_or_default(),
            token: std::env::var("RUSTUDIO_CHAT_TOKEN").unwrap_or_default(),
            ..Self::default()
        }
    }

    pub(crate) fn ui(&mut self, ctx: &egui::Context, identity: Option<TeamChatIdentity>) {
        if !self.open {
            #[cfg(not(target_arch = "wasm32"))]
            if self.client.take().is_some() {
                self.status = "Disconnected".into();
            }
            return;
        }

        #[cfg(not(target_arch = "wasm32"))]
        self.poll_client();

        if self.active_identity != identity {
            #[cfg(not(target_arch = "wasm32"))]
            {
                self.client = None;
            }
            self.messages.clear();
            self.active_identity = identity.clone();
            self.status.clear();
        }

        let mut open = self.open;
        egui::Window::new("Team Chat")
            .open(&mut open)
            .default_size(egui::vec2(440.0, 420.0))
            .resizable(true)
            .show(ctx, |ui| {
                #[cfg(target_arch = "wasm32")]
                {
                    let _ = identity;
                    ui.label("Team Chat relay connections are not available in the web build.");
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    if let Some(identity) = identity.as_ref() {
                        self.connection_controls(ui, identity);
                        ui.separator();
                        self.message_list(ui);
                        self.composer(ui);
                    } else {
                        ui.label("Join a Team Create session to use Team Chat.");
                    }
                }
            });
        self.open = open;

        #[cfg(not(target_arch = "wasm32"))]
        if self.client.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn connection_controls(&mut self, ui: &mut egui::Ui, identity: &TeamChatIdentity) {
        ui.horizontal(|ui| {
            ui.label("Relay");
            ui.add(
                egui::TextEdit::singleline(&mut self.relay_url).hint_text("wss://chat.example.com"),
            );
        });
        ui.horizontal(|ui| {
            ui.label("Token");
            ui.add(
                egui::TextEdit::singleline(&mut self.token)
                    .password(true)
                    .hint_text("shared relay token"),
            );
            if self.client.is_none() {
                if ui.button("Connect").clicked() {
                    match ChatClient::connect(
                        self.relay_url.trim().to_string(),
                        self.token.clone(),
                        identity.clone(),
                    ) {
                        Ok(client) => {
                            self.client = Some(client);
                            self.messages.clear();
                            self.status = "Connecting…".into();
                        }
                        Err(error) => self.status = error,
                    }
                }
            } else if ui.button("Disconnect").clicked() {
                self.client = None;
                self.status = "Disconnected".into();
            }
        });
        if !self.status.is_empty() {
            ui.label(&self.status);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn poll_client(&mut self) {
        let Some(client) = self.client.as_ref() else {
            return;
        };
        let mut disconnected = false;
        for _ in 0..128 {
            match client.events.try_recv() {
                Ok(ClientEvent::Connected) => self.status = "Connected".into(),
                Ok(ClientEvent::Message(message)) => {
                    if self
                        .messages
                        .back()
                        .is_none_or(|last| last.id != message.id)
                    {
                        self.messages.push_back(message);
                        while self.messages.len() > MAX_HISTORY {
                            self.messages.pop_front();
                        }
                    }
                }
                Ok(ClientEvent::Error(error)) => self.status = error,
                Ok(ClientEvent::Disconnected) => disconnected = true,
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }
        if disconnected {
            self.client = None;
            if self.status == "Connected" || self.status == "Connecting…" {
                self.status = "Disconnected".into();
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn message_list(&self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .max_height((ui.available_height() - 36.0).max(120.0))
            .show(ui, |ui| {
                if self.messages.is_empty() {
                    ui.weak("No messages yet.");
                }
                for message in &self.messages {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(egui::RichText::new(&message.name).strong());
                        ui.label(&message.text);
                    });
                }
            });
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn composer(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let response = ui.add_enabled(
                self.client.is_some(),
                egui::TextEdit::singleline(&mut self.message_input)
                    .desired_width(f32::INFINITY)
                    .hint_text("Write a message…"),
            );
            let pressed_enter =
                response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            let send = ui
                .add_enabled(self.client.is_some(), egui::Button::new("Send"))
                .clicked()
                || pressed_enter;
            if send {
                self.send_message();
            }
        });
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn send_message(&mut self) {
        let text = self.message_input.trim().to_string();
        if text.is_empty() {
            return;
        }
        match self.client.as_ref().map(|client| client.send(text.clone())) {
            Some(Ok(())) => self.message_input.clear(),
            Some(Err(error)) => self.status = error,
            None => self.status = "Connect to a Team Chat relay first.".into(),
        }
    }
}

fn validate_endpoint(endpoint: &str) -> Result<(), String> {
    if endpoint.starts_with("ws://") || endpoint.starts_with("wss://") {
        Ok(())
    } else {
        Err("Relay URL must start with ws:// or wss://.".into())
    }
}

fn validate_message(text: &str) -> Result<(), String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("Message cannot be empty.".into());
    }
    if text.chars().count() > MAX_MESSAGE_CHARS {
        return Err(format!(
            "Messages are limited to {MAX_MESSAGE_CHARS} characters."
        ));
    }
    if text.chars().any(char::is_control) {
        return Err("Messages cannot contain control characters.".into());
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
mod relay {
    use super::*;
    use std::collections::HashMap;
    use std::io;
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc, Mutex};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    use rustudio_core::time::Instant;
    use tungstenite::handshake::server::{ErrorResponse, Request, Response};
    use tungstenite::http::header::AUTHORIZATION;
    use tungstenite::Message;

    const MAX_TOTAL_CLIENTS: usize = 256;
    const PEER_OUTBOX_CAP: usize = 256;
    const OUTBOX_DRAIN_BATCH: usize = 64;

    struct Room {
        clients: Vec<(u64, mpsc::SyncSender<ServerFrame>)>,
        history: VecDeque<ChatMessage>,
    }

    #[derive(Default)]
    struct Relay {
        rooms: Mutex<HashMap<(u64, u64), Room>>,
        next_client: AtomicU64,
        next_message: AtomicU64,
        active_connections: AtomicUsize,
    }

    struct ConnGuard(Arc<Relay>);
    impl Drop for ConnGuard {
        fn drop(&mut self) {
            self.0.active_connections.fetch_sub(1, Ordering::AcqRel);
        }
    }

    struct PeerGuard {
        relay: Arc<Relay>,
        key: (u64, u64),
        client_id: u64,
    }
    impl Drop for PeerGuard {
        fn drop(&mut self) {
            remove_peer(&self.relay, self.key, self.client_id);
        }
    }

    fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
        if a.len() != b.len() {
            return false;
        }
        let mut diff = 0u8;
        for (&x, &y) in a.iter().zip(b.iter()) {
            diff |= x ^ y;
        }
        diff == 0
    }

    struct Peer {
        user_id: u64,
        name: String,
        rate_window: VecDeque<Instant>,
    }

    struct JoinFrame {
        universe: u64,
        place: u64,
        user_id: u64,
        name: String,
    }

    pub fn run(listen: &str, token: &str) -> Result<(), String> {
        if token.trim().is_empty() {
            return Err("Set RUSTUDIO_CHAT_RELAY_TOKEN before starting the relay.".into());
        }
        let listener = TcpListener::bind(listen)
            .map_err(|error| format!("Could not listen on {listen}: {error}"))?;
        println!("Rustudio Team Chat relay listening on {listen}");
        let relay = Arc::new(Relay::default());
        for stream in listener.incoming() {
            match stream {
                Ok(stream) => {
                    let prev = relay.active_connections.fetch_add(1, Ordering::AcqRel);
                    if prev >= MAX_TOTAL_CLIENTS {
                        relay.active_connections.fetch_sub(1, Ordering::AcqRel);
                        log::warn!("Team Chat relay at max connections ({MAX_TOTAL_CLIENTS}); rejecting peer");
                        continue;
                    }
                    let guard = ConnGuard(relay.clone());
                    let relay_c = relay.clone();
                    let token = token.to_string();
                    if let Err(error) = std::thread::Builder::new()
                        .name("rustudio-chat-peer".into())
                        .spawn(move || {
                            let _guard = guard;
                            if let Err(error) = serve_peer(stream, &token, relay_c) {
                                log::debug!("Team Chat peer disconnected: {error}");
                            }
                        })
                    {
                        log::warn!("Could not start relay peer thread: {error}");
                    }
                }
                Err(error) => log::warn!("Team Chat accept failed: {error}"),
            }
        }
        Ok(())
    }

    fn serve_peer(stream: TcpStream, token: &str, relay: Arc<Relay>) -> Result<(), String> {
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .map_err(|error| format!("Could not set relay handshake timeout: {error}"))?;
        stream
            .set_write_timeout(Some(Duration::from_secs(2)))
            .map_err(|error| format!("Could not set relay write timeout: {error}"))?;

        let expected = format!("Bearer {token}");
        let mut config = tungstenite::protocol::WebSocketConfig::default();
        config.max_message_size = Some(4096);
        config.max_frame_size = Some(4096);
        let socket = tungstenite::accept_hdr_with_config(
            stream,
            move |request: &Request, response: Response| {
                let supplied = request
                    .headers()
                    .get(AUTHORIZATION)
                    .and_then(|value| value.to_str().ok());
                if supplied.is_some_and(|s| constant_time_eq(s.as_bytes(), expected.as_bytes())) {
                    Ok(response)
                } else {
                    let error: ErrorResponse = tungstenite::http::Response::builder()
                        .status(401)
                        .body(Some("Invalid relay token".to_string()))
                        .expect("valid unauthorized response");
                    Err(error)
                }
            },
            Some(config),
        )
        .map_err(|error| format!("Team Chat authorization failed: {error}"))?;
        socket
            .get_ref()
            .set_read_timeout(Some(Duration::from_millis(200)))
            .map_err(|error| format!("Could not set relay read timeout: {error}"))?;
        serve_socket(socket, relay)
    }

    fn serve_socket(
        mut socket: tungstenite::WebSocket<TcpStream>,
        relay: Arc<Relay>,
    ) -> Result<(), String> {
        let join = match read_join(&mut socket) {
            Ok(join) => join,
            Err(error) => {
                let _ = send_server_frame(
                    &mut socket,
                    &ServerFrame::Error {
                        message: error.clone(),
                    },
                );
                return Err(error);
            }
        };
        let client_id = relay.next_client.fetch_add(1, Ordering::Relaxed);
        let (out_tx, out_rx) = mpsc::sync_channel(PEER_OUTBOX_CAP);
        let key = (join.universe, join.place);
        let _peer_guard = {
            let mut rooms = relay
                .rooms
                .lock()
                .map_err(|_| "Team Chat relay room lock was poisoned.".to_string())?;
            let room = rooms.entry(key).or_insert_with(|| Room {
                clients: Vec::new(),
                history: VecDeque::new(),
            });
            if room.clients.len() >= MAX_ROOM_CLIENTS {
                drop(rooms);
                let _ = send_server_frame(
                    &mut socket,
                    &ServerFrame::Error {
                        message: "This Team Chat room is full.".into(),
                    },
                );
                return Err("This Team Chat room is full.".into());
            }
            let history = room.history.iter().cloned().collect();
            room.clients.push((client_id, out_tx));
            let guard = PeerGuard { relay: relay.clone(), key, client_id };
            drop(rooms);
            send_server_frame(&mut socket, &ServerFrame::History { messages: history })?;
            guard
        };

        let mut peer = Peer {
            user_id: join.user_id,
            name: join.name,
            rate_window: VecDeque::new(),
        };
        loop {
            for _ in 0..OUTBOX_DRAIN_BATCH {
                match out_rx.try_recv() {
                    Ok(frame) => send_server_frame(&mut socket, &frame)?,
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
                }
            }

            match socket.read() {
                Ok(Message::Text(text)) => {
                    let frame = match serde_json::from_str::<ClientFrame>(&text) {
                        Ok(frame) => frame,
                        Err(error) => {
                            let _ = send_server_frame(
                                &mut socket,
                                &ServerFrame::Error {
                                    message: format!("Invalid chat frame: {error}"),
                                },
                            );
                            continue;
                        }
                    };
                    if let ClientFrame::Send { text } = frame {
                        if let Err(error) = validate_message(&text) {
                            let _ = send_server_frame(
                                &mut socket,
                                &ServerFrame::Error { message: error },
                            );
                            continue;
                        }
                        if !take_rate_slot(&mut peer.rate_window) {
                            let _ = send_server_frame(
                                &mut socket,
                                &ServerFrame::Error {
                                    message: "Too many messages; wait a few seconds.".into(),
                                },
                            );
                            continue;
                        }
                        let message = ChatMessage {
                            id: relay.next_message.fetch_add(1, Ordering::Relaxed),
                            user_id: peer.user_id,
                            name: peer.name.clone(),
                            text: text.trim().to_string(),
                            timestamp_ms: SystemTime::now()
                                .duration_since(UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_millis()
                                .min(u64::MAX as u128)
                                as u64,
                        };
                        broadcast(&relay, key, message)?;
                    }
                }
                Ok(Message::Ping(payload)) => socket
                    .send(Message::Pong(payload))
                    .map_err(|error| format!("Team Chat write failed: {error}"))?,
                Ok(Message::Close(_)) => return Ok(()),
                Ok(_) => {}
                Err(tungstenite::Error::Io(error)) if is_timeout(&error) => {}
                Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                    return Ok(())
                }
                Err(tungstenite::Error::Protocol(
                    tungstenite::error::ProtocolError::ResetWithoutClosingHandshake,
                )) => return Ok(()),
                Err(error) => return Err(format!("Team Chat read failed: {error}")),
            }
        }
    }

    fn read_join(socket: &mut tungstenite::WebSocket<TcpStream>) -> Result<JoinFrame, String> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if Instant::now() >= deadline {
                return Err("Team Chat join timed out.".into());
            }
            match socket.read() {
                Ok(Message::Text(text)) => {
                    let frame: ClientFrame = serde_json::from_str(&text)
                        .map_err(|error| format!("Invalid Team Chat join frame: {error}"))?;
                    let ClientFrame::Join {
                        universe,
                        place,
                        user_id,
                        name,
                    } = frame
                    else {
                        return Err("Team Chat connection must start with a join frame.".into());
                    };
                    if universe == 0 || place == 0 || user_id == 0 {
                        return Err(
                            "Team Chat join requires nonzero universe, place, and user IDs.".into(),
                        );
                    }
                    let name = name.trim();
                    if name.is_empty()
                        || name.chars().count() > MAX_NAME_CHARS
                        || name.chars().any(char::is_control)
                    {
                        return Err("Invalid Team Chat display name.".into());
                    }
                    return Ok(JoinFrame {
                        universe,
                        place,
                        user_id,
                        name: name.to_string(),
                    });
                }
                Ok(Message::Close(_)) => return Err("Team Chat join was cancelled.".into()),
                Ok(_) => {}
                Err(tungstenite::Error::Io(error)) if is_timeout(&error) => {}
                Err(error) => return Err(format!("Could not read Team Chat join: {error}")),
            }
        }
    }

    fn broadcast(relay: &Relay, key: (u64, u64), message: ChatMessage) -> Result<(), String> {
        let mut rooms = relay
            .rooms
            .lock()
            .map_err(|_| "Team Chat relay room lock was poisoned.".to_string())?;
        let Some(room) = rooms.get_mut(&key) else {
            return Err("Team Chat room ended.".into());
        };
        room.history.push_back(message.clone());
        while room.history.len() > MAX_HISTORY {
            room.history.pop_front();
        }
        room.clients.retain(|(_, tx)| {
            tx.try_send(ServerFrame::Message {
                message: message.clone(),
            })
            .is_ok()
        });
        Ok(())
    }

    fn remove_peer(relay: &Relay, key: (u64, u64), client_id: u64) {
        if let Ok(mut rooms) = relay.rooms.lock() {
            if let Some(room) = rooms.get_mut(&key) {
                room.clients.retain(|(id, _)| *id != client_id);
                if room.clients.is_empty() {
                    rooms.remove(&key);
                }
            }
        }
    }

    fn take_rate_slot(window: &mut VecDeque<Instant>) -> bool {
        let now = Instant::now();
        while window
            .front()
            .is_some_and(|time| now.saturating_duration_since(*time) >= Duration::from_secs(10))
        {
            window.pop_front();
        }
        if window.len() >= 5 {
            return false;
        }
        window.push_back(now);
        true
    }

    fn send_server_frame(
        socket: &mut tungstenite::WebSocket<TcpStream>,
        frame: &ServerFrame,
    ) -> Result<(), String> {
        let text = serde_json::to_string(frame)
            .map_err(|error| format!("Could not encode Team Chat response: {error}"))?;
        socket
            .send(Message::text(text))
            .map_err(|error| format!("Team Chat write failed: {error}"))
    }

    fn is_timeout(error: &io::Error) -> bool {
        matches!(
            error.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
        )
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn broadcast_fans_out_and_keeps_only_recent_history_per_room() {
            let relay = Relay::default();
            let room_key = (100, 200);
            let other_key = (100, 201);
            let (sender, receiver) = mpsc::sync_channel(PEER_OUTBOX_CAP);
            let (other_sender, other_receiver) = mpsc::sync_channel(PEER_OUTBOX_CAP);
            {
                let mut rooms = relay.rooms.lock().unwrap();
                rooms.insert(
                    room_key,
                    Room {
                        clients: vec![(1, sender)],
                        history: VecDeque::new(),
                    },
                );
                rooms.insert(
                    other_key,
                    Room {
                        clients: vec![(2, other_sender)],
                        history: VecDeque::new(),
                    },
                );
            }

            for id in 0..=MAX_HISTORY {
                broadcast(
                    &relay,
                    room_key,
                    ChatMessage {
                        id: id as u64,
                        user_id: 7,
                        name: "Builder".into(),
                        text: "hello".into(),
                        timestamp_ms: 0,
                    },
                )
                .unwrap();
            }

            let deliveries = receiver.try_iter().collect::<Vec<_>>();
            assert_eq!(deliveries.len(), MAX_HISTORY + 1);
            assert!(matches!(
                deliveries.last(),
                Some(ServerFrame::Message { message }) if message.id == MAX_HISTORY as u64
            ));
            assert!(other_receiver.try_recv().is_err());
            let rooms = relay.rooms.lock().unwrap();
            let history = &rooms[&room_key].history;
            assert_eq!(history.len(), MAX_HISTORY);
            assert_eq!(history.front().unwrap().id, 1);
        }

        #[test]
        fn websocket_clients_in_the_same_place_exchange_messages() {
            use tungstenite::client::IntoClientRequest;
            use tungstenite::http::header::{HeaderValue, AUTHORIZATION};

            fn connect_client(
                url: &str,
                token: &str,
                universe: u64,
                place: u64,
                user_id: u64,
                name: &str,
            ) -> tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<std::net::TcpStream>>
            {
                let mut request = url.into_client_request().unwrap();
                request.headers_mut().insert(
                    AUTHORIZATION,
                    HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
                );
                let (mut socket, _) = tungstenite::connect(request).unwrap();
                set_client_socket_timeouts(
                    &mut socket,
                    Duration::from_millis(100),
                    Duration::from_secs(2),
                )
                .unwrap();
                send_client_frame(
                    &mut socket,
                    &ClientFrame::Join {
                        universe,
                        place,
                        user_id,
                        name: name.into(),
                    },
                )
                .unwrap();
                socket
            }

            fn read_frame(
                socket: &mut tungstenite::WebSocket<
                    tungstenite::stream::MaybeTlsStream<std::net::TcpStream>,
                >,
            ) -> ServerFrame {
                let deadline = std::time::Instant::now() + Duration::from_secs(3);
                loop {
                    match socket.read() {
                        Ok(Message::Text(text)) => return serde_json::from_str(&text).unwrap(),
                        Err(tungstenite::Error::Io(error)) if is_timeout(&error) => {
                            assert!(
                                std::time::Instant::now() < deadline,
                                "timed out waiting for relay"
                            );
                        }
                        result => panic!("unexpected relay response: {result:?}"),
                    }
                }
            }

            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let relay = Arc::new(Relay::default());
            let server = std::thread::spawn(move || {
                let mut workers = Vec::new();
                for _ in 0..2 {
                    let (stream, _) = listener.accept().unwrap();
                    let relay = relay.clone();
                    workers.push(std::thread::spawn(move || {
                        serve_peer(stream, "test-secret", relay).unwrap();
                    }));
                }
                for worker in workers {
                    worker.join().unwrap();
                }
            });

            let url = format!("ws://{address}");
            let mut first = connect_client(&url, "test-secret", 1, 2, 10, "First");
            assert!(matches!(
                read_frame(&mut first),
                ServerFrame::History { messages } if messages.is_empty()
            ));
            let mut second = connect_client(&url, "test-secret", 1, 2, 20, "Second");
            assert!(matches!(
                read_frame(&mut second),
                ServerFrame::History { messages } if messages.is_empty()
            ));

            send_client_frame(
                &mut first,
                &ClientFrame::Send {
                    text: "hello team".into(),
                },
            )
            .unwrap();
            for socket in [&mut first, &mut second] {
                assert!(matches!(
                    read_frame(socket),
                    ServerFrame::Message { message }
                        if message.name == "First" && message.text == "hello team"
                ));
            }

            first.close(None).unwrap();
            second.close(None).unwrap();
            drop(first);
            drop(second);
            server.join().unwrap();
        }

        #[test]
        fn websocket_rejects_a_bad_relay_token() {
            use tungstenite::client::IntoClientRequest;
            use tungstenite::http::header::{HeaderValue, AUTHORIZATION};

            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let server = std::thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                assert!(serve_peer(stream, "correct-token", Arc::new(Relay::default())).is_err());
            });

            let mut request = format!("ws://{address}").into_client_request().unwrap();
            request.headers_mut().insert(
                AUTHORIZATION,
                HeaderValue::from_static("Bearer incorrect-token"),
            );
            assert!(tungstenite::connect(request).is_err());
            server.join().unwrap();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn run_relay(listen: &str, token: &str) -> Result<(), String> {
    relay::run(listen, token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_validation_rejects_empty_control_and_oversized_input() {
        assert!(validate_message(" hello ").is_ok());
        assert!(validate_message(" \n ").is_err());
        assert!(validate_message("hello\nworld").is_err());
        assert!(validate_message(&"x".repeat(MAX_MESSAGE_CHARS + 1)).is_err());
    }

    #[test]
    fn endpoint_requires_websocket_scheme() {
        assert!(validate_endpoint("ws://127.0.0.1:8765").is_ok());
        assert!(validate_endpoint("wss://chat.example.test").is_ok());
        assert!(validate_endpoint("https://chat.example.test").is_err());
    }
}
