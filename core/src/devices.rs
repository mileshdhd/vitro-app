//! The computers that connected before, and which of them come in without a
//! question. For that a computer needs the permanent password and a key
//! that never leaves it, and the person here must have said "always" once.
use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// The public key a computer is known by.
pub type Key = [u8; 32];

/// Computers in the list. Trusted ones are never dropped from it.
const MOST: usize = 32;
/// Characters of a name.
pub const NAME: usize = 40;
/// Rounds of the hash behind the code of a computer.
const STRETCH: u32 = 50_000;

/// What a computer shows of itself when it connects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    pub key: Key,
    /// The name it gives itself: a help for the eye, not a proof.
    pub name: String,
}

/// A computer in the list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Known {
    pub key: Key,
    pub name: String,
    /// The address it last came from.
    pub from: String,
    /// When it was last here, in seconds since 1970.
    pub last: u64,
    /// It comes in without a question.
    pub trusted: bool,
}

/// Keeps the list where others cannot read or change it. False if that failed.
type Save = Box<dyn Fn(&[u8]) -> bool + Send + Sync>;

/// The list. Every change is saved at once.
pub struct Book {
    list: Mutex<Vec<Known>>,
    save: Save,
}

pub(crate) fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// A short code for a key, for two people to compare. It is short enough to
/// be read out, so somebody could look for another key with the same code:
/// that is why each try costs many rounds. The program itself works a code
/// out only once.
pub fn card_code(key: &Key) -> String {
    static DONE: Mutex<Vec<(Key, String)>> = Mutex::new(Vec::new());
    let mut done = DONE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, code)) = done.iter().find(|(k, _)| k == key) {
        return code.clone();
    }
    let mut hash = [0; 5];
    pbkdf2::pbkdf2_hmac::<sha2::Sha256>(key, b"vitro computer", STRETCH, &mut hash);
    let mut code: String = hash.iter().map(|b| format!("{b:02X}")).collect();
    code.insert(5, '-');
    if done.len() >= 4 * MOST {
        done.clear();
    }
    done.push((*key, code.clone()));
    code
}

impl Book {
    /// `kept` is what `save` was given last.
    pub fn open(kept: Option<&[u8]>, save: Save) -> Book {
        let list = kept.and_then(|k| serde_json::from_slice(k).ok()).unwrap_or_default();
        Book { list: Mutex::new(list), save }
    }

    /// Changes the list and saves it. What gives access counts only if it
    /// could be saved; what takes access back counts in any case. False if
    /// it was not saved or `f` found nothing to change.
    fn change(&self, gives: bool, f: impl FnOnce(&mut Vec<Known>) -> bool) -> bool {
        let mut list = self.list.lock().unwrap_or_else(|e| e.into_inner());
        let mut new = list.clone();
        if !f(&mut new) {
            return false;
        }
        let saved = serde_json::to_vec(&new).is_ok_and(|bytes| (self.save)(&bytes));
        if saved || !gives {
            *list = new;
        }
        saved
    }

    /// The computers that connected before, the latest first.
    pub fn list(&self) -> Vec<Known> {
        let mut list = self.list.lock().unwrap_or_else(|e| e.into_inner()).clone();
        list.sort_by_key(|k| std::cmp::Reverse(k.last));
        list
    }

    pub fn trusts(&self, key: &Key) -> bool {
        self.list.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|k| k.key == *key && k.trusted)
    }

    /// A computer was let in. With `always` it needs no question any more.
    pub(crate) fn note(&self, card: &Card, from: &str, always: bool, now: u64) -> bool {
        self.change(always, |list| {
            let mut trusted = always;
            if let Some(at) = list.iter().position(|k| k.key == card.key) {
                trusted |= list.remove(at).trusted;
            } else if list.len() >= MOST {
                // The one that has not been here for the longest time makes room.
                match list.iter().enumerate().filter(|(_, k)| !k.trusted).min_by_key(|(_, k)| k.last) {
                    Some((oldest, _)) => list.remove(oldest),
                    None => return false,
                };
            }
            list.push(Known { key: card.key, name: card.name.clone(), from: from.to_string(), last: now, trusted });
            true
        })
    }

    /// The person here says "always" about a computer from the list.
    pub(crate) fn trust(&self, key: &Key) -> bool {
        self.change(true, |list| list.iter_mut().find(|k| k.key == *key).map(|k| k.trusted = true).is_some())
    }

    /// Takes that back; the computer stays in the list and has to ask.
    pub(crate) fn distrust(&self, key: &Key) -> bool {
        self.change(false, |list| list.iter_mut().find(|k| k.key == *key).map(|k| k.trusted = false).is_some())
    }

    /// Strikes a computer off the list.
    pub(crate) fn forget(&self, key: &Key) -> bool {
        self.change(false, |list| {
            let before = list.len();
            list.retain(|k| k.key != *key);
            list.len() != before
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    fn card(n: u8) -> Card {
        Card { key: [n; 32], name: format!("PC-{n}") }
    }

    /// A book, what it saved last, and whether it can save.
    fn book() -> (Book, Arc<Mutex<Vec<u8>>>, Arc<AtomicBool>) {
        let (kept, works) = (Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicBool::new(true)));
        let (k, w) = (kept.clone(), works.clone());
        let save = move |bytes: &[u8]| {
            if w.load(Ordering::SeqCst) {
                *k.lock().unwrap() = bytes.to_vec();
            }
            w.load(Ordering::SeqCst)
        };
        (Book::open(None, Box::new(save)), kept, works)
    }

    fn reopened(kept: &Mutex<Vec<u8>>) -> Book {
        Book::open(Some(&kept.lock().unwrap()), Box::new(|_| true))
    }

    #[test]
    fn trust_is_given_to_a_key_kept_and_taken_back() {
        let (b, kept, _) = book();
        assert!(!b.trust(&[1; 32]) && !b.distrust(&[1; 32]) && !b.forget(&[1; 32]), "nobody unknown can be trusted");
        assert!(b.note(&card(1), "203.0.113.7", false, 100));
        assert!(!b.trusts(&[1; 32]));
        assert!(b.trust(&[1; 32]));
        assert!(b.trusts(&[1; 32]) && reopened(&kept).trusts(&[1; 32]) && !b.trusts(&[2; 32]));
        // Coming in again changes the name and the address, not the trust.
        assert!(b.note(&Card { key: [1; 32], name: "NEW".into() }, "198.51.100.1", false, 200));
        assert_eq!(b.list(), [Known { key: [1; 32], name: "NEW".into(), from: "198.51.100.1".into(), last: 200, trusted: true }]);
        assert!(b.distrust(&[1; 32]));
        assert!(!b.trusts(&[1; 32]) && !reopened(&kept).trusts(&[1; 32]));
        assert_eq!(b.list().len(), 1);
        // "Always" said to a caller, and struck off the list.
        assert!(b.note(&card(2), "", true, 300));
        assert!(b.trusts(&[2; 32]));
        assert!(b.forget(&[2; 32]));
        assert!(!b.trusts(&[2; 32]) && reopened(&kept).list().len() == 1);
    }

    #[test]
    fn what_cannot_be_saved_gives_no_access_and_takes_it_all_the_same() {
        let (b, _, works) = book();
        assert!(b.note(&card(1), "", true, 1) && b.note(&card(2), "", false, 2) && b.note(&card(3), "", true, 3));
        works.store(false, Ordering::SeqCst);
        assert!(!b.note(&card(4), "", true, 4) && !b.trusts(&[4; 32]));
        assert!(!b.trust(&[2; 32]) && !b.trusts(&[2; 32]));
        assert!(!b.distrust(&[1; 32]) && !b.trusts(&[1; 32]));
        assert!(!b.forget(&[3; 32]) && !b.trusts(&[3; 32]));
    }

    #[test]
    fn the_list_is_bounded_and_keeps_the_trusted_ones() {
        let (b, ..) = book();
        b.note(&card(200), "", true, 1);
        for n in 0..100u8 {
            assert!(b.note(&card(n), "", false, 2 + u64::from(n)));
        }
        let list = b.list();
        assert_eq!((list.len(), list[0].name.as_str(), list[MOST - 1].name.as_str()), (MOST, "PC-99", "PC-200"));
        // Full of trusted ones: a new one is not taken in.
        for k in b.list() {
            b.trust(&k.key);
        }
        assert!(!b.note(&card(150), "", true, 500) && !b.trusts(&[150; 32]));
        assert!(b.note(&card(99), "", false, 501), "the known ones still are");
        assert_eq!(b.list().len(), MOST);
    }

    #[test]
    fn codes_tell_keys_apart_and_a_file_of_another_version_does_no_harm() {
        // Two computers show the same code for one key: it must never change.
        assert_eq!(card_code(&[1; 32]), "134B2-35D04");
        for n in 2..=(4 * MOST + 2) as u8 {
            assert_ne!(card_code(&[1; 32]), card_code(&[n; 32]));
        }
        assert!(Book::open(Some(b"{\"v\":9}"), Box::new(|_| true)).list().is_empty());
    }
}
