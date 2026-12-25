//! A single temporary layer-3 adapter for the foreground Windows VPN process.
//! Wintun owns the interface and its event. Only this module handles native pointers.

use std::{
    ffi::c_void,
    fs::OpenOptions,
    io::{self, Read},
    net::Ipv4Addr,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    ptr,
};
use windows::{
    core::{s, w, GUID, PCWSTR},
    Win32::{
        Foundation::{
            FreeLibrary, GetLastError, BOOLEAN, ERROR_ALREADY_EXISTS, ERROR_BUFFER_OVERFLOW, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, HANDLE, HMODULE,
            WAIT_OBJECT_0, WAIT_TIMEOUT, WIN32_ERROR,
        },
        NetworkManagement::{
            IpHelper::{
                ConvertInterfaceAliasToLuid, CreateUnicastIpAddressEntry, DeleteUnicastIpAddressEntry, FreeMibTable, GetIpForwardTable2,
                GetIpInterfaceEntry, InitializeUnicastIpAddressEntry, SetIpInterfaceEntry, MIB_IPFORWARD_ROW2, MIB_IPINTERFACE_ROW,
                MIB_UNICASTIPADDRESS_ROW,
            },
            Ndis::NET_LUID_LH,
        },
        Networking::WinSock::{IpDadStatePreferred, AF_INET, IN_ADDR, IN_ADDR_0, SOCKADDR_IN, SOCKADDR_INET},
        Storage::FileSystem::{GetFinalPathNameByHandleW, FILE_NAME_NORMALIZED, FILE_SHARE_READ},
        System::{
            LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32},
            Threading::{CreateMutexW, WaitForSingleObject},
        },
    },
};

const PREFIX: u8 = 24;
const MTU: usize = 1380;
const RING_SIZE: u32 = 4 * 1024 * 1024;
const NAME: PCWSTR = w!("Vitro Network");

struct Library(HMODULE);

impl Drop for Library {
    fn drop(&mut self) {
        unsafe {
            let _ = FreeLibrary(self.0);
        }
    }
}

fn load_driver() -> Result<Library, String> {
    let path = std::env::current_exe().map_err(|e| format!("Не удалось найти каталог Vitro. {e}"))?.with_file_name("wintun.dll");
    // Keep this exact file open without write/delete sharing through LoadLibraryExW.
    let mut file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .open(path)
        .map_err(|e| format!("Проверьте, что wintun.dll лежит рядом с Vitro. {e}"))?;
    let mut name = vec![0u16; 32768];
    let n = unsafe { GetFinalPathNameByHandleW(HANDLE(file.as_raw_handle()), &mut name, FILE_NAME_NORMALIZED) };
    if n == 0 || n as usize >= name.len() {
        return Err("Не удалось определить полный путь к wintun.dll.".into());
    }
    let mut bytes = Vec::new();
    (&mut file).take(8 * 1024 * 1024).read_to_end(&mut bytes).map_err(|e| format!("Не удалось прочитать wintun.dll. {e}"))?;
    if !crate::vpn::valid_driver(&bytes) {
        return Err("Проверка wintun.dll не пройдена. Восстановите файл из комплекта Vitro.".into());
    }
    // The DLL path is absolute and only System32 is searched for dependencies.
    unsafe { LoadLibraryExW(PCWSTR(name.as_ptr()), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
        .map(Library)
        .map_err(|e| format!("Не удалось загрузить wintun.dll. {e}"))
}

type Raw = *mut c_void;

// Function declarations follow https://git.zx2c4.com/wintun/tree/api/wintun.h.
// Keep every export tied to the same module for the whole lifetime of the adapter.
macro_rules! wintun_api {
    ($($field:ident: $symbol:literal => $sig:ty),+ $(,)?) => {
        struct Api {
            $($field: $sig,)+
            _library: Library,
        }

        impl Api {
            fn load() -> Result<Self, String> {
                let library = load_driver()?;
                Ok(Self {
                    $($field: {
                        let addr = unsafe { GetProcAddress(library.0, s!($symbol)) }
                            .ok_or_else(|| format!("В wintun.dll нет функции {}.", $symbol))?;
                        unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, $sig>(addr) }
                    },)+
                    _library: library,
                })
            }
        }
    };
}

wintun_api! {
    create: "WintunCreateAdapter" => unsafe extern "system" fn(*const u16, *const u16, *const GUID) -> Raw,
    close: "WintunCloseAdapter" => unsafe extern "system" fn(Raw),
    luid: "WintunGetAdapterLUID" => unsafe extern "system" fn(Raw, *mut NET_LUID_LH),
    start: "WintunStartSession" => unsafe extern "system" fn(Raw, u32) -> Raw,
    end: "WintunEndSession" => unsafe extern "system" fn(Raw),
    event: "WintunGetReadWaitEvent" => unsafe extern "system" fn(Raw) -> HANDLE,
    receive: "WintunReceivePacket" => unsafe extern "system" fn(Raw, *mut u32) -> *mut u8,
    release: "WintunReleaseReceivePacket" => unsafe extern "system" fn(Raw, *const u8),
    allocate: "WintunAllocateSendPacket" => unsafe extern "system" fn(Raw, u32) -> *mut u8,
    send: "WintunSendPacket" => unsafe extern "system" fn(Raw, *const u8),
}

pub struct Adapter {
    api: Api,
    device: Raw,
    session: Raw,
    event: HANDLE,
    address: Option<MIB_UNICASTIPADDRESS_ROW>,
    ip: Ipv4Addr,
    _reservation: OwnedHandle,
}

// SAFETY: Wintun handles have no thread affinity. Sole ownership is transferred
// to the worker, and no ring-buffer pointer escapes read() or write().
unsafe impl Send for Adapter {}

impl Drop for Adapter {
    fn drop(&mut self) {
        unsafe {
            if !self.session.is_null() {
                (self.api.end)(self.session); // Also releases the borrowed event.
            }
            if let Some(address) = &self.address {
                let _ = DeleteUnicastIpAddressEntry(address);
            }
            (self.api.close)(self.device); // Wintun removes adapters created by this handle.
        }
    }
}

fn check(code: WIN32_ERROR, operation: &str) -> Result<(), String> {
    if code == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format!("{operation}. {}", io::Error::from_raw_os_error(code.0 as i32)))
    }
}

fn overlaps(ip: Ipv4Addr, route: Ipv4Addr, prefix: u8, on_link: bool) -> bool {
    // Ignore default routes (including split defaults installed by a full VPN).
    if prefix == 0 || prefix > 32 || (!on_link && prefix < 8) {
        return false;
    }
    let shift = 32 - PREFIX.min(prefix);
    u32::from(ip) >> shift == u32::from(route) >> shift
}

fn check_subnet(ip: Ipv4Addr) -> Result<(), String> {
    let mut table = ptr::null_mut();
    check(unsafe { GetIpForwardTable2(AF_INET, &mut table) }, "Не удалось проверить маршруты Windows")?;
    // IP Helper returns one allocation with NumEntries contiguous IPv4 rows.
    let routes = unsafe { std::slice::from_raw_parts(ptr::addr_of!((*table).Table).cast::<MIB_IPFORWARD_ROW2>(), (*table).NumEntries as usize) };
    let conflict = routes.iter().any(|row| {
        let dst = row.DestinationPrefix;
        let net = unsafe { dst.Prefix.Ipv4.sin_addr.S_un.S_addr };
        let on_link = unsafe { row.NextHop.Ipv4.sin_addr.S_un.S_addr == 0 };
        overlaps(ip, Ipv4Addr::from(net.to_ne_bytes()), dst.PrefixLength, on_link)
    });
    unsafe {
        FreeMibTable(table.cast());
    }
    if conflict {
        return Err(format!("Подсеть 10.201.{}.0/24 уже используется. Создайте другую сеть Vitro.", ip.octets()[2]));
    }
    Ok(())
}

pub fn open(ip: Ipv4Addr) -> Result<Adapter, String> {
    if !matches!(ip.octets(), [10, 201, _, 1..=7]) {
        return Err("Недопустимый адрес сети Vitro.".into());
    }
    // Wintun can rename an existing adapter with the requested alias. Reserve
    // the name across concurrent Vitro launches and leave other adapters alone.
    let mutex = unsafe { CreateMutexW(None, false, w!("Global\\Vitro.Network.Adapter")) }
        .map_err(|e| format!("Не удалось зарезервировать адаптер Vitro Network. {e}"))?;
    let exists = unsafe { GetLastError() == ERROR_ALREADY_EXISTS };
    let reservation = unsafe { OwnedHandle::from_raw_handle(mutex.0) };
    let mut existing = NET_LUID_LH::default();
    if exists {
        return Err("Сеть Vitro уже открыта в другом окне Vitro VPN на этом компьютере. Удалите её там или закройте то окно.".into());
    }
    if unsafe { ConvertInterfaceAliasToLuid(NAME, &mut existing) == ERROR_SUCCESS } {
        return Err("В Windows уже есть адаптер Vitro Network, и он не принадлежит открытому окну Vitro VPN. Закройте все окна Vitro и повторите. Если адаптер остался, удалите его в «Диспетчере устройств» в разделе «Сетевые адаптеры» или перезагрузите компьютер."
            .into());
    }
    check_subnet(ip)?;
    let api = Api::load()?;
    let device = unsafe { (api.create)(NAME.as_ptr(), w!("Vitro").as_ptr(), ptr::null()) };
    if device.is_null() {
        return Err(format!("Не удалось создать адаптер Vitro Network. {}", io::Error::last_os_error()));
    }

    // Drop also handles partial initialization if any subsequent call fails.
    let mut adapter = Adapter { api, device, session: ptr::null_mut(), event: HANDLE::default(), address: None, ip, _reservation: reservation };
    let mut interface = MIB_IPINTERFACE_ROW { Family: AF_INET, ..Default::default() };
    unsafe {
        (adapter.api.luid)(device, &mut interface.InterfaceLuid);
    }
    check(unsafe { GetIpInterfaceEntry(&mut interface) }, "Не удалось получить параметры Vitro Network")?;
    interface.SitePrefixLength = 0; // Required by SetIpInterfaceEntry for IPv4.
    interface.NlMtu = MTU as u32;
    interface.ForwardingEnabled = BOOLEAN(0);
    interface.WeakHostSend = BOOLEAN(0);
    interface.WeakHostReceive = BOOLEAN(0);
    interface.DisableDefaultRoutes = BOOLEAN(1);
    check(unsafe { SetIpInterfaceEntry(&mut interface) }, "Не удалось настроить Vitro Network")?;

    let mut address = MIB_UNICASTIPADDRESS_ROW::default();
    unsafe {
        InitializeUnicastIpAddressEntry(&mut address);
    }
    address.InterfaceLuid = interface.InterfaceLuid;
    address.Address = SOCKADDR_INET {
        Ipv4: SOCKADDR_IN {
            sin_family: AF_INET,
            sin_addr: IN_ADDR { S_un: IN_ADDR_0 { S_addr: u32::from_ne_bytes(ip.octets()) } },
            ..Default::default()
        },
    };
    address.OnLinkPrefixLength = PREFIX;
    address.DadState = IpDadStatePreferred;
    check(unsafe { CreateUnicastIpAddressEntry(&address) }, "Не удалось назначить адрес Vitro Network")?;
    adapter.address = Some(address);

    adapter.session = unsafe { (adapter.api.start)(device, RING_SIZE) };
    if adapter.session.is_null() {
        return Err(format!("Не удалось запустить Vitro Network. {}", io::Error::last_os_error()));
    }
    adapter.event = unsafe { (adapter.api.event)(adapter.session) };
    if adapter.event.is_invalid() {
        return Err(format!("Не удалось открыть очередь Vitro Network. {}", io::Error::last_os_error()));
    }
    Ok(adapter)
}

// Defense in depth. The tunnel also binds each authenticated peer to its IP.
// Reject IPv4 options (including source routing) and anything beyond this subnet.
fn local_delivery(ip: Ipv4Addr, packet: &[u8]) -> bool {
    if !(20..=MTU).contains(&packet.len()) || packet[0] != 0x45 || u16::from_be_bytes([packet[2], packet[3]]) as usize != packet.len() {
        return false;
    }
    let local = ip.octets();
    let src = &packet[12..16];
    let dst = &packet[16..20];
    src[..3] == local[..3] && (1..=7).contains(&src[3]) && src != local && (dst == local || dst == [10, 201, local[2], 255] || dst == [255; 4])
}

impl Adapter {
    /// Receive one packet from Windows. Zero timeout is a nonblocking poll.
    pub fn read(&self, timeout_ms: u32) -> io::Result<Option<Vec<u8>>> {
        let mut can_wait = timeout_ms != 0;
        loop {
            let mut size = 0;
            let p = unsafe { (self.api.receive)(self.session, &mut size) };
            if !p.is_null() {
                let packet = if (1..=65535).contains(&size) { Some(unsafe { std::slice::from_raw_parts(p, size as usize) }.to_vec()) } else { None };
                unsafe {
                    (self.api.release)(self.session, p);
                }
                return Ok(packet);
            }
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_NO_MORE_ITEMS.0 as i32) {
                return Err(error);
            }
            if !can_wait {
                return Ok(None);
            }
            // The event can still be signalled after the last packet is read.
            // Wait at most once so a stale signal cannot extend the timeout.
            match unsafe { WaitForSingleObject(self.event, timeout_ms) } {
                WAIT_OBJECT_0 => can_wait = false,
                WAIT_TIMEOUT => return Ok(None),
                _ => return Err(io::Error::last_os_error()),
            }
        }
    }

    /// Deliver an authenticated peer's packet to this Windows machine only.
    pub fn write(&self, packet: &[u8]) -> io::Result<()> {
        if !local_delivery(self.ip, packet) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "Недопустимый пакет Vitro Network."));
        }
        let p = unsafe { (self.api.allocate)(self.session, packet.len() as u32) };
        if p.is_null() {
            let error = io::Error::last_os_error();
            return Err(if error.raw_os_error() == Some(ERROR_BUFFER_OVERFLOW.0 as i32) { io::ErrorKind::WouldBlock.into() } else { error });
        }
        unsafe {
            ptr::copy_nonoverlapping(packet.as_ptr(), p, packet.len());
            (self.api.send)(self.session, p);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adapter_can_move_to_worker() {
        fn assert_send<T: Send>() {}
        assert_send::<Adapter>();
        assert_eq!(std::mem::size_of::<NET_LUID_LH>(), 8);
        assert_eq!(std::mem::size_of::<MIB_UNICASTIPADDRESS_ROW>(), 80);
    }

    #[test]
    fn subnet_conflicts_include_specific_routes_but_not_default_routes() {
        let ip = Ipv4Addr::new(10, 201, 55, 1);
        assert!(overlaps(ip, Ipv4Addr::new(10, 0, 0, 0), 8, true));
        assert!(overlaps(ip, Ipv4Addr::new(10, 201, 55, 100), 32, false));
        assert!(!overlaps(ip, Ipv4Addr::new(10, 201, 54, 0), 24, true));
        assert!(!overlaps(ip, Ipv4Addr::UNSPECIFIED, 0, true));
        assert!(!overlaps(ip, Ipv4Addr::UNSPECIFIED, 1, false));
    }

    #[test]
    fn inbound_is_limited_to_own_address_and_local_broadcasts() {
        let ip = Ipv4Addr::new(10, 201, 55, 2);
        let mut packet = [0u8; 20];
        packet[0] = 0x45;
        packet[3] = 20;
        packet[12..16].copy_from_slice(&[10, 201, 55, 1]);
        for dst in [ip.octets(), [10, 201, 55, 255], [255; 4]] {
            packet[16..20].copy_from_slice(&dst);
            assert!(local_delivery(ip, &packet));
        }
        for dst in [[10, 201, 55, 3], [10, 201, 54, 255], [224, 0, 0, 1], [1, 1, 1, 1]] {
            packet[16..20].copy_from_slice(&dst);
            assert!(!local_delivery(ip, &packet));
        }
        packet[16..20].copy_from_slice(&ip.octets());
        assert!(!local_delivery(ip, &packet[..19]));
        packet[0] = 0x46;
        assert!(!local_delivery(ip, &packet));
        packet[0] = 0x45;
        for src in [ip.octets(), [10, 201, 55, 8], [10, 201, 54, 1], [192, 168, 1, 1]] {
            packet[12..16].copy_from_slice(&src);
            assert!(!local_delivery(ip, &packet));
        }
    }
}
