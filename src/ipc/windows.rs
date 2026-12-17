//! Named pipes. The path `config::*_socket()` returns only names the endpoint:
//! [`super::pipe_name`] turns it into `\\.\pipe\switchboard-<hash>-<stem>`.
//!
//! Every pipe is a byte pipe that admits only its owner, and a client refuses a
//! pipe another user owns. The first instance of a name is exclusive, so a
//! second daemon fails with `AddrInUse`.
//!
//! Hooks and events carry records, each framed as a 4-byte little-endian length
//! and then the bytes, sent in one write. Tokio reads a pipe in 4 KiB pieces and
//! does not report where a message ends, so a message-mode pipe could not keep a
//! 64 KiB record whole. The frame also shows a record cut short by a sender
//! that died, which is dropped.

use crate::sys::{OwnerOnly, owned_by_this_user};
use std::{
    collections::VecDeque,
    io,
    os::windows::io::AsRawHandle,
    path::Path,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf},
    net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions},
    sync::mpsc::{self, OwnedPermit},
    task::JoinSet,
};
use windows_sys::Win32::{
    Foundation::{ERROR_ACCESS_DENIED, ERROR_PIPE_BUSY},
    Storage::FileSystem::SECURITY_IDENTIFICATION,
    System::Pipes::{GetNamedPipeClientProcessId, PeekNamedPipe},
};

// One frame always fits the pipe's buffer, so a sender's write never waits for
// the reader.
const RECORD_BUFFER: u32 = (crate::wire::MAX_RECORD + 1024) as u32;
const STREAM_BUFFER: u32 = 64 * 1024;
// Records the daemon has read but not yet taken. The acceptor takes a slot
// before it accepts, so when the queue is full only the one waiting instance
// takes a sender; the rest find the pipe busy and give up after their patience,
// as with a full socket queue.
const QUEUE: usize = 1024;
// How long a connected sender may take over one frame.
const FRAME_PATIENCE: Duration = Duration::from_secs(2);
const BUSY_RETRY: Duration = Duration::from_millis(2);
const ORDER_RETRY: Duration = Duration::from_millis(1);
const CONNECT_PATIENCE: Duration = Duration::from_secs(2);
// How long a bind waits for the instances of an endpoint just dropped to close.
const REBIND_PATIENCE: Duration = Duration::from_millis(500);

fn busy(error: &io::Error) -> bool {
    error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32)
}

fn not_ours(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("the pipe for {} belongs to another user", path.display()),
    )
}

// One pipe instance. `first` claims the name: it fails if any instance exists.
fn instance(name: &str, first: bool, buffer: u32) -> io::Result<NamedPipeServer> {
    let descriptor = OwnerOnly::new(false)?;
    let mut attributes = descriptor.attributes();
    let mut options = ServerOptions::new();
    options
        .first_pipe_instance(first)
        .reject_remote_clients(true)
        .in_buffer_size(buffer)
        .out_buffer_size(buffer);
    unsafe { options.create_with_security_attributes_raw(name, (&raw mut attributes).cast()) }
}

// An endpoint dropped a moment ago may still have instances closing, so a name
// in use is tried again for a short while.
fn claim(path: &Path, buffer: u32) -> io::Result<(String, NamedPipeServer)> {
    let name = super::pipe_name(path);
    let deadline = std::time::Instant::now() + REBIND_PATIENCE;
    loop {
        let error = match instance(&name, true, buffer) {
            Ok(server) => return Ok((name, server)),
            Err(error) => error,
        };
        if error.raw_os_error() != Some(ERROR_ACCESS_DENIED as i32) {
            return Err(error);
        }
        if std::time::Instant::now() >= deadline {
            return Err(name_in_use(path));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

// Pipe names are shared by every user on the machine, so the name may be held
// by another user's program as well as by a running daemon.
fn name_in_use(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::AddrInUse,
        format!(
            "the pipe for {} is in use, by a running daemon or by another program",
            path.display()
        ),
    )
}

// Wait for a client on `listening`, then put a fresh instance in its place and
// return the connected one. A client that left before it was accepted is skipped.
async fn accept(
    name: &str,
    listening: &mut NamedPipeServer,
    buffer: u32,
) -> io::Result<NamedPipeServer> {
    loop {
        let connected = listening.connect().await;
        let next = instance(name, false, buffer)?;
        let server = std::mem::replace(listening, next);
        if connected.is_ok() {
            return Ok(server);
        }
    }
}

pub struct RecordSender(());

/// Nothing is opened here: each send connects to the pipe its target names.
pub fn record_sender() -> io::Result<RecordSender> {
    Ok(RecordSender(()))
}

impl RecordSender {
    /// A send never waits for the reader, so there is nothing to switch.
    pub fn set_nonblocking(&self, _nonblocking: bool) -> io::Result<()> {
        Ok(())
    }

    /// Send one record once, with no retry.
    pub fn send(&self, bytes: &[u8], target: &Path) -> io::Result<()> {
        use std::{io::Write, os::windows::fs::OpenOptionsExt};
        let frame_len = bytes.len() + 4;
        if frame_len > RECORD_BUFFER as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the record is too large for the pipe",
            ));
        }
        let mut pipe = std::fs::OpenOptions::new()
            .write(true)
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(super::pipe_name(target))?;
        if !owned_by_this_user(&pipe) {
            return Err(not_ours(target));
        }
        let mut frame = Vec::with_capacity(frame_len);
        frame.extend((bytes.len() as u32).to_le_bytes());
        frame.extend(bytes);
        pipe.write_all(&frame)
    }
}

/// Send one record, retrying for up to `patience` while every pipe instance is busy.
pub fn send_record(
    sender: &RecordSender,
    bytes: &[u8],
    target: &Path,
    patience: Duration,
) -> io::Result<()> {
    let deadline = std::time::Instant::now() + patience;
    loop {
        let error = match sender.send(bytes, target) {
            Ok(()) => return Ok(()),
            Err(error) => error,
        };
        if !busy(&error) || std::time::Instant::now() >= deadline {
            return Err(error);
        }
        std::thread::sleep(BUSY_RETRY);
    }
}

struct Record {
    bytes: Vec<u8>,
    sender: Option<i32>,
}

/// The receiving end of a record endpoint: the records its pipe readers queued.
pub struct Datagram {
    records: tokio::sync::Mutex<mpsc::Receiver<Record>>,
    acceptor: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for Datagram {
    fn drop(&mut self) {
        if let Some(acceptor) = &self.acceptor {
            acceptor.abort();
        }
    }
}

/// The sending end of [`datagram_pair`].
pub struct DatagramSender(mpsc::Sender<Record>);

impl DatagramSender {
    /// Send one datagram to the paired receiver.
    pub async fn send(&self, bytes: &[u8]) -> io::Result<()> {
        let record = Record {
            bytes: bytes.to_vec(),
            sender: None,
        };
        self.0
            .send(record)
            .await
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))
    }
}

/// A connected, unnamed sender and receiver for tests: a channel, no pipe.
pub fn datagram_pair() -> io::Result<(DatagramSender, Datagram)> {
    let (sender, records) = mpsc::channel(QUEUE);
    let receiver = Datagram {
        records: tokio::sync::Mutex::new(records),
        acceptor: None,
    };
    Ok((DatagramSender(sender), receiver))
}

fn client_pid(server: &NamedPipeServer) -> Option<i32> {
    let mut pid = 0;
    let ok = unsafe { GetNamedPipeClientProcessId(server.as_raw_handle(), &mut pid) };
    (ok != 0).then_some(pid as i32)
}

// The length of the next frame. None at the end of the connection.
async fn read_len(server: &mut NamedPipeServer) -> Option<usize> {
    let mut len = [0; 4];
    server.read_exact(&mut len).await.ok()?;
    Some(u32::from_le_bytes(len) as usize)
}

// The bytes of a frame and whether they are all of it. None when the frame is
// cut short. A record longer than MAX_RECORD keeps only enough bytes to show
// that it is too long.
async fn read_body(server: &mut NamedPipeServer, len: usize) -> Option<(Vec<u8>, bool)> {
    let kept = len.min(crate::wire::MAX_RECORD + 1);
    let mut bytes = vec![0; kept];
    server.read_exact(&mut bytes).await.ok()?;
    Some((bytes, kept == len))
}

// The open connections of a record endpoint, oldest first, by accept number and
// pipe handle. A sender closes its pipe before its send returns, so a sender
// that sent first was accepted first.
#[derive(Default)]
struct Order(Mutex<VecDeque<(u64, usize)>>);

impl Order {
    fn open(self: &Arc<Self>, seq: u64, server: NamedPipeServer) -> Opened {
        let handle = server.as_raw_handle() as usize;
        self.lock().push_back((seq, handle));
        Opened {
            server,
            order: self.clone(),
            seq,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<(u64, usize)>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    // Wait while an older connection may still hold a record sent before this
    // one's, but no longer than a frame may take.
    async fn wait_for_older(&self, seq: u64) {
        let deadline = tokio::time::Instant::now() + FRAME_PATIENCE;
        while self.older_may_hold(seq) && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(ORDER_RETRY).await;
        }
    }

    // An older connection whose sender is gone or has bytes unread may hold one.
    // One still open with nothing to read is a sender that has not sent yet.
    fn older_may_hold(&self, seq: u64) -> bool {
        self.lock()
            .iter()
            .take_while(|(older, _)| *older < seq)
            .any(|(_, handle)| {
                let mut available = 0;
                let peeked = unsafe {
                    PeekNamedPipe(
                        *handle as _,
                        std::ptr::null_mut(),
                        0,
                        std::ptr::null_mut(),
                        &mut available,
                        std::ptr::null_mut(),
                    )
                };
                peeked == 0 || available > 0
            })
    }
}

// A connection on the order. Dropping it takes it off before its pipe closes.
struct Opened {
    server: NamedPipeServer,
    order: Arc<Order>,
    seq: u64,
}

impl Drop for Opened {
    fn drop(&mut self) {
        self.order.lock().retain(|(seq, _)| *seq != self.seq);
    }
}

// Each record needs a slot in the queue. The first comes from the acceptor; a
// later one is taken once its frame has begun, so a sender that is done does
// not wait for a slot.
async fn read_records(mut opened: Opened, first: OwnedPermit<Record>, queue: mpsc::Sender<Record>) {
    let server = &mut opened.server;
    let sender = client_pid(server);
    let mut first = Some(first);
    loop {
        let len = tokio::time::timeout(FRAME_PATIENCE, read_len(server)).await;
        let Ok(Some(len)) = len else {
            return;
        };
        let slot = match first.take() {
            Some(slot) => slot,
            None => match queue.clone().reserve_owned().await {
                Ok(slot) => slot,
                Err(_) => return,
            },
        };
        let body = tokio::time::timeout(FRAME_PATIENCE, read_body(server, len)).await;
        let Ok(Some((bytes, whole))) = body else {
            return;
        };
        opened.order.wait_for_older(opened.seq).await;
        slot.send(Record { bytes, sender });
        if !whole {
            return;
        }
    }
}

/// Bind a record endpoint. Needs a Tokio runtime: a task accepts senders and
/// each connection gets a reader. Dropping the endpoint stops them all.
pub fn bind_datagram(path: &Path) -> io::Result<Datagram> {
    let (name, mut listening) = claim(path, RECORD_BUFFER)?;
    let (queue, records) = mpsc::channel(QUEUE);
    let acceptor = tokio::spawn(async move {
        // Owned here, so aborting the acceptor aborts the readers too.
        let mut readers = JoinSet::new();
        let order = Arc::new(Order::default());
        let mut seq = 0;
        loop {
            while readers.try_join_next().is_some() {}
            let Ok(slot) = queue.clone().reserve_owned().await else {
                return;
            };
            match accept(&name, &mut listening, RECORD_BUFFER).await {
                Ok(server) => {
                    seq += 1;
                    let opened = order.open(seq, server);
                    drop(readers.spawn(read_records(opened, slot, queue.clone())));
                }
                // No new instance could be made; the listening one is still there.
                Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    });
    Ok(Datagram {
        records: tokio::sync::Mutex::new(records),
        acceptor: Some(acceptor),
    })
}

impl Datagram {
    /// One record, cut to the buffer as a datagram is. A closed pair reads as 0.
    pub async fn recv(&self, bytes: &mut [u8]) -> io::Result<usize> {
        Ok(self.recv_with_sender(bytes).await?.0)
    }

    /// The pipe always knows its client, so there is nothing to ask for.
    pub fn pass_credentials(&self) -> io::Result<()> {
        Ok(())
    }

    /// One record and the pid of the process that sent it.
    pub async fn recv_with_sender(&self, bytes: &mut [u8]) -> io::Result<(usize, Option<i32>)> {
        let Some(record) = self.records.lock().await.recv().await else {
            return Ok((0, None));
        };
        let n = record.bytes.len().min(bytes.len());
        bytes[..n].copy_from_slice(&record.bytes[..n]);
        Ok((n, record.sender))
    }
}

/// Either end of a stream pipe.
pub enum Pipe {
    Server(NamedPipeServer),
    Client(NamedPipeClient),
}

impl AsyncRead for Pipe {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Pipe::Server(pipe) => Pin::new(pipe).poll_read(cx, buf),
            Pipe::Client(pipe) => Pin::new(pipe).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Pipe {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Pipe::Server(pipe) => Pin::new(pipe).poll_write(cx, buf),
            Pipe::Client(pipe) => Pin::new(pipe).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Pipe::Server(pipe) => Pin::new(pipe).poll_flush(cx),
            Pipe::Client(pipe) => Pin::new(pipe).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Pipe::Server(pipe) => Pin::new(pipe).poll_shutdown(cx),
            Pipe::Client(pipe) => Pin::new(pipe).poll_shutdown(cx),
        }
    }
}

// A listening stream pipe: the instance waiting for the next client.
struct Listener {
    name: String,
    listening: tokio::sync::Mutex<NamedPipeServer>,
}

impl Listener {
    fn bind(path: &Path) -> io::Result<Self> {
        let (name, listening) = claim(path, STREAM_BUFFER)?;
        Ok(Self {
            name,
            listening: tokio::sync::Mutex::new(listening),
        })
    }

    async fn accept(&self) -> io::Result<Pipe> {
        let mut listening = self.listening.lock().await;
        let server = accept(&self.name, &mut listening, STREAM_BUFFER).await?;
        Ok(Pipe::Server(server))
    }
}

// Connect to a stream pipe, waiting a short while when every instance is busy.
async fn connect(path: &Path) -> io::Result<Pipe> {
    let name = super::pipe_name(path);
    let deadline = tokio::time::Instant::now() + CONNECT_PATIENCE;
    let client = loop {
        match ClientOptions::new().open(&name) {
            Ok(client) => break client,
            Err(error) if busy(&error) && tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(BUSY_RETRY).await;
            }
            Err(error) => return Err(error),
        }
    };
    if !owned_by_this_user(&client) {
        return Err(not_ours(path));
    }
    Ok(Pipe::Client(client))
}

/// The commands endpoint: a listening stream pipe.
pub struct CommandListener(Listener);

pub fn bind_commands(path: &Path) -> io::Result<CommandListener> {
    Ok(CommandListener(Listener::bind(path)?))
}

impl CommandListener {
    pub async fn accept(&self) -> io::Result<CommandStream> {
        Ok(CommandStream(self.0.accept().await?))
    }
}

/// One commands connection, either end.
pub struct CommandStream(Pipe);

pub type CommandReader = tokio::io::ReadHalf<Pipe>;
pub type CommandWriter = tokio::io::WriteHalf<Pipe>;

impl CommandStream {
    pub fn into_split(self) -> (CommandReader, CommandWriter) {
        tokio::io::split(self.0)
    }
}

/// Connect to the commands endpoint as a client.
pub async fn command_client(path: &Path) -> io::Result<CommandStream> {
    Ok(CommandStream(connect(path).await?))
}

/// The live endpoint: a stream pipe that admits only this user.
pub struct LiveListener(Listener);

pub type LiveReader = tokio::io::ReadHalf<Pipe>;
pub type LiveWriter = tokio::io::WriteHalf<Pipe>;

/// Bind the live endpoint. A name a running daemon serves is refused with `AddrInUse`.
pub fn bind_live(path: &Path) -> io::Result<LiveListener> {
    Ok(LiveListener(Listener::bind(path)?))
}

impl LiveListener {
    pub async fn accept(&self) -> io::Result<(LiveReader, LiveWriter)> {
        Ok(tokio::io::split(self.0.accept().await?))
    }
}

pub async fn live_client(path: &Path) -> io::Result<(LiveReader, LiveWriter)> {
    Ok(tokio::io::split(connect(path).await?))
}
