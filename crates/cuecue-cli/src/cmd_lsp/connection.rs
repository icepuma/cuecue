//! One binary WebSocket per active repository. Only the editor command
//! queues an archive. Reconnection never resends a previous request.
use super::{profile::Profile, snapshot, wire};
use std::io;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::Duration;
use tungstenite::{
    Message, WebSocket, client::IntoClientRequest, protocol::WebSocketConfig,
    stream::MaybeTlsStream,
};

pub(super) enum Event {
    Dirty,
    Sent(u64, std::collections::BTreeSet<String>),
    Failed(u64, String),
    Reply(wire::Message),
}

pub(super) struct Job {
    pub id: u64,
    pub root: std::path::PathBuf,
    pub overlays: std::collections::BTreeMap<std::path::PathBuf, String>,
}

impl Job {
    fn encode(&self) -> io::Result<(Vec<u8>, std::collections::BTreeSet<String>)> {
        let mut files = snapshot::build(&self.root, &self.overlays)?;
        let data = wire::encode(&self.id.to_string(), &mut files)
            .ok_or_else(|| io::Error::other("validation request too large"))?;
        Ok((data, files.open))
    }
}

type Socket = WebSocket<MaybeTlsStream<TcpStream>>;

fn dial(profile: &Profile) -> Option<Socket> {
    let url = &profile.url;
    let base = if let Some(rest) = url.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = url.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        url.clone()
    };
    let mut request = format!("{base}/ws/lsp").into_client_request().ok()?;
    if !profile.token.is_empty() {
        let mut token =
            tungstenite::http::HeaderValue::from_str(&format!("Bearer {}", profile.token)).ok()?;
        token.set_sensitive(true);
        request.headers_mut().insert("authorization", token);
    }
    let uri = request.uri();
    let host = uri.host()?.trim_matches(['[', ']']);
    let port = uri
        .port_u16()
        .unwrap_or(if uri.scheme_str() == Some("wss") {
            443
        } else {
            80
        });
    let timeout = Duration::from_secs(10);
    let stream = (host, port)
        .to_socket_addrs()
        .ok()?
        .find_map(|addr| TcpStream::connect_timeout(&addr, timeout).ok())?;
    stream.set_read_timeout(Some(timeout)).ok()?;
    stream.set_write_timeout(Some(timeout)).ok()?;
    let limit = Some(16 * 1024 * 1024);
    let config = WebSocketConfig::default()
        .max_message_size(limit)
        .max_frame_size(limit);
    let (ws, _) = tungstenite::client_tls_with_config(request, stream, Some(config), None).ok()?;
    let tcp = match ws.get_ref() {
        MaybeTlsStream::Plain(s) => s,
        MaybeTlsStream::Rustls(s) => &s.sock,
        _ => return None,
    };
    tcp.set_read_timeout(Some(Duration::from_millis(100)))
        .ok()?;
    Some(ws)
}

fn serve(socket: &mut Socket, jobs: &Receiver<Job>, notify: &impl Fn(Event) -> bool) -> bool {
    if !notify(Event::Dirty) {
        return false;
    }
    loop {
        match jobs.try_recv() {
            Ok(job) => {
                let (data, open) = match job.encode() {
                    Ok(data) => data,
                    Err(err) => {
                        if !notify(Event::Failed(job.id, err.to_string())) {
                            return false;
                        }
                        continue;
                    }
                };
                if socket.send(Message::binary(data)).is_err() {
                    if !notify(Event::Failed(job.id, "connection lost".into())) {
                        return false;
                    }
                    return true;
                }
                if !notify(Event::Sent(job.id, open)) {
                    return false;
                }
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                let _ = socket.close(None);
                return false;
            }
            Err(mpsc::TryRecvError::Empty) => (),
        }
        match socket.read() {
            Ok(Message::Binary(data)) => {
                let Some(msg) = wire::decode(&data) else {
                    return true;
                };
                if !notify(Event::Reply(msg)) {
                    return false;
                }
            }
            Ok(Message::Ping(_) | Message::Pong(_)) => (),
            Err(tungstenite::Error::Io(e))
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            _ => return true,
        }
    }
}

pub(super) fn start(
    profile: Profile,
    notify: impl Fn(Event) -> bool + Send + 'static,
) -> io::Result<SyncSender<Job>> {
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("cue-validator".into())
        .spawn(move || {
            let min = Duration::from_millis(250);
            let mut retry = min;
            loop {
                if let Some(mut socket) = dial(&profile) {
                    if !serve(&mut socket, &rx, &notify) {
                        break;
                    }
                    retry = min;
                }
                // Discard requests made while offline. The next connection
                // restores the code lens, so a user can request fresh results.
                match rx.recv_timeout(retry) {
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Ok(job) => {
                        if !notify(Event::Failed(job.id, "validator offline".into())) {
                            break;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => (),
                }
                retry = (retry * 2).min(Duration::from_secs(15));
            }
        })?;
    Ok(tx)
}
