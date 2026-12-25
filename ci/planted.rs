//! A stand-in for a library that somebody put beside Vitro.exe. If Windows ever runs it, it leaves
//! a file with its own name and the ending ".ran". See planted.py.
use std::ffi::{c_void, OsString};
use std::os::windows::ffi::OsStringExt;

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleFileNameW(module: *mut c_void, name: *mut u16, size: u32) -> u32;
}

const DLL_PROCESS_ATTACH: u32 = 1;

#[no_mangle]
extern "system" fn DllMain(module: *mut c_void, reason: u32, _: *mut c_void) -> i32 {
    if reason == DLL_PROCESS_ATTACH {
        let mut name = [0u16; 1024];
        let n = unsafe { GetModuleFileNameW(module, name.as_mut_ptr(), name.len() as u32) } as usize;
        let mut path = OsString::from_wide(&name[..n]);
        path.push(".ran");
        let _ = std::fs::write(path, b"");
    }
    1
}
