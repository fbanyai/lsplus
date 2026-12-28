//! One GUI for each user. The first instance holds a lock file and listens on a local port.
//! A later instance sends its PATH and PATTERN to the first one and exits.
//!
//! The lock file holds the port as text. The first instance opens it for write and lets others
//! only read it. A second open for write fails with a sharing violation. The OS frees the lock
//! when the process ends, so a stale file after a crash is harmless.
//!
//! Message (one for each connection, at most 64 KiB, UTF-8): the path, then the pattern. Each
//! field is a 4-byte little-endian length and the text. An empty field means "not given".
//! The server answers one byte `ACK` when it accepted the message.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const FILE_SHARE_READ: u32 = 1;
const ERROR_SHARING_VIOLATION: i32 = 32;
const MAX_MESSAGE: usize = 64 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(2);
const PORT_WAIT: Duration = Duration::from_secs(2);
const ACK: u8 = 1;

/// What a later instance asks for. A path and a pattern are both optional.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub path: Option<PathBuf>,
    pub pattern: Option<String>,
}

pub enum Acquired {
    First(Guard),
    /// Another instance holds the lock.
    Running,
}

type Wake = Arc<dyn Fn() + Send + Sync>;

/// The lock and the listener of the first instance. Both end when the guard is dropped.
pub struct Guard {
    path: PathBuf,
    file: Option<File>,
    listener: Option<TcpListener>,
    port: u16,
    sender: Option<Sender<Message>>,
    wake: Option<Wake>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// Takes the lock. `Running` when another process holds it.
pub fn acquire(path: &Path) -> io::Result<Acquired> {
    Ok(match take(path)? {
        Some((file, listener, port)) => Acquired::First(Guard {
            path: path.to_path_buf(),
            file: Some(file),
            listener: Some(listener),
            port,
            sender: None,
            wake: None,
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
        }),
        None => Acquired::Running,
    })
}

fn take(path: &Path) -> io::Result<Option<(File, TcpListener, u16)>> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let opened = OpenOptions::new().write(true).create(true).truncate(true).share_mode(FILE_SHARE_READ).open(path);
    let mut file = match opened {
        Ok(file) => file,
        Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => return Ok(None),
        Err(e) => return Err(e),
    };
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    file.write_all(port.to_string().as_bytes())?;
    Ok(Some((file, listener, port)))
}

impl Guard {
    /// Starts the thread that accepts messages. `wake` runs after each message.
    pub fn listen(&mut self, wake: impl Fn() + Send + Sync + 'static) -> Receiver<Message> {
        let (sender, receiver) = mpsc::channel();
        self.sender = Some(sender);
        self.wake = Some(Arc::new(wake));
        self.serve();
        receiver
    }

    fn serve(&mut self) {
        let (Some(listener), Some(sender), Some(wake)) = (self.listener.take(), self.sender.clone(), self.wake.clone())
        else {
            return;
        };
        let stop = self.stop.clone();
        self.thread = Some(std::thread::spawn(move || {
            for stream in listener.incoming() {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(stream) = stream else {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                };
                if let Some(message) = receive(stream) {
                    if sender.send(message).is_err() {
                        break;
                    }
                    wake();
                }
            }
        }));
    }

    /// Frees the lock and the port. It does nothing when already released.
    pub fn release(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            // A connection wakes the thread from `accept`, so that it sees the stop flag.
            let _ = TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, self.port)), IO_TIMEOUT);
            let _ = thread.join();
        }
        self.listener = None;
        self.file = None;
    }

    /// Takes the lock again after `release`.
    pub fn retake(&mut self) -> io::Result<()> {
        let (file, listener, port) = take(&self.path)?.ok_or_else(|| io::Error::other("another instance runs"))?;
        self.file = Some(file);
        self.listener = Some(listener);
        self.port = port;
        self.stop = Arc::new(AtomicBool::new(false));
        self.serve();
        Ok(())
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.release();
    }
}

/// Reads one message. `None` for a bad or too large message. The sender is not trusted.
fn receive(mut stream: TcpStream) -> Option<Message> {
    stream.set_write_timeout(Some(IO_TIMEOUT)).ok()?;
    // One deadline for the whole message: a slow sender must not hold the thread.
    let deadline = Instant::now() + IO_TIMEOUT;
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let left = deadline.checked_duration_since(Instant::now()).filter(|left| !left.is_zero())?;
        stream.set_read_timeout(Some(left)).ok()?;
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => bytes.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
        if bytes.len() > MAX_MESSAGE {
            return None;
        }
    }
    let message = decode(&bytes)?;
    stream.write_all(&[ACK]).ok()?;
    Some(message)
}

fn encode(message: &Message) -> Vec<u8> {
    let path = message.path.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let mut bytes = Vec::new();
    for field in [path.as_str(), message.pattern.as_deref().unwrap_or_default()] {
        bytes.extend_from_slice(&(field.len() as u32).to_le_bytes());
        bytes.extend_from_slice(field.as_bytes());
    }
    bytes
}

fn field(bytes: &[u8]) -> Option<(&str, &[u8])> {
    let (len, rest) = bytes.split_first_chunk::<4>()?;
    let len = u32::from_le_bytes(*len) as usize;
    if rest.len() < len {
        return None;
    }
    let (text, rest) = rest.split_at(len);
    Some((std::str::from_utf8(text).ok()?, rest))
}

fn decode(bytes: &[u8]) -> Option<Message> {
    let (path, rest) = field(bytes)?;
    let (pattern, rest) = field(rest)?;
    if !rest.is_empty() {
        return None;
    }
    Some(Message {
        path: (!path.is_empty()).then(|| PathBuf::from(path)),
        pattern: (!pattern.is_empty()).then(|| pattern.to_string()),
    })
}

/// Sends `message` to the instance that holds the lock file `path`.
pub fn hand_over(path: &Path, message: &Message) -> io::Result<()> {
    let deadline = Instant::now() + PORT_WAIT;
    let port = loop {
        // The file can be empty for a moment after the first instance made it.
        if let Some(port) = std::fs::read_to_string(path).ok().and_then(|t| t.trim().parse::<u16>().ok()) {
            break port;
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "no port in the lock file"));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    send(port, message)
}

fn send(port: u16, message: &Message) -> io::Result<()> {
    let mut stream = TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), IO_TIMEOUT)?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.write_all(&encode(message))?;
    stream.shutdown(std::net::Shutdown::Write)?;
    let mut ack = [0u8; 1];
    stream.read_exact(&mut ack)?;
    if ack[0] == ACK {
        Ok(())
    } else {
        Err(io::Error::other("the running instance did not accept the message"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lock_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lsplus-gui-instance-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("gui.lock")
    }

    fn first(path: &Path) -> Guard {
        match acquire(path).unwrap() {
            Acquired::First(guard) => guard,
            Acquired::Running => panic!("the lock is held"),
        }
    }

    fn msg(path: Option<&str>, pattern: Option<&str>) -> Message {
        Message { path: path.map(PathBuf::from), pattern: pattern.map(String::from) }
    }

    fn recv(rx: &Receiver<Message>) -> Message {
        rx.recv_timeout(Duration::from_secs(5)).unwrap()
    }

    fn cleanup(path: &Path) {
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_second_acquire_reports_running_and_a_dropped_guard_frees_the_lock() {
        let path = lock_path("lock");
        let guard = first(&path);
        assert!(matches!(acquire(&path).unwrap(), Acquired::Running));
        drop(guard);
        let again = first(&path);
        drop(again);
        cleanup(&path);
    }

    #[test]
    fn the_lock_file_holds_the_port() {
        let path = lock_path("port");
        let guard = first(&path);
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.parse::<u16>().unwrap(), guard.port);
        drop(guard);
        cleanup(&path);
    }

    #[test]
    fn messages_arrive_intact() {
        let path = lock_path("messages");
        let mut guard = first(&path);
        let rx = guard.listen(|| {});
        let cases = [
            msg(Some(r"D:\Projetos\My Folder"), Some("hello world")),
            msg(Some(r"D:\Pasta\Ação"), Some("café ✓ 日本")),
            msg(Some(r"D:\Pasta"), None),
            msg(None, Some("only pattern")),
            msg(None, None),
        ];
        for case in cases {
            hand_over(&path, &case).unwrap();
            assert_eq!(recv(&rx), case);
        }
        drop(guard);
        cleanup(&path);
    }

    #[test]
    fn an_empty_pattern_arrives_as_none() {
        let path = lock_path("empty");
        let mut guard = first(&path);
        let rx = guard.listen(|| {});
        hand_over(&path, &Message { path: Some(PathBuf::from(r"D:\x")), pattern: Some(String::new()) }).unwrap();
        assert_eq!(recv(&rx), msg(Some(r"D:\x"), None));
        drop(guard);
        cleanup(&path);
    }

    #[test]
    fn wake_runs_after_a_message() {
        let path = lock_path("wake");
        let mut guard = first(&path);
        let (tx, woken) = mpsc::channel();
        let rx = guard.listen(move || {
            let _ = tx.send(());
        });
        hand_over(&path, &msg(None, None)).unwrap();
        recv(&rx);
        woken.recv_timeout(Duration::from_secs(5)).unwrap();
        drop(guard);
        cleanup(&path);
    }

    #[test]
    fn bad_and_oversized_messages_are_dropped_and_the_next_one_arrives() {
        let path = lock_path("bad");
        let mut guard = first(&path);
        let rx = guard.listen(|| {});
        let mut huge = encode(&msg(Some("x"), None));
        huge.extend(std::iter::repeat_n(b'a', MAX_MESSAGE));
        let bad: Vec<Vec<u8>> = vec![
            b"garbage".to_vec(),
            vec![],
            vec![255, 255, 255, 255, 1],
            [encode(&msg(Some("a"), Some("b"))), vec![0]].concat(),
            [1u8, 0, 0, 0, 0xff, 0, 0, 0, 0].to_vec(),
            huge,
        ];
        for bytes in bad {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, guard.port)).unwrap();
            let _ = stream.write_all(&bytes);
            let _ = stream.shutdown(std::net::Shutdown::Write);
            let mut answer = Vec::new();
            let _ = stream.read_to_end(&mut answer);
            assert!(!answer.contains(&ACK));
        }
        let good = msg(Some(r"D:\ok"), Some("fine"));
        hand_over(&path, &good).unwrap();
        assert_eq!(recv(&rx), good);
        assert!(rx.try_recv().is_err());
        drop(guard);
        cleanup(&path);
    }

    #[test]
    fn a_slow_sender_is_dropped_at_the_deadline_and_the_next_message_arrives() {
        let path = lock_path("slow");
        let mut guard = first(&path);
        let rx = guard.listen(|| {});
        let port = guard.port;
        let slow = std::thread::spawn(move || {
            let start = Instant::now();
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            // One byte each 300 ms. The write fails after the server closed the connection.
            for _ in 0..30 {
                if stream.write_all(&[0]).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(300));
            }
            start.elapsed()
        });
        let elapsed = slow.join().unwrap();
        assert!(elapsed < Duration::from_secs(4), "{elapsed:?}");
        let good = msg(Some(r"D:\ok"), Some("fine"));
        hand_over(&path, &good).unwrap();
        assert_eq!(recv(&rx), good);
        drop(guard);
        cleanup(&path);
    }

    #[test]
    fn a_hand_over_to_a_port_with_no_listener_fails_fast() {
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port();
        let start = Instant::now();
        assert!(send(port, &msg(None, None)).is_err());
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_hand_over_with_no_lock_file_times_out() {
        let path = lock_path("nofile");
        let start = Instant::now();
        assert!(hand_over(&path, &msg(None, None)).is_err());
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn release_frees_the_lock_and_retake_serves_again() {
        let path = lock_path("retake");
        let mut guard = first(&path);
        let rx = guard.listen(|| {});
        guard.release();
        let other = first(&path);
        assert!(guard.retake().is_err());
        drop(other);
        guard.retake().unwrap();
        let good = msg(Some(r"D:\again"), None);
        hand_over(&path, &good).unwrap();
        assert_eq!(recv(&rx), good);
        drop(guard);
        cleanup(&path);
    }
}
