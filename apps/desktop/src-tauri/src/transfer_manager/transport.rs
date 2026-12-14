use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub const STREAM_IO_TIMEOUT: Duration = Duration::from_secs(15);
// The receiver offers 60 seconds for a decision. Include transport margin.
pub const APPROVAL_TIMEOUT: Duration = Duration::from_secs(65);

/// Interrupt blocking socket reads/writes when this session is cancelled.
/// This thread never reads the socket; the transfer retains its single reader.
pub struct SocketCancellation {
    finished: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl SocketCancellation {
    pub fn new(stream: &TcpStream, cancelled: Arc<AtomicBool>) -> Result<Self, String> {
        let socket = stream.try_clone().map_err(|e| e.to_string())?;
        let finished = Arc::new(AtomicBool::new(false));
        let done = finished.clone();
        let worker = thread::spawn(move || {
            while !done.load(Ordering::Acquire) {
                if cancelled.load(Ordering::Relaxed) {
                    let _ = socket.shutdown(Shutdown::Both);
                    break;
                }
                thread::park_timeout(Duration::from_millis(100));
            }
        });
        Ok(Self {
            finished,
            worker: Some(worker),
        })
    }
}

impl Drop for SocketCancellation {
    fn drop(&mut self) {
        self.finished.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpListener;

    #[test]
    fn approval_wait_outlasts_receiver_prompt() {
        assert!(APPROVAL_TIMEOUT > Duration::from_secs(60));
        assert!(STREAM_IO_TIMEOUT < APPROVAL_TIMEOUT);
    }

    #[test]
    fn cancellation_interrupts_a_blocked_read() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (_peer, _) = listener.accept().unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let cancelled = Arc::new(AtomicBool::new(false));
        let _guard = SocketCancellation::new(&client, cancelled.clone()).unwrap();
        let begin = std::time::Instant::now();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            cancelled.store(true, Ordering::Relaxed);
        });
        let mut byte = [0];
        assert!(client.read(&mut byte).map(|n| n == 0).unwrap_or(true));
        assert!(begin.elapsed() < Duration::from_secs(2));
    }
}
