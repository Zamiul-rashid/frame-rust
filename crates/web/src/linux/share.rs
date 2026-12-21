//! Sharing one wallpaper's loopback listener between workers over Unix sockets.
//!
//! The page origin, and so `localStorage`, contains the port. When a second worker shows the same
//! folder (a hand-off, or one worker per monitor), a running one hands it the listening sockets
//! with `SCM_RIGHTS`. Each worker keeps its own token: whichever accepts a connection passes it,
//! with the request head already read, to the worker the cookie belongs to. The sockets live in a
//! `0700` directory under `XDG_RUNTIME_DIR`, so only this user can take part.

use std::io::{self, IoSlice, IoSliceMut, Read, Write};
use std::mem::MaybeUninit;
use std::net::{TcpListener, TcpStream};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, recvmsg, sendmsg,
};

/// First byte of a request for the listeners.
pub(super) const JOIN: u8 = b'J';
/// First byte of a handed-over connection; the request head follows.
pub(super) const CONNECTION: u8 = b'C';
/// Longest a peer may take to answer or to deliver a message.
pub(super) const PEER_TIMEOUT: Duration = Duration::from_secs(2);

/// Returns the control socket of the worker `instance` in `dir`.
pub(super) fn socket_path(dir: &Path, instance: &str) -> PathBuf {
    dir.join(format!("{instance}.sock"))
}

/// Writes `data` to `stream` with `fds` attached to its first bytes.
pub(super) fn send_with_fds(
    mut stream: &UnixStream,
    data: &[u8],
    fds: &[BorrowedFd<'_>],
) -> io::Result<()> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(2))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    if !control.push(SendAncillaryMessage::ScmRights(fds)) {
        return Err(io::Error::other("too many descriptors"));
    }
    let sent = sendmsg(
        stream,
        &[IoSlice::new(data)],
        &mut control,
        SendFlags::NOSIGNAL,
    )?;
    stream.write_all(&data[sent..])
}

/// Reads one message and the descriptors attached to it, up to `limit` bytes until end of stream
/// or, when `whole` is `false`, only what arrives first.
pub(super) fn receive_with_fds(
    mut stream: &UnixStream,
    limit: u64,
    whole: bool,
) -> io::Result<(Vec<u8>, Vec<OwnedFd>)> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(2))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let mut first = [0u8; 1024];
    let received = recvmsg(
        stream,
        &mut [IoSliceMut::new(&mut first)],
        &mut control,
        RecvFlags::CMSG_CLOEXEC,
    )?;
    let fds = control
        .drain()
        .filter_map(|message| match message {
            RecvAncillaryMessage::ScmRights(fds) => Some(fds),
            _ => None,
        })
        .flatten()
        .collect();
    let mut data = first[..received.bytes].to_vec();
    if whole {
        Read::by_ref(&mut stream)
            .take(limit)
            .read_to_end(&mut data)?;
    }
    Ok((data, fds))
}

/// Asks the workers already serving from `dir` for their listeners, removing dead sockets.
pub(super) fn join(dir: &Path) -> Option<(TcpListener, Option<TcpListener>)> {
    let entries = std::fs::read_dir(dir).ok()?;
    for path in entries.filter_map(|e| e.ok().map(|e| e.path())) {
        if path.extension().is_none_or(|e| e != "sock") {
            continue;
        }
        let stream = match UnixStream::connect(&path) {
            Ok(stream) => stream,
            Err(err) => {
                if err.kind() == io::ErrorKind::ConnectionRefused {
                    let _ = std::fs::remove_file(&path);
                }
                continue;
            }
        };
        match ask(&stream) {
            Ok(listeners) => return Some(listeners),
            Err(err) => tracing::warn!(error = %err, "a running wallpaper did not share its port"),
        }
    }
    None
}

fn ask(mut stream: &UnixStream) -> io::Result<(TcpListener, Option<TcpListener>)> {
    stream.set_read_timeout(Some(PEER_TIMEOUT))?;
    stream.write_all(&[JOIN])?;
    let (_, fds) = receive_with_fds(stream, 0, false)?;
    let mut listeners = fds.into_iter().map(TcpListener::from);
    let v4 = listeners
        .next()
        .ok_or_else(|| io::Error::other("no listener received"))?;
    Ok((v4, listeners.next()))
}

/// Hands `connection`, whose request head is `head`, to the worker `owner`.
pub(super) fn forward(
    dir: &Path,
    owner: &str,
    connection: &TcpStream,
    head: &[u8],
) -> io::Result<()> {
    let stream = UnixStream::connect(socket_path(dir, owner))?;
    stream.set_write_timeout(Some(PEER_TIMEOUT))?;
    let mut message = vec![CONNECTION];
    message.extend_from_slice(head);
    send_with_fds(&stream, &message, &[connection.as_fd()])
}
