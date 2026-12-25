//! Password-authenticated key exchange (SPAKE2) and the encrypted channel
//! (ChaCha20-Poly1305) that carries a session.
//!
//! The password never travels over the network, and a listener (a relay
//! server included) cannot test password guesses offline: every guess costs
//! one connection to the host, and the host counts them.
//!
//! The host does not keep the password, nor anything that could be used in
//! its place: it keeps a verifier. Besides the key exchange the viewer signs
//! the conversation with a key that only the password yields; the host knows
//! the public half. Whoever copies the host's settings file can therefore
//! not connect with what is in it. (They can still try passwords against it
//! at their own pace, which is why a permanent password should be long.)
//!
//! The signature travels hidden under a key from the exchange. Sent openly,
//! it would hand every listener exactly the offline test the exchange
//! exists to prevent: sign with the key of a guessed password, compare.
use crate::wire::{bad, read_frame, write_frame, Rd, Wr, MAX_CONTROL, MAX_SESSION};
use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce, Tag};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use hkdf::Hkdf;
use rand::RngCore;
use sha2::{Digest, Sha256};
use spake2::{Ed25519Group, Identity, Password, Spake2};
use std::io::{self, Read, Write};
use subtle::ConstantTimeEq;

pub const MAGIC: &[u8; 4] = b"VTR1";
pub const VERSION: u16 = 2;
// The direction is part of the authenticated hello. A legacy receiver
// cannot mistake a request to share a screen for permission to control it.
const ROOM_MAGIC: &[u8; 4] = b"VTM2";
const DEVICE_MAGIC: &[u8; 4] = b"VTD1";
const SHARE_MAGIC: &[u8; 4] = b"VTS1";
/// PBKDF2 rounds used to stretch a new password.
pub const KDF_ITERS: u32 = 200_000;
/// The range of rounds a viewer accepts from a host.
const ITERS_RANGE: std::ops::RangeInclusive<u32> = 1_000..=2_000_000;

pub const ST_OK: u8 = 0;
pub const ST_BUSY: u8 = 1;
pub const ST_LOCKED: u8 = 2;
pub const ST_BAD_PASSWORD: u8 = 3;
pub const ST_VERSION: u8 = 4;
pub const ST_DECLINED: u8 = 5;

#[derive(Debug)]
pub enum HsError {
    Io(io::Error),
    /// The password did not match (or the other side is not who it claims).
    BadPassword,
    /// The host already has a session.
    Busy,
    /// Too many wrong passwords: the host refuses connections for a while.
    Locked,
    /// The two programs speak different protocol versions.
    Version,
    /// The person at the host declined the connection.
    Declined,
    Protocol(&'static str),
}

impl From<io::Error> for HsError {
    fn from(e: io::Error) -> Self {
        HsError::Io(e)
    }
}

impl std::fmt::Display for HsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HsError::Io(e) => write!(f, "network error: {e}"),
            HsError::BadPassword => write!(f, "wrong password"),
            HsError::Busy => write!(f, "host is busy"),
            HsError::Locked => write!(f, "host is locked after wrong passwords"),
            HsError::Version => write!(f, "incompatible versions"),
            HsError::Declined => write!(f, "declined"),
            HsError::Protocol(s) => write!(f, "protocol error: {s}"),
        }
    }
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    rand::rngs::OsRng.fill_bytes(&mut b);
    b
}

/// Stretches a password. Everything else is derived from this value, and it
/// is never stored.
pub fn master_key(password: &str, salt: &[u8; 16], iters: u32) -> [u8; 32] {
    let mut full_salt = Vec::with_capacity(22);
    full_salt.extend_from_slice(b"vitro\0");
    full_salt.extend_from_slice(salt);
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(password.as_bytes(), &full_salt, iters, &mut out);
    out
}

/// The two values a password yields: the secret for the key exchange and
/// the seed of the signing key.
fn expand(master: &[u8; 32]) -> ([u8; 32], [u8; 32]) {
    let hk = Hkdf::<Sha256>::new(Some(b"vitro password v2"), master);
    let (mut w0, mut seed) = ([0u8; 32], [0u8; 32]);
    hk.expand(b"key exchange", &mut w0).expect("hkdf");
    hk.expand(b"signing key", &mut seed).expect("hkdf");
    (w0, seed)
}

/// What a host keeps about a password: enough to check it, not enough to
/// pass the check.
#[derive(Clone, PartialEq, Eq)]
pub struct Verifier {
    pub salt: [u8; 16],
    pub iters: u32,
    /// The key-exchange secret.
    pub w0: [u8; 32],
    /// The public half of the viewer's signing key.
    pub pk: [u8; 32],
}

impl Verifier {
    pub fn from_password(password: &str) -> Verifier {
        let salt = random_bytes::<16>();
        Verifier::from_master(salt, KDF_ITERS, &master_key(password, &salt, KDF_ITERS))
    }

    /// From an already stretched password (how version 0.1 stored it).
    pub fn from_master(salt: [u8; 16], iters: u32, master: &[u8; 32]) -> Verifier {
        let (w0, seed) = expand(master);
        Verifier { salt, iters, w0, pk: SigningKey::from_bytes(&seed).verifying_key().to_bytes() }
    }

    /// A verifier nobody can satisfy (used before a password is set).
    pub fn closed() -> Verifier {
        Verifier {
            salt: random_bytes(),
            iters: KDF_ITERS,
            w0: random_bytes(),
            pk: SigningKey::from_bytes(&random_bytes()).verifying_key().to_bytes(),
        }
    }
}

/// What the viewer signs: the whole conversation so far and its own proof of
/// the shared key.
fn proof_text(transcript: &[u8], mac_c: &[u8; 32]) -> Vec<u8> {
    let mut m = Vec::with_capacity(96);
    m.extend_from_slice(b"vitro viewer proof v2");
    m.extend_from_slice(transcript);
    m.extend_from_slice(mac_c);
    m
}

pub struct Keys {
    c2h: [u8; 32],
    h2c: [u8; 32],
    mac_c: [u8; 32],
    mac_h: [u8; 32],
    /// Hides the viewer's signature on its way to the host.
    mask: [u8; 64],
}

impl Keys {
    fn derive(shared: &[u8], transcript: &[u8]) -> Keys {
        let hk = Hkdf::<Sha256>::new(Some(transcript), shared);
        let mut k = Keys { c2h: [0; 32], h2c: [0; 32], mac_c: [0; 32], mac_h: [0; 32], mask: [0; 64] };
        hk.expand(b"vitro c2h", &mut k.c2h).expect("hkdf");
        hk.expand(b"vitro h2c", &mut k.h2c).expect("hkdf");
        hk.expand(b"vitro confirm c", &mut k.mac_c).expect("hkdf");
        hk.expand(b"vitro confirm h", &mut k.mac_h).expect("hkdf");
        hk.expand(b"vitro proof mask", &mut k.mask).expect("hkdf");
        k
    }

    /// Bind the device proof to the authenticated, fresh password session
    /// and the intended operation. mac_h is the public host confirmation.
    pub(crate) fn device_challenge(&self, public: &[u8; 65], enroll: bool) -> [u8; 32] {
        Sha256::new()
            .chain_update(b"Vitro Android device proof v1")
            .chain_update(self.mac_h)
            .chain_update([u8::from(enroll)])
            .chain_update(public)
            .finalize()
            .into()
    }

    /// Hides or uncovers a signature (the same operation both ways).
    fn masked(&self, signature: &[u8; 64]) -> [u8; 64] {
        std::array::from_fn(|i| signature[i] ^ self.mask[i])
    }
}

fn status_error(status: u8) -> HsError {
    match status {
        ST_BUSY => HsError::Busy,
        ST_LOCKED => HsError::Locked,
        ST_BAD_PASSWORD => HsError::BadPassword,
        ST_VERSION => HsError::Version,
        ST_DECLINED => HsError::Declined,
        _ => HsError::Protocol("unknown status"),
    }
}

/// The side that wants to control the other computer.
pub fn client_handshake<S: Read + Write>(s: &mut S, password: &str) -> Result<Keys, HsError> {
    client_handshake_with(s, MAGIC, &mut |salt, iters| expand(&master_key(password, salt, iters)))
}

pub(crate) fn device_handshake<S: Read + Write>(s: &mut S, password: &str) -> Result<Keys, HsError> {
    client_handshake_with(s, DEVICE_MAGIC, &mut |salt, iters| expand(&master_key(password, salt, iters)))
}

pub(crate) fn room_handshake<S: Read + Write>(s: &mut S, password: &str) -> Result<Keys, HsError> {
    client_handshake_with(s, ROOM_MAGIC, &mut |salt, iters| expand(&master_key(password, salt, iters)))
}

pub(crate) fn sharing_handshake<S: Read + Write>(s: &mut S, password: &str) -> Result<Keys, HsError> {
    client_handshake_with(s, SHARE_MAGIC, &mut |salt, iters| expand(&master_key(password, salt, iters)))
}

/// The same with the two secrets supplied by the caller (`secrets` gets the
/// host's salt and number of rounds).
fn client_handshake_with<S: Read + Write>(
    s: &mut S,
    magic: &[u8; 4],
    secrets: &mut dyn FnMut(&[u8; 16], u32) -> ([u8; 32], [u8; 32]),
) -> Result<Keys, HsError> {
    let mut transcript = Sha256::new();
    let mut hello = Wr::default();
    hello.raw(magic).u16(VERSION);
    write_frame(s, &hello.0)?;
    transcript.update(&hello.0);

    let reply = read_frame(s, MAX_CONTROL)?;
    transcript.update(&reply);
    let mut rd = Rd::new(&reply);
    let status = rd.u8()?;
    if status != ST_OK {
        return Err(status_error(status));
    }
    let salt: [u8; 16] = rd.array()?;
    let iters = rd.u32()?;
    if !ITERS_RANGE.contains(&iters) {
        return Err(HsError::Protocol("unreasonable KDF cost"));
    }
    let (w0, seed) = secrets(&salt, iters);

    let (state, msg_a) = Spake2::<Ed25519Group>::start_a(&Password::new(w0), &Identity::new(b"vitro-client"), &Identity::new(b"vitro-host"));
    write_frame(s, &msg_a)?;
    transcript.update(&msg_a);
    let msg_b = read_frame(s, MAX_CONTROL)?;
    transcript.update(&msg_b);
    let shared = state.finish(&msg_b).map_err(|_| HsError::Protocol("bad key exchange message"))?;
    let transcript = transcript.finalize();
    let keys = Keys::derive(&shared, &transcript);

    let signature = SigningKey::from_bytes(&seed).sign(&proof_text(&transcript, &keys.mac_c));
    let mut proof = Wr::default();
    proof.raw(&keys.mac_c).raw(&keys.masked(&signature.to_bytes()));
    write_frame(s, &proof.0)?;
    let fin = read_frame(s, MAX_CONTROL)?;
    if fin.is_empty() {
        return Err(HsError::Protocol("empty reply"));
    }
    if fin[0] != ST_OK {
        return Err(status_error(fin[0]));
    }
    if fin.len() != 33 || !bool::from(fin[1..].ct_eq(&keys.mac_h)) {
        return Err(HsError::BadPassword);
    }
    Ok(keys)
}

/// Host side, used when the host will not take the connection at all.
pub fn host_reject<S: Read + Write>(s: &mut S, status: u8) -> io::Result<()> {
    let _ = read_frame(s, HELLO_LEN)?;
    write_frame(s, &[status])
}

/// What a caller sends before the password is proved has known sizes; a
/// host reads no more than that from a stranger.
const HELLO_LEN: usize = 6;
const KEY_MESSAGE_LEN: usize = 33;
const PROOF_LEN: usize = 96;

/// Host side. `confirm` is asked after the password proved right and may
/// still turn the connection down (the person at the host said no).
pub fn host_handshake<S: Read + Write>(s: &mut S, v: &Verifier, confirm: &mut dyn FnMut() -> bool) -> Result<Keys, HsError> {
    accept_handshake(s, v, &mut |sharing| !sharing && confirm())
}

pub(crate) fn accept_handshake<S: Read + Write>(s: &mut S, v: &Verifier, confirm: &mut dyn FnMut(bool) -> bool) -> Result<Keys, HsError> {
    accept_mode(s, v, false, &mut |sharing, device| !device && confirm(sharing))
}

// A browser room and a desktop are different protocol purposes. Both
// sides bind the chosen purpose to the existing authenticated handshake.
pub(crate) fn accept_mode<S: Read + Write>(
    s: &mut S,
    v: &Verifier,
    room: bool,
    confirm: &mut dyn FnMut(bool, bool) -> bool,
) -> Result<Keys, HsError> {
    let mut transcript = Sha256::new();
    let hello = read_frame(s, HELLO_LEN)?;
    let sharing = hello.starts_with(SHARE_MAGIC);
    let meeting = hello.starts_with(ROOM_MAGIC);
    let device = hello.starts_with(DEVICE_MAGIC);
    if hello.len() != HELLO_LEN || (!meeting && !sharing && !device && &hello[..4] != MAGIC) {
        return Err(HsError::Protocol("not a Vitro client"));
    }
    if meeting != room || u16::from_le_bytes([hello[4], hello[5]]) != VERSION {
        write_frame(s, &[ST_VERSION])?;
        return Err(HsError::Version);
    }
    transcript.update(&hello);

    let mut reply = Wr::default();
    reply.u8(ST_OK).raw(&v.salt).u32(v.iters);
    write_frame(s, &reply.0)?;
    transcript.update(&reply.0);

    let msg_a = read_frame(s, KEY_MESSAGE_LEN)?;
    transcript.update(&msg_a);
    let (state, msg_b) = Spake2::<Ed25519Group>::start_b(&Password::new(v.w0), &Identity::new(b"vitro-client"), &Identity::new(b"vitro-host"));
    write_frame(s, &msg_b)?;
    transcript.update(&msg_b);
    // From here on every failure counts as a wrong password: the other side
    // has seen our key-exchange message and must not get free guesses.
    let shared = state.finish(&msg_a).map_err(|_| HsError::BadPassword)?;
    let transcript = transcript.finalize();
    let keys = Keys::derive(&shared, &transcript);

    let proof = read_frame(s, PROOF_LEN).map_err(|_| HsError::BadPassword)?;
    let signed = proof.len() == PROOF_LEN
        && bool::from(proof[..32].ct_eq(&keys.mac_c))
        && VerifyingKey::from_bytes(&v.pk).is_ok_and(|pk| {
            let signature = Signature::from_bytes(&keys.masked(proof[32..].try_into().expect("64 bytes")));
            pk.verify_strict(&proof_text(&transcript, &keys.mac_c), &signature).is_ok()
        });
    if !signed {
        let _ = write_frame(s, &[ST_BAD_PASSWORD]);
        return Err(HsError::BadPassword);
    }
    if !confirm(sharing, device) {
        let _ = write_frame(s, &[ST_DECLINED]);
        return Err(HsError::Declined);
    }
    let mut fin = Wr::default();
    fin.u8(ST_OK).raw(&keys.mac_h);
    write_frame(s, &fin.0)?;
    Ok(keys)
}

fn nonce(n: u64) -> [u8; 12] {
    let mut b = [0u8; 12];
    b[4..].copy_from_slice(&n.to_le_bytes());
    b
}

pub struct SecureWriter {
    w: Box<dyn Write + Send>,
    cipher: ChaCha20Poly1305,
    n: u64,
    /// Bytes written to the network so far (for the speed read-out).
    pub sent: u64,
}

impl SecureWriter {
    pub fn send(&mut self, plain: &[u8]) -> io::Result<()> {
        let mut buf = Vec::with_capacity(plain.len() + 20);
        buf.extend_from_slice(&((plain.len() + 16) as u32).to_le_bytes());
        buf.extend_from_slice(plain);
        let n = nonce(self.n);
        self.n += 1;
        let tag = self.cipher.encrypt_in_place_detached(Nonce::from_slice(&n), b"", &mut buf[4..]).map_err(|_| bad("encryption failed"))?;
        buf.extend_from_slice(&tag);
        self.sent += buf.len() as u64;
        self.w.write_all(&buf)?;
        self.w.flush()
    }
}

pub struct SecureReader {
    r: Box<dyn Read + Send>,
    cipher: ChaCha20Poly1305,
    n: u64,
    pub received: u64,
}

impl SecureReader {
    pub fn recv(&mut self) -> io::Result<Vec<u8>> {
        self.recv_limited(MAX_SESSION)
    }

    /// Apply a tighter per-packet bound before allocating the encrypted payload.
    /// The limit includes the authentication tag.
    pub fn recv_limited(&mut self, limit: usize) -> io::Result<Vec<u8>> {
        let mut buf = read_frame(&mut *self.r, limit.min(MAX_SESSION))?;
        if buf.len() < 16 {
            return Err(bad("short encrypted frame"));
        }
        self.received += buf.len() as u64 + 4;
        let split = buf.len() - 16;
        let tag = Tag::clone_from_slice(&buf[split..]);
        buf.truncate(split);
        let n = nonce(self.n);
        self.n += 1;
        self.cipher.decrypt_in_place_detached(Nonce::from_slice(&n), b"", &mut buf, &tag).map_err(|_| bad("decryption failed"))?;
        Ok(buf)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Client,
    Host,
}

/// Builds the two halves of the encrypted channel after a handshake.
pub fn channel(keys: &Keys, role: Role, r: Box<dyn Read + Send>, w: Box<dyn Write + Send>) -> (SecureReader, SecureWriter) {
    let (rk, wk) = match role {
        Role::Client => (&keys.h2c, &keys.c2h),
        Role::Host => (&keys.c2h, &keys.h2c),
    };
    (
        SecureReader { r, cipher: ChaCha20Poly1305::new(Key::from_slice(rk)), n: 0, received: 0 },
        SecureWriter { w, cipher: ChaCha20Poly1305::new(Key::from_slice(wk)), n: 0, sent: 0 },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};

    fn pair() -> (TcpStream, TcpStream) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let a = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (b, _) = l.accept().unwrap();
        (a, b)
    }

    /// A verifier made with few rounds, so that the tests are quick.
    fn verifier(password: &str) -> Verifier {
        let salt = random_bytes::<16>();
        Verifier::from_master(salt, 1000, &master_key(password, &salt, 1000))
    }

    fn run(host_pw: &str, client_pw: &str) -> (Result<Keys, HsError>, Result<Keys, HsError>) {
        let (mut c, mut h) = pair();
        let v = verifier(host_pw);
        let t = std::thread::spawn(move || host_handshake(&mut h, &v, &mut || true).map(|k| (k, h)));
        let ck = client_handshake(&mut c, client_pw);
        let hk = t.join().unwrap();
        match (ck, hk) {
            (Ok(ck), Ok((hk, h))) => {
                let (mut cr, mut cw) = channel(&ck, Role::Client, Box::new(c.try_clone().unwrap()), Box::new(c));
                let (mut hr, mut hw) = channel(&hk, Role::Host, Box::new(h.try_clone().unwrap()), Box::new(h));
                cw.send(b"hello host").unwrap();
                assert_eq!(hr.recv().unwrap(), b"hello host");
                let big = vec![7u8; 3_000_000];
                hw.send(&big).unwrap();
                assert_eq!(cr.recv().unwrap(), big);
                cw.send(b"").unwrap();
                assert_eq!(hr.recv().unwrap(), b"");
                (Ok(ck), Ok(hk))
            }
            (c, h) => (c, h.map(|x| x.0)),
        }
    }

    #[test]
    fn right_password_connects() {
        let (c, h) = run("k7m2x9", "k7m2x9");
        assert!(c.is_ok() && h.is_ok());
    }

    #[test]
    fn wrong_password_is_refused_on_both_sides() {
        let (c, h) = run("k7m2x9", "k7m2x8");
        assert!(matches!(c, Err(HsError::BadPassword)));
        assert!(matches!(h, Err(HsError::BadPassword)));
    }

    #[test]
    fn what_the_host_stores_is_not_enough_to_connect() {
        // Someone copied the host's settings file: they hold the verifier,
        // not the password. The key exchange alone would let them through;
        // the signature does not.
        let v = verifier("long permanent password");
        let stolen = v.clone();
        let (mut c, mut h) = pair();
        let t = std::thread::spawn(move || host_handshake(&mut h, &v, &mut || panic!("must not get as far as asking")));
        let thief = client_handshake_with(&mut c, MAGIC, &mut |_, _| (stolen.w0, random_bytes()));
        assert!(matches!(thief, Err(HsError::BadPassword)));
        assert!(matches!(t.join().unwrap(), Err(HsError::BadPassword)));
        // Nothing in the verifier is the signing key itself.
        let (w0, seed) = expand(&master_key("long permanent password", &stolen.salt, stolen.iters));
        assert_eq!(w0, stolen.w0);
        assert_ne!(seed, stolen.pk);
        assert_eq!(SigningKey::from_bytes(&seed).verifying_key().to_bytes(), stolen.pk);
    }

    #[test]
    fn a_listener_cannot_test_password_guesses_against_what_it_hears() {
        // Whoever stands between the two (a relay server, a provider) hears
        // every byte of the handshake. If the signature went out openly, a
        // guessed password could be checked against it at leisure: derive
        // its key, verify. It must not verify.
        let password = "k7m2x9";
        let v = verifier(password);
        let host_v = v.clone();
        let (mut c, mut tap_c) = pair();
        let (mut tap_h, mut h) = pair();
        let host = std::thread::spawn(move || host_handshake(&mut h, &host_v, &mut || true).is_ok());
        let client = std::thread::spawn(move || client_handshake(&mut c, password).is_ok());
        // The listener passes the five frames on and keeps a copy.
        let mut heard = Vec::new();
        for i in 0..5 {
            let (from, to) = if i % 2 == 0 { (&mut tap_c, &mut tap_h) } else { (&mut tap_h, &mut tap_c) };
            let frame = read_frame(from, MAX_CONTROL).unwrap();
            write_frame(to, &frame).unwrap();
            heard.push(frame);
        }
        let fin = read_frame(&mut tap_h, MAX_CONTROL).unwrap();
        write_frame(&mut tap_c, &fin).unwrap();
        assert!(host.join().unwrap() && client.join().unwrap());

        // heard: hello, reply (salt, rounds), key-exchange message of the
        // viewer, that of the host, the proof.
        let mut transcript = Sha256::new();
        for frame in &heard[..4] {
            transcript.update(frame);
        }
        let transcript = transcript.finalize();
        let proof = &heard[4];
        assert_eq!(proof.len(), 96);
        let mac_c: [u8; 32] = proof[..32].try_into().unwrap();
        let on_the_wire = Signature::from_bytes(proof[32..].try_into().unwrap());
        // The right password, guessed: its public key is the verifier's.
        let guessed = VerifyingKey::from_bytes(&v.pk).unwrap();
        assert!(guessed.verify_strict(&proof_text(&transcript, &mac_c), &on_the_wire).is_err(), "the signature can be checked by a listener");
    }

    #[test]
    fn a_password_stored_by_version_0_1_still_works() {
        // 0.1 kept PBKDF2(password); the verifier is made from that value.
        let salt = [3u8; 16];
        let old_secret = master_key("старый пароль", &salt, 1000);
        let v = Verifier::from_master(salt, 1000, &old_secret);
        let (mut c, mut h) = pair();
        let t = std::thread::spawn(move || host_handshake(&mut h, &v, &mut || true).is_ok());
        assert!(client_handshake(&mut c, "старый пароль").is_ok());
        assert!(t.join().unwrap());
    }

    #[test]
    fn an_older_program_is_told_about_the_version() {
        let (mut c, mut h) = pair();
        let v = verifier("pw");
        let t = std::thread::spawn(move || host_handshake(&mut h, &v, &mut || true));
        let mut hello = Wr::default();
        hello.raw(MAGIC).u16(1);
        write_frame(&mut c, &hello.0).unwrap();
        assert_eq!(read_frame(&mut c, MAX_CONTROL).unwrap(), [ST_VERSION]);
        assert!(matches!(t.join().unwrap(), Err(HsError::Version)));
    }

    #[test]
    fn tampered_frame_is_rejected() {
        let (c, h) = pair();
        let keys = Keys::derive(b"shared", b"transcript");
        let (_, mut w) = channel(&keys, Role::Client, Box::new(c.try_clone().unwrap()), Box::new(c));
        // A reader with the wrong direction key must fail to decrypt.
        let (mut r, _) = channel(&keys, Role::Client, Box::new(h.try_clone().unwrap()), Box::new(h));
        w.send(b"data").unwrap();
        assert!(r.recv().is_err());
    }

    #[test]
    fn declined_by_host() {
        let (mut c, mut h) = pair();
        let v = verifier("pw");
        let t = std::thread::spawn(move || host_handshake(&mut h, &v, &mut || false));
        assert!(matches!(client_handshake(&mut c, "pw"), Err(HsError::Declined)));
        assert!(matches!(t.join().unwrap(), Err(HsError::Declined)));
    }
}
