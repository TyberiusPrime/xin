//! Many byte streams over one connection (D-211): the jobs on a worker share one ssh pipe, each
//! on a [`Channel`], which reads and writes like a pipe of its own.
//!
//! The connection carries frames: a kind (1 byte), the channel (4 bytes, big-endian), the length
//! of the payload (4 bytes), the payload.
//! - **Flow control:** a sender may have [`WINDOW`] bytes of a channel under way that the other
//!   side hasn't read yet. So the thread that takes frames off the connection never waits for a
//!   channel's reader, and a slow one (an object being committed) holds up nobody else.
//! - **Compression** of a block where the time the link saves is more than the time zstd takes
//!   ([`Zstd`]).
//! - **A dead peer:** both sides send a ping every [`PING`]. Without a sign of life for [`DEAD`]
//!   the connection is lost: a network that is gone doesn't say so.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, TryLockError, Weak, mpsc};
use std::time::{Duration, Instant};

/// Payload bytes of a channel that may be under way.
const WINDOW: usize = 16 << 20;
/// The most a frame carries.
const BLOCK: usize = 256 << 10;
const PING: Duration = Duration::from_secs(15);
const DEAD: Duration = Duration::from_secs(60);
/// What a link over which nothing big was sent yet is taken for, in bytes a second: 1 Gbit/s.
pub const ASSUMED_SPEED: u64 = 110_000_000;

const DATA: u8 = 0;
/// A block compressed with zstd.
const ZDATA: u8 = 1;
/// The sender is done with the channel: it neither writes nor reads any more.
const END: u8 = 2;
/// The other side read this many payload bytes (a 4-byte number).
const CREDIT: u8 = 3;
const PINGED: u8 = 4;

type Out = Option<Box<dyn Write + Send>>;

/// One end of a connection.
pub struct Mux {
    shared: Arc<Shared>,
}

struct Shared {
    out: Mutex<Out>,
    channels: Mutex<Channels>,
    /// The bytes per second the connection takes, as measured; 0: not known yet.
    speed: AtomicU64,
    started: Instant,
    /// When a frame last came, in ms since `started`.
    heard: AtomicU64,
}

#[derive(Default)]
struct Channels {
    open: HashMap<u32, Arc<Line>>,
    /// The next number: of the channels this side opens, or above all seen of the other's.
    next: u32,
    /// Numbers below `next` that the other side gave, and nothing came of yet: what two threads
    /// first write to their channels may come in any order.
    late: HashSet<u32>,
    /// Who takes the channels the other side opens; `None`: nobody, or the connection is lost.
    opened: Option<mpsc::Sender<Channel>>,
    /// Why the connection is lost.
    lost: Option<String>,
}

/// A channel's state.
#[derive(Default)]
struct Line {
    state: Mutex<LineState>,
    changed: Condvar,
}

#[derive(Default)]
struct LineState {
    /// Blocks that came, and whether each is compressed.
    came: VecDeque<(bool, Vec<u8>)>,
    /// The other side is done with it.
    ended: bool,
    lost: Option<String>,
    /// Bytes under way to the other side, not read there yet.
    sent: usize,
}

/// A stream of a [`Mux`]. Dropping it ends it for the other side.
pub struct Channel {
    shared: Arc<Shared>,
    line: Arc<Line>,
    id: u32,
    reading: Mutex<Reading>,
    zstd: Mutex<Zstd>,
}

#[derive(Default)]
struct Reading {
    /// The block being read, and how far.
    block: Vec<u8>,
    at: usize,
    /// Payload bytes read and not credited yet.
    uncredited: usize,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn lost(why: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::ConnectionAborted,
        format!("the connection is lost: {why}"),
    )
}

impl Mux {
    /// The side that opens channels.
    pub fn client(r: impl Read + Send + 'static, w: impl Write + Send + 'static) -> Mux {
        Mux::new(Box::new(r), Box::new(w), None)
    }

    /// The side that is asked: the channels the other side opens come from the receiver, which
    /// ends when the connection does.
    pub fn server(
        r: impl Read + Send + 'static,
        w: impl Write + Send + 'static,
    ) -> (Mux, mpsc::Receiver<Channel>) {
        let (tx, rx) = mpsc::channel();
        (Mux::new(Box::new(r), Box::new(w), Some(tx)), rx)
    }

    fn new(
        r: Box<dyn Read + Send>,
        w: Box<dyn Write + Send>,
        opened: Option<mpsc::Sender<Channel>>,
    ) -> Mux {
        let shared = Arc::new(Shared {
            out: Mutex::new(Some(w)),
            channels: Mutex::new(Channels {
                opened,
                ..Default::default()
            }),
            speed: AtomicU64::new(0),
            started: Instant::now(),
            heard: AtomicU64::new(0),
        });
        let s = shared.clone();
        std::thread::spawn(move || {
            let why = match take_frames(&s, r) {
                Ok(()) => "the other side ended it".to_owned(),
                Err(e) => e.to_string(),
            };
            s.lose(&why);
            // So that it hears of it too, while we stay.
            s.close();
        });
        let s = Arc::downgrade(&shared);
        std::thread::spawn(move || ping(&s));
        Mux { shared }
    }

    pub fn open(&self) -> io::Result<Channel> {
        let mut c = lock(&self.shared.channels);
        if let Some(why) = &c.lost {
            return Err(lost(why));
        }
        let id = c.next;
        c.next += 1;
        let line = Arc::new(Line::default());
        c.open.insert(id, line.clone());
        Ok(Channel::new(self.shared.clone(), line, id))
    }

    /// Why the connection is lost, if it is.
    pub fn lost(&self) -> Option<String> {
        lock(&self.shared.channels).lost.clone()
    }

    /// The bytes a second the link takes, once something big was sent.
    pub fn speed(&self) -> Option<u64> {
        Some(self.shared.speed.load(Ordering::Relaxed)).filter(|s| *s > 0)
    }
}

/// Ends the connection: the other side reads the end of the stream.
impl Drop for Mux {
    fn drop(&mut self) {
        self.shared.lose("it was closed");
        self.shared.close();
    }
}

impl Shared {
    /// The other side reads the end. Not if a write is stuck in a dead pipe: whoever owns the
    /// pipe's other end ends that.
    fn close(&self) {
        if let Ok(mut out) = self.out.try_lock() {
            *out = None;
        }
    }

    /// Every channel's reads (after what came) and writes fail from now on.
    fn lose(&self, why: &str) {
        let mut c = lock(&self.channels);
        if c.lost.is_none() {
            c.lost = Some(why.to_owned());
        }
        c.opened = None;
        for line in c.open.values() {
            lock(&line.state).lost.get_or_insert(why.to_owned());
            line.changed.notify_all();
        }
    }

    fn frame(&self, out: &mut Out, kind: u8, channel: u32, payload: &[u8]) -> io::Result<()> {
        let w = out.as_mut().ok_or_else(|| lost("it was closed"))?;
        let mut head = [0; 9];
        head[0] = kind;
        head[1..5].copy_from_slice(&channel.to_be_bytes());
        let n = u32::try_from(payload.len()).expect("at most a block");
        head[5..].copy_from_slice(&n.to_be_bytes());
        let start = Instant::now();
        w.write_all(&head)?;
        w.write_all(payload)?;
        w.flush()?;
        // A small frame fits into the pipe's buffer: its time says nothing about the link.
        if payload.len() > BLOCK / 2 {
            self.measured(payload.len(), start.elapsed());
        }
        Ok(())
    }

    fn send(&self, kind: u8, channel: u32, payload: &[u8]) -> io::Result<()> {
        let sent = self.frame(&mut lock(&self.out), kind, channel, payload);
        if let Err(e) = &sent {
            // Perhaps half of it went: nothing can follow.
            self.lose(&e.to_string());
        }
        sent
    }

    /// The link's speed, smoothed.
    fn measured(&self, bytes: usize, took: Duration) {
        let now = bytes as f64 / took.as_secs_f64().max(1e-6);
        let new = match self.speed.load(Ordering::Relaxed) {
            0 => now,
            // Of the times, not the speeds: one block that only filled a buffer counts little.
            old => 1.0 / (0.9 / old as f64 + 0.1 / now),
        };
        self.speed.store(new as u64, Ordering::Relaxed);
    }

    fn heard_ago(&self) -> Duration {
        let heard = Duration::from_millis(self.heard.load(Ordering::Relaxed));
        self.started.elapsed().saturating_sub(heard)
    }
}

fn ping(shared: &Weak<Shared>) {
    loop {
        std::thread::sleep(PING);
        let Some(s) = shared.upgrade() else { return };
        if lock(&s.channels).lost.is_some() {
            return;
        }
        if s.heard_ago() > DEAD {
            s.lose(&format!("nothing came for {} s", DEAD.as_secs()));
            return;
        }
        // If a block is being written, that is the sign of life.
        let sent = match s.out.try_lock() {
            Ok(mut out) => s.frame(&mut out, PINGED, 0, &[]),
            Err(TryLockError::WouldBlock) => Ok(()),
            Err(TryLockError::Poisoned(e)) => s.frame(&mut e.into_inner(), PINGED, 0, &[]),
        };
        if let Err(e) = sent {
            s.lose(&e.to_string());
        }
    }
}

/// Hand the frames that come to their channels, until the stream ends.
fn take_frames(shared: &Arc<Shared>, mut r: Box<dyn Read + Send>) -> io::Result<()> {
    loop {
        let mut head = [0; 9];
        match r.read_exact(&mut head) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(e),
        }
        let number = |b: &[u8]| u32::from_be_bytes(b.try_into().expect("4 bytes"));
        let (kind, id, len) = (head[0], number(&head[1..5]), number(&head[5..]) as usize);
        if len > BLOCK || kind > PINGED {
            return Err(io::Error::other(
                "what came is not xin's protocol (does the login shell there print something?)",
            ));
        }
        let mut payload = vec![0; len];
        r.read_exact(&mut payload)?;
        let ms = shared.started.elapsed().as_millis() as u64;
        shared.heard.store(ms, Ordering::Relaxed);
        if kind == PINGED {
            continue;
        }
        let Some(line) = line_of(shared, id, kind) else {
            continue;
        };
        let mut s = lock(&line.state);
        match kind {
            DATA => s.came.push_back((false, payload)),
            ZDATA => s.came.push_back((true, payload)),
            END => s.ended = true,
            _ => {
                let n = payload.try_into().map_or(0, u32::from_be_bytes);
                s.sent = s.sent.saturating_sub(n as usize);
            }
        }
        line.changed.notify_all();
    }
}

/// The channel `id`: with data, one the other side opens now if it is new. `None`: it is over.
fn line_of(shared: &Arc<Shared>, id: u32, kind: u8) -> Option<Arc<Line>> {
    let mut c = lock(&shared.channels);
    if let Some(line) = c.open.get(&id) {
        return Some(line.clone());
    }
    if !matches!(kind, DATA | ZDATA) {
        return None;
    }
    let opened = c.opened.clone()?;
    if id >= c.next {
        let skipped = c.next..id;
        c.late.extend(skipped);
        c.next = id + 1;
    } else if !c.late.remove(&id) {
        // It is over here.
        return None;
    }
    let line = Arc::new(Line::default());
    c.open.insert(id, line.clone());
    drop(c);
    let _ = opened.send(Channel::new(shared.clone(), line.clone(), id));
    Some(line)
}

impl Channel {
    fn new(shared: Arc<Shared>, line: Arc<Line>, id: u32) -> Channel {
        Channel {
            shared,
            line,
            id,
            reading: Mutex::default(),
            zstd: Mutex::default(),
        }
    }

    /// Wait up to `timeout` until a read wouldn't wait: something came, or nothing more will.
    pub fn ready(&self, timeout: Duration) -> bool {
        {
            let r = lock(&self.reading);
            if r.at < r.block.len() {
                return true;
            }
        }
        let there = |s: &LineState| !s.came.is_empty() || s.ended || s.lost.is_some();
        let s = lock(&self.line.state);
        let (s, _) = self
            .line
            .changed
            .wait_timeout_while(s, timeout, |s| !there(s))
            .unwrap_or_else(|e| e.into_inner());
        there(&s)
    }

    /// Whether the connection is lost.
    pub fn lost(&self) -> bool {
        lock(&self.line.state).lost.is_some()
    }

    /// Whether the other side is gone, or is done with this channel.
    pub fn over(&self) -> bool {
        let s = lock(&self.line.state);
        s.lost.is_some() || s.ended
    }
}

/// Through a reference, so that a channel is a reader and a writer at once.
impl Read for &Channel {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut r = lock(&self.reading);
        while r.at == r.block.len() {
            let mut s = lock(&self.line.state);
            let (zstd, payload) = loop {
                if let Some(b) = s.came.pop_front() {
                    break b;
                }
                if s.ended {
                    return Ok(0);
                }
                if let Some(why) = &s.lost {
                    return Err(lost(why));
                }
                s = self.line.changed.wait(s).unwrap_or_else(|e| e.into_inner());
            };
            drop(s);
            r.uncredited += payload.len();
            if r.uncredited >= WINDOW / 4 {
                let n = u32::try_from(r.uncredited).expect("about a quarter of the window");
                // A connection lost meanwhile shows at the next read.
                let _ = self.shared.send(CREDIT, self.id, &n.to_be_bytes());
                r.uncredited = 0;
            }
            r.block = match zstd {
                true => zstd::bulk::decompress(&payload, BLOCK)?,
                false => payload,
            };
            r.at = 0;
        }
        let n = buf.len().min(r.block.len() - r.at);
        buf[..n].copy_from_slice(&r.block[r.at..r.at + n]);
        r.at += n;
        Ok(n)
    }
}

/// Each write is at least a frame: wrap it in a `BufWriter` for small ones.
impl Write for &Channel {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let block = &buf[..buf.len().min(BLOCK)];
        if block.is_empty() {
            return Ok(0);
        }
        {
            let mut s = lock(&self.line.state);
            loop {
                if let Some(why) = &s.lost {
                    return Err(lost(why));
                }
                if s.ended {
                    return Err(io::ErrorKind::BrokenPipe.into());
                }
                if s.sent < WINDOW {
                    break;
                }
                s = self.line.changed.wait(s).unwrap_or_else(|e| e.into_inner());
            }
        }
        let speed = self.shared.speed.load(Ordering::Relaxed);
        let small = lock(&self.zstd).compress(block, speed);
        let (kind, payload) = match &small {
            Some(z) => (ZDATA, z.as_slice()),
            None => (DATA, block),
        };
        lock(&self.line.state).sent += payload.len();
        self.shared.send(kind, self.id, payload)?;
        Ok(block.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Channel {
    fn drop(&mut self) {
        let was_open = {
            let mut c = lock(&self.shared.channels);
            c.open.remove(&self.id);
            c.lost.is_none()
        };
        if was_open {
            let _ = self.shared.send(END, self.id, &[]);
        }
    }
}

/// When to compress a channel's blocks: while the link's time saved is more than zstd's own. A
/// block is tried every [`Zstd::TRY`]; while it pays, every block is compressed, so each says
/// again whether it does.
#[derive(Default)]
struct Zstd {
    /// The last try: seconds per byte it took, and the share of the bytes that was left.
    tried: Option<(f64, f64)>,
    /// Blocks sent as they were since.
    since: u32,
    /// Blocks compressed since one wasn't.
    compressed: u32,
}

impl Zstd {
    const TRY: u32 = 32;
    const LEVEL: i32 = 3;

    fn pays((cost, left): (f64, f64), speed: u64) -> bool {
        let speed = if speed == 0 { ASSUMED_SPEED } else { speed } as f64;
        (1.0 - left) / speed > cost
    }

    /// `block` compressed, if that pays.
    fn compress(&mut self, block: &[u8], speed: u64) -> Option<Vec<u8>> {
        if block.len() < 1024 {
            return None;
        }
        // Compressed blocks are often too small to measure the link with: one goes as it is now
        // and then.
        let measure = self.compressed >= 2 * Self::TRY;
        let go = match self.tried {
            None => true,
            Some(t) => !measure && (self.since >= Self::TRY || Self::pays(t, speed)),
        };
        if !go {
            self.since += 1;
            self.compressed = 0;
            return None;
        }
        self.since = 0;
        let start = Instant::now();
        let z = zstd::bulk::compress(block, Self::LEVEL).ok()?;
        let n = block.len() as f64;
        let t = (start.elapsed().as_secs_f64() / n, z.len() as f64 / n);
        self.tried = Some(t);
        // It is compressed already: smaller is smaller, the time is spent.
        if z.len() < block.len() {
            self.compressed += 1;
            return Some(z);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> (Mux, Mux, mpsc::Receiver<Channel>) {
        let ((from_client, to_server), (from_server, to_client)) =
            (io::pipe().unwrap(), io::pipe().unwrap());
        let (server, opened) = Mux::server(from_client, to_client);
        (Mux::client(from_server, to_server), server, opened)
    }

    /// Bytes that don't compress, and some that do.
    fn bytes(n: usize, noise: bool) -> Vec<u8> {
        let mut x = 1u64;
        (0..n)
            .map(|i| {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
                if noise {
                    (x >> 33) as u8
                } else {
                    (i / 999) as u8
                }
            })
            .collect()
    }

    #[test]
    fn channels_carry_their_own_streams() {
        let (client, _server, opened) = pair();
        let echo = std::thread::spawn(move || {
            let each: Vec<_> = (0..3)
                .map(|_| {
                    let ch = opened.recv().unwrap();
                    std::thread::spawn(move || {
                        let mut ch = &ch;
                        let mut len = [0; 8];
                        ch.read_exact(&mut len).unwrap();
                        let mut b = vec![0; u64::from_be_bytes(len) as usize];
                        ch.read_exact(&mut b).unwrap();
                        ch.write_all(&b).unwrap();
                    })
                })
                .collect();
            each.into_iter().for_each(|t| t.join().unwrap());
        });
        // Bigger than the window, so that credits are needed, in both directions.
        let sizes = [(WINDOW * 2 + 17, true), (WINDOW * 3, false), (5, true)];
        std::thread::scope(|s| {
            for (n, noise) in sizes {
                let ch = client.open().unwrap();
                s.spawn(move || {
                    let mut ch = &ch;
                    let b = bytes(n, noise);
                    ch.write_all(&(n as u64).to_be_bytes()).unwrap();
                    ch.write_all(&b).unwrap();
                    let mut back = Vec::new();
                    ch.read_to_end(&mut back).unwrap();
                    assert!(b == back, "{n} bytes came back changed ({})", back.len());
                });
            }
        });
        echo.join().unwrap();
    }

    #[test]
    fn a_channel_nobody_reads_holds_up_no_other() {
        let (client, _server, opened) = pair();
        let stuck = client.open().unwrap();
        let writer = std::thread::spawn(move || (&stuck).write_all(&bytes(WINDOW * 2, true)));
        let _unread = opened.recv().unwrap();
        let ch = client.open().unwrap();
        (&ch).write_all(b"ping").unwrap();
        let other = opened.recv().unwrap();
        let mut b = [0; 4];
        (&other).read_exact(&mut b).unwrap();
        assert_eq!(&b, b"ping");
        assert!(!writer.is_finished(), "only a window may be under way");
        drop(client);
        let e = writer.join().unwrap().unwrap_err();
        assert_eq!(e.to_string(), "the connection is lost: it was closed");
    }

    #[test]
    fn a_lost_connection_ends_the_channels() {
        let (client, server, opened) = pair();
        let ch = client.open().unwrap();
        (&ch).write_all(b"last").unwrap();
        let there = opened.recv().unwrap();
        assert!(there.ready(Duration::from_secs(5)) && !there.over());
        drop(client);
        // What came before can still be read.
        let mut b = [0; 4];
        (&there).read_exact(&mut b).unwrap();
        assert_eq!(&b, b"last");
        assert!((&there).read(&mut b).is_err());
        assert!(there.over());
        assert!(opened.recv().is_err(), "no more channels");
        assert!(server.lost().is_some());
    }

    #[test]
    fn a_writer_hears_that_the_reader_is_done() {
        let (client, _server, opened) = pair();
        let ch = client.open().unwrap();
        (&ch).write_all(b"x").unwrap();
        let there = opened.recv().unwrap();
        (&there).write_all(b"no").unwrap();
        drop(there);
        let e = (&ch).write_all(&bytes(WINDOW * 2, true)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::BrokenPipe);
        let mut said = String::new();
        (&ch).read_to_string(&mut said).unwrap();
        assert_eq!(said, "no");
    }

    #[test]
    fn what_is_not_the_protocol_is_said_to_be_something_else() {
        let (r, mut b) = io::pipe().unwrap();
        let client = Mux::client(r, io::sink());
        let ch = client.open().unwrap();
        b.write_all(b"Welcome to bigbox!\n").unwrap();
        let e = (&ch).read(&mut [0; 1]).unwrap_err().to_string();
        assert!(e.contains("the login shell"), "{e}");
    }

    #[test]
    fn compression_pays_on_a_slow_link_only() {
        // zstd at 400 MB/s that halves the data.
        let t = (1.0 / 400e6, 0.5);
        assert!(Zstd::pays(t, 110_000_000), "1 Gbit/s");
        assert!(!Zstd::pays(t, 1_100_000_000), "10 Gbit/s");
        assert!(!Zstd::pays((1.0 / 400e6, 1.0), 110_000_000), "BAM");
        // What doesn't shrink is tried once in a while.
        let noise = bytes(BLOCK, true);
        let mut z = Zstd::default();
        let tries = (0..100)
            .filter(|_| {
                assert_eq!(z.compress(&noise, 110_000_000), None);
                z.since == 0
            })
            .count();
        assert_eq!(tries, 4);
    }
}
