//! Authenticated transport for the dedicated Vitro Network protocol.
//! The encrypted channel is used to request approval. The application must
//! grant membership before assigning an IP or forwarding any packets.

use crate::crypto::{self, HsError, Role};
use crate::internet;
pub use crate::session::Conn;
use crate::transport::Transport;
use std::{io, time::Duration};

const HOST_WAIT: Duration = Duration::from_secs(6);
const CLIENT_WAIT: Duration = Duration::from_secs(12);
const APPROVAL_WAIT: Duration = Duration::from_secs(45);
const WRITE_WAIT: Duration = Duration::from_secs(5);

/// Check the network password before reading the caller's name or prompting the host.
pub fn accept(peer: internet::Peer, verifier: &crypto::Verifier) -> io::Result<Conn> {
    accept_stream(peer, verifier)
}

/// Dial only the VPN protocol. Desktop and LAN codes never fall back to TCP.
pub fn join(code: &str, password: &str, cancel: &crate::client::Cancel) -> io::Result<Conn> {
    join_stream(internet::dial_vpn(code, cancel)?, password)
}

fn accept_stream(mut peer: impl Transport, verifier: &crypto::Verifier) -> io::Result<Conn> {
    peer.read_limit(HOST_WAIT)?;
    peer.write_limit(WRITE_WAIT)?;
    // This confirms only the password exchange. The host approves the join
    // request after the guest can send its identity over the secure channel.
    let keys = crypto::host_handshake(&mut peer, verifier, &mut || true).map_err(auth_error)?;
    peer.read_limit(APPROVAL_WAIT)?;
    peer.secure(&keys, Role::Host)
}

fn join_stream(mut peer: impl Transport, password: &str) -> io::Result<Conn> {
    peer.read_limit(CLIENT_WAIT)?;
    peer.write_limit(WRITE_WAIT)?;
    let keys = crypto::client_handshake(&mut peer, password).map_err(auth_error)?;
    peer.read_limit(APPROVAL_WAIT)?;
    peer.secure(&keys, Role::Client)
}

fn auth_error(err: HsError) -> io::Error {
    use io::ErrorKind;
    match err {
        HsError::Io(e) => e,
        HsError::BadPassword => io::Error::new(ErrorKind::PermissionDenied, "Неверный пароль сети Vitro."),
        HsError::Declined => io::Error::new(ErrorKind::PermissionDenied, "Подключение отклонено."),
        HsError::Locked => io::Error::new(ErrorKind::PermissionDenied, "Слишком много попыток. Повторите позже."),
        HsError::Busy => io::Error::new(ErrorKind::WouldBlock, "Сеть Vitro занята."),
        HsError::Version => io::Error::new(ErrorKind::InvalidData, "Обновите Vitro на обоих компьютерах."),
        HsError::Protocol(_) => io::Error::new(ErrorKind::InvalidData, "Ошибка протокола сети Vitro."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};

    // Exercise the real handshake and secure framing with no relay or adapter.
    fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let guest = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        (listener.accept().unwrap().0, guest)
    }

    #[test]
    fn approval_messages_use_both_halves_of_the_authenticated_channel() {
        let (host, guest) = pair();
        let verifier = crypto::Verifier::from_password("test-network");
        let server = std::thread::spawn(move || {
            let mut conn = accept_stream(host, &verifier).unwrap();
            assert_eq!(conn.reader.recv_limited(32).unwrap(), b"guest");
            conn.writer.send(b"approved").unwrap();
        });
        let mut conn = join_stream(guest, "test-network").unwrap();
        conn.writer.send(b"guest").unwrap();
        assert_eq!(conn.reader.recv_limited(32).unwrap(), b"approved");
        server.join().unwrap();
    }

    #[test]
    fn wrong_password_returns_no_channel_to_either_side() {
        let (host, guest) = pair();
        let verifier = crypto::Verifier::from_password("test-network");
        let server = std::thread::spawn(move || accept_stream(host, &verifier).err().unwrap().kind());
        assert_eq!(join_stream(guest, "incorrect").err().unwrap().kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(server.join().unwrap(), io::ErrorKind::PermissionDenied);
    }
}
