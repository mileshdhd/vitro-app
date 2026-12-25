//! Byte streams used by the existing password check and session protocol.
use crate::crypto::{Keys, Role};
use crate::session::{secure_tcp, Conn};
use polling::{Event, Events, Poller};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

pub(crate) trait Transport: Read + Write + Sized {
    fn read_limit(&mut self, wait: Duration) -> io::Result<()>;
    fn write_limit(&mut self, wait: Duration) -> io::Result<()>;
    fn secure(self, keys: &Keys, role: Role) -> io::Result<Conn>;
}

impl Transport for TcpStream {
    fn read_limit(&mut self, wait: Duration) -> io::Result<()> {
        self.set_read_timeout(Some(wait))
    }
    fn write_limit(&mut self, wait: Duration) -> io::Result<()> {
        self.set_write_timeout(Some(wait))
    }
    fn secure(self, keys: &Keys, role: Role) -> io::Result<Conn> {
        secure_tcp(self, keys, role)
    }
}

/// Wake on a new connection instead of adding a 40–100 ms polling delay.
/// The timeout bounds shutdown latency, not the time to accept a call.
pub(crate) struct AcceptWait<'a> {
    listener: &'a TcpListener,
    poller: Option<Poller>,
    events: Events,
}

impl<'a> AcceptWait<'a> {
    pub fn new(listener: &'a TcpListener) -> Self {
        let poller = Poller::new().ok().filter(|p| {
            // SAFETY: we borrow the socket until we deregister it in Drop.
            unsafe { p.add(listener, Event::readable(1)).is_ok() }
        });
        Self { listener, poller, events: Events::new() }
    }

    pub fn wait(&mut self) {
        if let Some(poll) = &self.poller {
            self.events.clear();
            if poll.wait(&mut self.events, Some(Duration::from_millis(100))).is_ok() {
                if self.events.is_empty() || poll.modify(self.listener, Event::readable(1)).is_ok() {
                    return;
                }
            }
            let _ = poll.delete(self.listener);
            self.poller = None;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

impl Drop for AcceptWait<'_> {
    fn drop(&mut self) {
        if let Some(poll) = &self.poller {
            let _ = poll.delete(self.listener);
        }
    }
}
