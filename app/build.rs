//! Gives the Windows executable its icon and version details.
#[path = "src/icon.rs"]
mod icon;

const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" xmlns:asmv3="urn:schemas-microsoft-com:asm.v3" manifestVersion="1.0">
  <assemblyIdentity type="win32" name="Vitro.RemoteDesktop" version="{version}.0" processorArchitecture="*"/>
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
      <supportedOS Id="{1f676c76-80e1-4239-95bb-83d0f6d0da78}"/>
      <supportedOS Id="{4a2f28e3-53b9-4441-ba9c-d69d4a4a6e38}"/>
      <supportedOS Id="{35138b9a-5d96-4fbd-8e2d-a2440225f93a}"/>
    </application>
  </compatibility>
  <asmv3:application>
    <asmv3:windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2, PerMonitor</dpiAwareness>
    </asmv3:windowsSettings>
  </asmv3:application>
</assembly>
"#;

/// Every library that Vitro.exe is linked to, apart from kernel32 and ntdll,
/// which each program has from the start. Windows loads such libraries before
/// `main` runs, and beside the program is the first place where it looks. The
/// linker's flag below covers what Vitro.exe itself asks for, but not what those
/// libraries need in turn: with 0.11.1 a foreign cryptbase.dll was loaded at
/// every start, because advapi32 hands one of its functions on to it. So all of
/// them come at their first use, after `main` has said where libraries may come
/// from. ci/planted.py checks that none is missing here.
const LOADED_LATER: [&str; 25] = [
    "advapi32",
    "api-ms-win-core-winrt-error-l1-1-0",
    "api-ms-win-core-winrt-l1-1-0",
    "bcrypt",
    "bcryptprimitives",
    "combase",
    "comdlg32",
    "crypt32",
    "d3d11",
    "d3dcompiler_47",
    "dwmapi",
    "dxgi",
    "gdi32",
    "imm32",
    "iphlpapi",
    "ole32",
    "oleaut32",
    "opengl32",
    "shell32",
    "shlwapi",
    "user32",
    "userenv",
    "uxtheme",
    "ws2_32",
    "wtsapi32",
];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/icon.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = std::env::var("OUT_DIR").unwrap();
    let ico = format!("{out}/vitro.ico");
    std::fs::write(&ico, icon::ico_file()).unwrap();
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    let commas = version.replace('.', ",");
    // The manifest tells Windows that the program draws sharply on screens of
    // any scale, needs no administrator rights and uses the current look of
    // the system's own message boxes.
    let manifest = format!("{out}/vitro.manifest");
    std::fs::write(&manifest, MANIFEST.replace("{version}", &version)).unwrap();
    let rc = format!("{out}/vitro.rc");
    std::fs::write(
        &rc,
        format!(
            "1 ICON \"{ico_path}\"\n\
             1 24 \"{manifest_path}\"\n\
             1 VERSIONINFO\nFILEVERSION {commas},0\nPRODUCTVERSION {commas},0\nBEGIN\n  BLOCK \"StringFileInfo\"\n  BEGIN\n    BLOCK \"040904B0\"\n    BEGIN\n      \
             VALUE \"FileDescription\", \"Vitro remote desktop\\0\"\n      VALUE \"ProductName\", \"Vitro\\0\"\n      \
             VALUE \"FileVersion\", \"{version}\\0\"\n      VALUE \"ProductVersion\", \"{version}\\0\"\n      \
             VALUE \"OriginalFilename\", \"Vitro.exe\\0\"\n    END\n  END\n  BLOCK \"VarFileInfo\"\n  BEGIN\n    VALUE \"Translation\", 0x0409, 0x04B0\n  END\nEND\n",
            ico_path = ico.replace('\\', "/"),
            manifest_path = manifest.replace('\\', "/"),
        ),
    )
    .unwrap();
    // Native Windows builds use the SDK resource compiler. Cargo can find
    // link.exe even when the developer command prompt was not used.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        // The libraries the program is linked to come from the system folder
        // only (LOAD_LIBRARY_SEARCH_SYSTEM32), never from beside Vitro.exe.
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
        for library in LOADED_LATER {
            println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{library}.dll");
        }
        // The same source gives the same file: the linker leaves out the time.
        println!("cargo:rustc-link-arg-bins=/Brepro");
        let mut tools = vec![std::path::PathBuf::from("rc.exe")];
        if let Some(root) = std::env::var_os("ProgramFiles(x86)") {
            let dir = std::path::PathBuf::from(root).join("Windows Kits/10/bin");
            let mut sdk: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|d| d.path().join("x64/rc.exe")).collect();
            sdk.sort_unstable();
            tools.extend(sdk.into_iter().rev().filter(|p| p.is_file()));
        }
        let res = format!("{out}/vitro.res");
        if tools.iter().any(|tool| matches!(std::process::Command::new(tool).args(["/nologo", "/fo", &res, &rc]).status(), Ok(s) if s.success())) {
            println!("cargo:rustc-link-arg-bins={res}");
            return;
        }
    }
    // MinGW cross-builds.
    let obj = format!("{out}/vitro_res.o");
    let done = ["x86_64-w64-mingw32-windres", "windres"]
        .iter()
        .any(|tool| matches!(std::process::Command::new(tool).args([&rc, "-O", "coff", "-o", &obj]).status(), Ok(s) if s.success()));
    if done {
        println!("cargo:rustc-link-arg-bins={obj}");
    } else {
        println!("cargo:warning=no resource compiler found: the exe will have no icon");
    }
}
