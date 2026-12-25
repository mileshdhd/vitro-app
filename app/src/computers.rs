//! Where the list of the computers that connected before is kept. Only the
//! interactive program has one: the helper of the Windows service has nobody
//! who could say "always".
use crate::config::{unhex, Settings};
use crate::{platform, protected};
use std::path::Path;
use std::sync::Arc;
use vitro_core::devices::Book;

const FILE: &str = "computers.v1";

/// The list of this installation. `None` where it could not be protected.
pub fn open(dir: &Path, s: &Settings) -> Option<Arc<Book>> {
    if !platform::can_protect() || unhex::<16>(&s.owner).is_none() {
        return None;
    }
    let file = dir.join(FILE);
    // Another installation of the same person starts with a list of its own.
    let head = format!("vitro.computers.1/{}\n", s.owner);
    let kept = protected::read(&file).and_then(|text| text.strip_prefix(&head).map(str::to_owned));
    let save = move |list: &[u8]| std::str::from_utf8(list).is_ok_and(|list| protected::write(&file, &format!("{head}{list}")));
    Some(Arc::new(Book::open(kept.as_ref().map(|k| k.as_bytes()), Box::new(save))))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    use vitro_core::client::{connect_introduced, Introduction, ServerSettings};
    use vitro_core::code::Target;
    use vitro_core::crypto::DeviceKey;
    use vitro_core::hostsvc::{HostEvent, HostState};

    /// The whole way with the real store: a computer connects, the person
    /// says "always", the program starts again, access is taken back.
    #[test]
    fn a_computer_that_was_always_allowed_stays_so_after_a_restart() {
        let mut s = Settings::default();
        let dir = std::env::temp_dir().join(format!("vitro-test-computers-{}", s.owner));
        std::fs::create_dir(&dir).unwrap();
        s.set_permanent("Always the same password");
        let me = DeviceKey::from_seed(&[7; 32]);
        // One run of the program: how the caller got in, and what was asked.
        let run = |always: bool| {
            let events = Arc::new(Mutex::new(Vec::new()));
            let log = events.clone();
            let host = HostState::new("HOST".into(), Box::new(|| {}), Box::new(|_| {}), Box::new(move |e| log.lock().unwrap().push(e)));
            host.ask_before.store(true, Ordering::SeqCst);
            host.set_permanent(s.permanent_access());
            host.enable_book(open(&dir, &s).unwrap());
            let socket = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let port = socket.local_addr().unwrap().port();
            let served = host.clone();
            let door = std::thread::spawn(move || {
                let (stream, from) = socket.accept().unwrap();
                let platform: Arc<dyn vitro_core::hostsvc::Platform> = Arc::new(platform::Native::new(false));
                vitro_core::hostsvc::serve_connection(stream, from.ip(), false, &served, &platform);
            });
            let me = me.clone();
            let caller = std::thread::spawn(move || {
                let target = Target::Address("127.0.0.1".into(), port);
                let me = Introduction { key: &me, name: "GUEST" };
                connect_introduced(&target, "Always the same password", &ServerSettings::default(), me).is_ok()
            });
            let until = Instant::now() + Duration::from_secs(20);
            let mut asked = false;
            while !caller.is_finished() && Instant::now() < until {
                if let Some(q) = host.question() {
                    asked = true;
                    assert!(q.lasting && q.computer.as_ref().is_some_and(|c| c.name == "GUEST"));
                    if always {
                        host.approve_device(q.id);
                    } else {
                        host.answer_ask(q.id, false);
                    }
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            let entered = caller.join().unwrap();
            host.stop_session();
            door.join().unwrap();
            let told = events.lock().unwrap().iter().any(|e| matches!(e, HostEvent::Trusted { name, .. } if name == "GUEST"));
            (asked, entered, told)
        };
        assert_eq!(run(true), (true, true, true), "asked once");
        assert_eq!(run(false), (false, true, false), "never again");
        let text = std::fs::read_to_string(dir.join(FILE)).unwrap();
        assert!(!text.contains("GUEST"), "the list is not readable for others");
        // Another installation does not take the list over.
        let other = Settings { owner: Settings::default().owner, ..s.clone() };
        assert!(open(&dir, &other).unwrap().list().is_empty());
        let host = HostState::new("HOST".into(), Box::new(|| {}), Box::new(|_| {}), Box::new(|_| {}));
        host.enable_book(open(&dir, &s).unwrap());
        assert!(host.revoke_computer(&me.public(), false));
        assert_eq!(run(false), (true, false, false), "asked again after access was taken back");
        std::fs::write(dir.join(FILE), "something else").unwrap();
        assert!(open(&dir, &s).unwrap().list().is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
