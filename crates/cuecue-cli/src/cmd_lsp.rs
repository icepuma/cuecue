//! Editor sessions over standard I/O or a shared TCP or Unix listener.
mod actions;
mod braces;
mod connection;
mod hover_format;
mod navigation;
mod organize;
mod package;
mod profile;
mod session;
mod settings;
mod snapshot;
mod source;
mod validator;
mod wire;
mod workspace;

use crate::{Fail, Result};
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[derive(clap::Args, Debug)]
pub(crate) struct LspArgs {
    args: Vec<String>,
    #[arg(long, default_value = "")]
    listen: String,
    #[arg(long,value_parser=duration,default_value="0")]
    listen_timeout: Duration,
    #[arg(long, default_value = "")]
    remote: String,
    #[arg(long,default_value="1m",value_parser=duration)]
    remote_listen_timeout: Duration,
    #[arg(long, default_value = "")]
    extconfig: String,
    #[arg(long, default_value = "")]
    extprofile: String,
}

fn duration(s: &str) -> Result<Duration, String> {
    cuecue_stdlib::time::parse_duration(s)
        .map(|n| Duration::from_nanos(n.max(0).cast_unsigned()))
        .map_err(|e| e.to_string())
}

pub(crate) fn legacy_args(args: &mut [String]) {
    use clap::Args as _;
    let command = LspArgs::augment_args(clap::Command::new("lsp"));
    for arg in args.iter_mut().take_while(|a| *a != "--") {
        let name = arg.split('=').next().unwrap_or_default();
        let flag = name.trim_start_matches('-').replace('.', "-");
        if name.starts_with('-') && command.get_arguments().any(|a| a.get_long() == Some(&flag)) {
            arg.replace_range(..name.len(), &format!("--{flag}"));
        }
    }
}

fn address(s: &str) -> (&str, &str) {
    if s == "auto" {
        ("auto", "")
    } else {
        s.split_once(';').unwrap_or(("tcp", s))
    }
}

pub(crate) fn run(args: &LspArgs) -> Result<()> {
    let (cmd, rest) = match args.args.as_slice() {
        [first, rest @ ..] if first == "serve" => ("cue lsp serve", rest),
        other => ("cue lsp", other),
    };
    if let Some(arg) = rest.first() {
        return Err(Fail::new(format!("unknown command {arg:?} for {cmd:?}")));
    }
    let profile = if args.remote.is_empty() {
        profile::load(&args.extconfig, &args.extprofile)?
    } else {
        None
    };
    let result = if args.listen.is_empty() {
        connect(
            io::stdin(),
            io::stdout(),
            &args.remote,
            args.remote_listen_timeout,
            profile,
        )
    } else {
        let (network, addr) = address(&args.listen);
        eprintln!("cuelsp daemon: listening on {network} network, address {addr}...");
        let result = listen(network, addr, args, profile.as_ref());
        eprintln!("cuelsp daemon: exiting");
        result
    };
    result.map_err(|e| Fail::new(crate::os_err(&e)))
}

fn listen(
    network: &str,
    addr: &str,
    args: &LspArgs,
    profile: Option<&profile::Profile>,
) -> io::Result<()> {
    match network {
        "tcp" => {
            let socket = TcpListener::bind(addr)?;
            tcp(&socket, args, profile)
        }
        #[cfg(unix)]
        "unix" => {
            use std::os::unix::fs::MetadataExt;
            let socket = UnixListener::bind(addr)?;
            let bound = std::fs::symlink_metadata(addr)?;
            socket.set_nonblocking(true)?;
            let result = sessions(args, profile, || {
                let (s, _) = socket.accept()?;
                s.set_nonblocking(false)?;
                Ok((s.try_clone()?, s))
            });
            if std::fs::symlink_metadata(addr)
                .is_ok_and(|current| current.dev() == bound.dev() && current.ino() == bound.ino())
            {
                std::fs::remove_file(addr)?;
            }
            result
        }
        _ => Err(io::Error::other(format!("unknown network {network}"))),
    }
}

fn tcp(socket: &TcpListener, args: &LspArgs, profile: Option<&profile::Profile>) -> io::Result<()> {
    socket.set_nonblocking(true)?;
    sessions(args, profile, || {
        let (s, _) = socket.accept()?;
        s.set_nonblocking(false)?;
        Ok((s.try_clone()?, s))
    })
}

// Only the final disconnect starts a new idle period.
fn sessions<R: Read + Send + 'static, W: Write + Send + 'static>(
    args: &LspArgs,
    profile: Option<&profile::Profile>,
    mut accept: impl FnMut() -> io::Result<(R, W)>,
) -> io::Result<()> {
    let (tx, rx) = mpsc::channel();
    let mut active = 0usize;
    let mut idle = Instant::now();
    loop {
        match accept() {
            Ok((reader, writer)) => {
                let done = tx.clone();
                let profile = profile.cloned();
                let remote = args.remote.clone();
                let timeout = args.remote_listen_timeout;
                std::thread::Builder::new().spawn(move || {
                    if let Err(e) = connect(reader, writer, &remote, timeout, profile) {
                        eprintln!("cuelsp: {e}");
                    }
                    let _ = done.send(());
                })?;
                active += 1;
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                let mut wait = Duration::from_millis(20);
                if active == 0 && !args.listen_timeout.is_zero() {
                    let Some(left) = args.listen_timeout.checked_sub(idle.elapsed()) else {
                        return Ok(());
                    };
                    wait = wait.min(left);
                }
                if rx.recv_timeout(wait).is_ok() {
                    active -= 1;
                    idle = Instant::now();
                }
            }
            Err(e) => return Err(e),
        }
    }
}

fn connect(
    reader: impl Read + Send + 'static,
    writer: impl Write + Send + 'static,
    remote: &str,
    timeout: Duration,
    profile: Option<profile::Profile>,
) -> io::Result<()> {
    if remote.is_empty() {
        return session::run(reader, writer, profile);
    }
    let (network, addr) = address(remote);
    match network {
        "tcp" => {
            let stream = TcpStream::connect(addr)?;
            relay(
                reader,
                writer,
                stream.try_clone()?,
                stream,
                TcpStream::shutdown,
            )
        }
        #[cfg(unix)]
        "unix" | "auto" => {
            let stream = if network == "auto" {
                auto(addr, timeout)?
            } else {
                UnixStream::connect(addr)?
            };
            relay(
                reader,
                writer,
                stream.try_clone()?,
                stream,
                UnixStream::shutdown,
            )
        }
        _ => Err(io::Error::other(format!("unknown network {network}"))),
    }
}

fn relay<S: Read + Write + Send + 'static>(
    reader: impl Read,
    writer: impl Write + Send + 'static,
    incoming: S,
    mut outgoing: S,
    shutdown: fn(&S, Shutdown) -> io::Result<()>,
) -> io::Result<()> {
    let response = std::thread::spawn(move || session::forward(incoming, writer));
    let sent = session::forward(reader, &mut outgoing);
    if let Err(e) = shutdown(&outgoing, Shutdown::Write)
        && e.kind() != io::ErrorKind::NotConnected
    {
        return Err(e);
    }
    sent?;
    response
        .join()
        .map_err(|_| io::Error::other("forwarding thread failed"))??;
    Ok(())
}

#[cfg(unix)]
fn auto(id: &str, timeout: Duration) -> io::Result<UnixStream> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    use std::process::{Command, Stdio};
    let exe = std::env::current_exe()?;
    let mut key = DefaultHasher::new();
    (&exe, id).hash(&mut key);
    let uid = nix::unistd::geteuid().as_raw();
    let dir = std::path::PathBuf::from(format!("/tmp/cuelsp-{uid}"));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&dir)?;
    let meta = dir.symlink_metadata()?;
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
        return Err(io::Error::other("insecure daemon directory"));
    }
    let path = dir.join(format!("{:x}.sock", key.finish()));
    let lock = std::fs::File::create(dir.join("startup.lock"))?;
    lock.lock()?;
    match UnixStream::connect(&path) {
        Ok(stream) => return Ok(stream),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
            use std::os::unix::fs::FileTypeExt;
            if !path.symlink_metadata()?.file_type().is_socket() {
                return Err(e);
            }
            std::fs::remove_file(&path)?;
        }
        Err(e) => return Err(e),
    }
    let mut child = Command::new(exe)
        .args([
            "lsp",
            "serve",
            "--listen",
            &format!("unix;{}", path.display()),
            "--listen-timeout",
            &format!("{}ns", timeout.as_nanos()),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let start = Instant::now();
    loop {
        match UnixStream::connect(&path) {
            Ok(stream) => {
                std::thread::spawn(move || child.wait());
                return Ok(stream);
            }
            Err(e) if child.try_wait()?.is_some() => return Err(e),
            Err(e) if start.elapsed() > Duration::from_secs(5) => {
                let _ = child.kill();
                child.wait()?;
                return Err(e);
            }
            Err(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn tcp_sessions_are_independent_and_extend_idle_timeout() {
        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = socket.local_addr().unwrap();
        let Some(crate::Cmd::Lsp(args)) =
            crate::Cli::parse_from(["cue", "lsp", "--listen-timeout=100ms"]).cmd
        else {
            unreachable!()
        };
        let mut first = TcpStream::connect(addr).unwrap();
        let mut second = TcpStream::connect(addr).unwrap();
        let server = std::thread::spawn(move || tcp(&socket, &args, None));
        for stream in [&mut first, &mut second] {
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let init = r#"{"jsonrpc":"2.0","method":"initialize","params":{},"id":1}"#;
            write!(stream, "Content-Length: {}\r\n\r\n{init}", init.len()).unwrap();
            let mut line = String::new();
            std::io::BufRead::read_line(&mut io::BufReader::new(stream), &mut line).unwrap();
            assert!(line.starts_with("Content-Length: "));
        }
        drop(first);
        std::thread::sleep(Duration::from_millis(200));
        assert!(!server.is_finished());
        drop(second);
        server.join().unwrap().unwrap();
    }
}
