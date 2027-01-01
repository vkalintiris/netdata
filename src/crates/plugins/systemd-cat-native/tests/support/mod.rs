// SPDX-License-Identifier: GPL-3.0-or-later
//! The program run with a clean environment, and the journals it can talk to.

#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::io::Seek;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::os::fd::{FromRawFd, OwnedFd};
#[cfg(unix)]
use std::os::unix::net::UnixDatagram;
#[cfg(unix)]
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
#[cfg(unix)]
use std::time::Duration;

/// The program, with nothing in its environment.
pub fn program() -> Command {
    // the variables of cargo also name it where the tests run on another machine than the build
    let path = std::env::var_os("CARGO_BIN_EXE_systemd-cat-native")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_systemd-cat-native").into());
    let mut command = Command::new(path);
    command.env_clear();
    // Windows opens no socket without it
    if let Some(root) = std::env::var_os("SystemRoot").filter(|_| cfg!(windows)) {
        command.env("SystemRoot", root);
    }
    command
}

/// Runs the program with `input` on stdin and nothing but `env` in its environment.
pub fn run(arguments: &[&str], env: &[(&str, &str)], input: &[u8]) -> Output {
    let mut child = program()
        .args(arguments)
        .envs(env.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the program starts");
    // the program may end before it has read everything
    let _ = child.stdin.take().expect("piped").write_all(input);
    child.wait_with_output().expect("the program ends")
}

/// A socket that stands for the journal.
#[cfg(unix)]
pub struct Journal {
    socket: UnixDatagram,
    pub path: PathBuf,
}

#[cfg(unix)]
impl Journal {
    pub fn new(directory: &Path) -> Self {
        let path = directory.join("journal.sock");
        let socket = UnixDatagram::bind(&path).expect("bind");
        socket
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("timeout");
        Self { socket, path }
    }

    pub fn path(&self) -> &str {
        self.path.to_str().expect("a UTF-8 path")
    }

    /// The next datagram.
    pub fn receive(&self) -> Vec<u8> {
        self.receive_into(1 << 16)
    }

    /// The next datagram, which may be larger than most.
    pub fn receive_large(&self) -> Vec<u8> {
        self.receive_into(1 << 20)
    }

    fn receive_into(&self, room: usize) -> Vec<u8> {
        let mut buffer = vec![0; room];
        let n = self.socket.recv(&mut buffer).expect("a datagram");
        buffer.truncate(n);
        buffer
    }

    /// The content of the file that the next message carries instead of data.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn receive_file(&self) -> Vec<u8> {
        use nix::sys::socket::{ControlMessageOwned, MsgFlags, recvmsg};
        use std::os::fd::AsRawFd;

        let mut data = [0; 1];
        let mut slices = [std::io::IoSliceMut::new(&mut data)];
        let mut space = nix::cmsg_space!(std::os::fd::RawFd);
        let message = recvmsg::<()>(
            self.socket.as_raw_fd(),
            &mut slices,
            Some(&mut space),
            MsgFlags::empty(),
        )
        .expect("a message");
        let fd = message
            .cmsgs()
            .expect("control messages")
            .find_map(|c| match c {
                ControlMessageOwned::ScmRights(fds) => fds.first().copied(),
                _ => None,
            })
            .expect("a descriptor");
        // SAFETY: the message gave the descriptor to this process, and nothing else owns it
        let mut file = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
        // the sender shares the position of the file, which it left at the end
        file.rewind().expect("the start of the file");
        let mut content = Vec::new();
        file.read_to_end(&mut content).expect("the file");
        content
    }

    /// Whether nothing else has arrived.
    pub fn is_empty(&self) -> bool {
        self.socket.set_nonblocking(true).expect("nonblocking");
        let empty = self.socket.recv(&mut [0; 1]).is_err();
        self.socket.set_nonblocking(false).expect("blocking");
        empty
    }
}

/// An upload as the server saw it.
pub struct Upload {
    pub head: String,
    pub body: Vec<u8>,
    /// Which connection it came on.
    pub connection: usize,
}

/// A server that answers every upload with `status`. With `tls` it speaks HTTPS.
pub fn server(status: u16, tls: Option<Arc<rustls::ServerConfig>>) -> (String, Receiver<Upload>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("address").port();
    let (sender, receiver) = channel();
    std::thread::spawn(move || {
        for (connection, stream) in listener.incoming().enumerate() {
            let Ok(stream) = stream else { break };
            let (sender, tls) = (sender.clone(), tls.clone());
            std::thread::spawn(move || match tls {
                Some(config) => {
                    let Ok(session) = rustls::ServerConnection::new(config) else {
                        return;
                    };
                    let stream = rustls::StreamOwned::new(session, stream);
                    serve(stream, status, connection, &sender);
                }
                None => serve(stream, status, connection, &sender),
            });
        }
    });
    (format!("127.0.0.1:{port}"), receiver)
}

fn serve(
    stream: impl Read + Write,
    status: u16,
    connection: usize,
    sender: &std::sync::mpsc::Sender<Upload>,
) {
    let mut reader = BufReader::new(stream);
    loop {
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            if reader.read_line(&mut head).unwrap_or(0) == 0 {
                return;
            }
        }
        let length = head
            .to_ascii_lowercase()
            .lines()
            .find_map(|l| l.strip_prefix("content-length:")?.trim().parse().ok())
            .unwrap_or(0);
        let mut body = vec![0; length];
        if reader.read_exact(&mut body).is_err() {
            return;
        }
        let answer = format!("HTTP/1.1 {status} X\r\nContent-Length: 3\r\n\r\nOK\n");
        let upload = Upload {
            head,
            body,
            connection,
        };
        let _ = sender.send(upload);
        let stream = reader.get_mut();
        if stream
            .write_all(answer.as_bytes())
            .and_then(|()| stream.flush())
            .is_err()
        {
            return;
        }
    }
}
