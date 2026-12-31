// SPDX-License-Identifier: GPL-3.0-or-later
//! `apps-jvm-reader`: decodes the PerfData files of Java processes for apps.plugin.
//!
//! The files are written by processes that Netdata does not trust, so they are parsed here and
//! not in apps.plugin. Before it takes the first file this program gives up every privilege and
//! almost every system call ([`sandbox`]). Its standard input is a socket to apps.plugin, which
//! sends one open file at a time and gets numbers back. It takes no arguments, reads no
//! configuration and cannot open anything.

mod sandbox;

use std::io::IoSliceMut;
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

use apps_jvm::perfdata::{self, DecodeError, HEADER_BYTES, MAX_BYTES};
use apps_jvm::wire;
use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendFlags};

fn main() {
    let socket = std::io::stdin();
    let code = match sandbox::enter().and_then(|()| serve(socket.as_fd())) {
        // apps.plugin closed its end
        Ok(()) => 0,
        Err(()) => 1,
    };
    sandbox::exit(code)
}

fn serve(socket: BorrowedFd<'_>) -> Result<(), ()> {
    send(socket, &wire::hello())?;
    let mut image = [0; MAX_BYTES];
    loop {
        let Some((id, file)) = receive(socket)? else {
            return Ok(());
        };
        let outcome = read(&file, &mut image);
        drop(file);
        send(socket, &wire::reply(id, outcome))?;
    }
}

fn send(socket: BorrowedFd<'_>, bytes: &[u8]) -> Result<(), ()> {
    match rustix::net::send(socket, bytes, SendFlags::NOSIGNAL) {
        Ok(sent) if sent == bytes.len() => Ok(()),
        _ => Err(()),
    }
}

/// The next request, or `None` when the other end is gone.
fn receive(socket: BorrowedFd<'_>) -> Result<Option<(u64, OwnedFd)>, ()> {
    let mut bytes = [0; wire::REQUEST_BYTES + 1];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let message = rustix::net::recvmsg(
        socket,
        &mut [IoSliceMut::new(&mut bytes)],
        &mut control,
        RecvFlags::CMSG_CLOEXEC,
    )
    .map_err(drop)?;
    if message.bytes == 0 {
        return Ok(None);
    }
    let file = control.drain().find_map(|item| match item {
        RecvAncillaryMessage::ScmRights(mut files) => files.next(),
        _ => None,
    });
    let id = bytes.get(..message.bytes).and_then(wire::decode_request);
    match (id, file) {
        (Some(id), Some(file)) => Ok(Some((id, file))),
        _ => Err(()),
    }
}

/// Copies the file into private memory and decodes the copy.
fn read(file: &OwnedFd, image: &mut [u8; MAX_BYTES]) -> wire::Outcome {
    let size = fill(file, image).ok_or(DecodeError::Incomplete)?;
    let mut header = [0; HEADER_BYTES];
    if fill(file, &mut header) != Some(HEADER_BYTES) {
        return Err(DecodeError::Incomplete);
    }
    perfdata::decode(image.get(..size).ok_or(DecodeError::Limit)?, &header)
}

/// Reads from the start of the file until the buffer is full or the file ends.
fn fill(file: &OwnedFd, buffer: &mut [u8]) -> Option<usize> {
    let mut used = 0;
    while let Some(rest) = buffer.get_mut(used..).filter(|r| !r.is_empty()) {
        match rustix::io::pread(file, rest, used as u64) {
            Ok(0) => break,
            Ok(n) => used += n,
            Err(_) => return None,
        }
    }
    Some(used)
}
