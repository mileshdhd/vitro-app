//! Small files that nobody but this Windows user of this computer can read:
//! who may come in without a question is not for others to see or to change.
use crate::platform;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

/// More than any list of this program needs.
const MOST_BYTES: u64 = 256 * 1024;

/// The text in the file. `None` if there is none or it was not written here.
pub fn read(file: &Path) -> Option<String> {
    if fs::metadata(file).ok()?.len() > MOST_BYTES {
        return None;
    }
    platform::unprotect(&fs::read_to_string(file).ok()?)
}

/// Puts the text into the file, all of it or nothing. False if it did not work.
pub fn write(file: &Path, text: &str) -> bool {
    let Some(protected) = platform::protect(text) else { return false };
    let tmp = file.with_extension(format!("{}.tmp", std::process::id()));
    let Ok(mut new) = OpenOptions::new().create_new(true).write(true).open(&tmp) else { return false };
    let written = new.write_all(protected.as_bytes()).and_then(|_| new.sync_all());
    drop(new);
    if written.is_err() || fs::rename(&tmp, file).is_err() {
        let _ = fs::remove_file(tmp);
        return false;
    }
    true
}
