//! Reads a Twitch channel's chat, for Chaos voting. It logs in anonymously (read-only, no account or
//! token: Twitch's `justinfan` login) to `irc.chat.twitch.tv:6667` over a non-blocking socket that
//! the game tick polls, so the game never waits on the network except for the one name lookup when
//! voting is switched on.
//!
//! A VIper mod has no import table, so Winsock is loaded at run time (`ws2_32.dll`).

use alloc::string::String;
use alloc::vec::Vec;
use core::ffi::c_void;

use viper::__private::rt::sys;

const HOST: &[u8] = b"irc.chat.twitch.tv\0";
const PORT: &[u8] = b"6667\0";
const AF_INET: i32 = 2;
const SOCK_STREAM: i32 = 1;
const IPPROTO_TCP: i32 = 6;
const FIONBIO: i32 = 0x8004_667Eu32 as i32;
const WSAEWOULDBLOCK: i32 = 10035;
const WSAENOTCONN: i32 = 10057;
const WSAEALREADY: i32 = 10037;
const WSAEINPROGRESS: i32 = 10036;
const INVALID_SOCKET: usize = usize::MAX;
/// Drop a line longer than this (Twitch lines are short).
const MAX_LINE: usize = 4096;

#[repr(C)]
struct AddrInfo {
    flags: i32,
    family: i32,
    socktype: i32,
    protocol: i32,
    addrlen: usize,
    canonname: *mut u8,
    addr: *mut c_void,
    next: *mut AddrInfo,
}

struct Ws {
    getaddrinfo: unsafe extern "system" fn(*const u8, *const u8, *const AddrInfo, *mut *mut AddrInfo) -> i32,
    freeaddrinfo: unsafe extern "system" fn(*mut AddrInfo),
    socket: unsafe extern "system" fn(i32, i32, i32) -> usize,
    connect: unsafe extern "system" fn(usize, *const c_void, i32) -> i32,
    ioctlsocket: unsafe extern "system" fn(usize, i32, *mut u32) -> i32,
    send: unsafe extern "system" fn(usize, *const u8, i32, i32) -> i32,
    recv: unsafe extern "system" fn(usize, *mut u8, i32, i32) -> i32,
    closesocket: unsafe extern "system" fn(usize) -> i32,
    last_error: unsafe extern "system" fn() -> i32,
}

fn load() -> Option<Ws> {
    let name: Vec<u16> = "ws2_32.dll\0".encode_utf16().collect();
    // SAFETY: LoadLibraryExW / GetProcAddress with valid strings; each export cast to its documented
    // signature.
    unsafe {
        let module = sys::load_library_ex_w()?(name.as_ptr(), core::ptr::null_mut(), 0);
        if module.is_null() {
            return None;
        }
        let gpa = sys::get_proc_address()?;
        macro_rules! f {
            ($n:literal) => {{
                let a = gpa(module, concat!($n, "\0").as_ptr());
                if a == 0 {
                    return None;
                }
                core::mem::transmute(a)
            }};
        }
        let startup: unsafe extern "system" fn(u16, *mut u8) -> i32 = f!("WSAStartup");
        let mut data = [0u8; 512];
        if startup(0x0202, data.as_mut_ptr()) != 0 {
            return None;
        }
        Some(Ws {
            getaddrinfo: f!("getaddrinfo"),
            freeaddrinfo: f!("freeaddrinfo"),
            socket: f!("socket"),
            connect: f!("connect"),
            ioctlsocket: f!("ioctlsocket"),
            send: f!("send"),
            recv: f!("recv"),
            closesocket: f!("closesocket"),
            last_error: f!("WSAGetLastError"),
        })
    }
}

/// A chat connection.
pub struct Chat {
    ws: Ws,
    sock: usize,
    /// The login lines, until the socket has connected and taken them.
    pending: Vec<u8>,
    buf: Vec<u8>,
    joined: bool,
}

impl Chat {
    /// Starts connecting to `channel`'s chat (the name without `#`).
    pub fn connect(channel: &str) -> Result<Chat, &'static str> {
        let channel: String = channel.trim().trim_start_matches('#').to_lowercase();
        if channel.is_empty() || !channel.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Err("the channel name isn't valid");
        }
        let ws = load().ok_or("Winsock isn't available")?;
        // SAFETY: Winsock calls with valid pointers; the address list is freed after use.
        unsafe {
            let hints = AddrInfo {
                flags: 0,
                family: AF_INET,
                socktype: SOCK_STREAM,
                protocol: IPPROTO_TCP,
                addrlen: 0,
                canonname: core::ptr::null_mut(),
                addr: core::ptr::null_mut(),
                next: core::ptr::null_mut(),
            };
            let mut list: *mut AddrInfo = core::ptr::null_mut();
            if (ws.getaddrinfo)(HOST.as_ptr(), PORT.as_ptr(), &hints, &mut list) != 0 || list.is_null() {
                return Err("can't look up Twitch's chat server");
            }
            let sock = (ws.socket)(AF_INET, SOCK_STREAM, IPPROTO_TCP);
            if sock == INVALID_SOCKET {
                (ws.freeaddrinfo)(list);
                return Err("can't open a socket");
            }
            let mut on = 1u32;
            (ws.ioctlsocket)(sock, FIONBIO, &mut on);
            let r = (ws.connect)(sock, (*list).addr, (*list).addrlen as i32);
            (ws.freeaddrinfo)(list);
            if r != 0 {
                let e = (ws.last_error)();
                if e != WSAEWOULDBLOCK && e != WSAEINPROGRESS && e != WSAEALREADY {
                    (ws.closesocket)(sock);
                    return Err("can't connect to Twitch chat");
                }
            }
            let login = alloc::format!("PASS SCHMOOPIIE\r\nNICK justinfan{}\r\nJOIN #{channel}\r\n", 10_000 + (sock as u32 % 80_000));
            Ok(Chat { ws, sock, pending: login.into_bytes(), buf: Vec::new(), joined: false })
        }
    }

    /// Whether Twitch confirmed the channel join.
    pub fn joined(&self) -> bool {
        self.joined
    }

    fn send_raw(&mut self, data: &[u8]) -> bool {
        // SAFETY: a valid socket and buffer.
        let n = unsafe { (self.ws.send)(self.sock, data.as_ptr(), data.len() as i32, 0) };
        n == data.len() as i32
    }

    /// Reads what arrived: chat messages as `(user, text)`. `Err` when the connection is gone.
    pub fn poll(&mut self) -> Result<Vec<(String, String)>, &'static str> {
        if !self.pending.is_empty() {
            let data = core::mem::take(&mut self.pending);
            if !self.send_raw(&data) {
                // SAFETY: Winsock's error for this thread.
                let e = unsafe { (self.ws.last_error)() };
                if e == WSAENOTCONN || e == WSAEWOULDBLOCK {
                    self.pending = data;
                    return Ok(Vec::new());
                }
                return Err("the connection failed");
            }
        }
        let mut chunk = [0u8; 2048];
        loop {
            // SAFETY: a valid socket and buffer.
            let n = unsafe { (self.ws.recv)(self.sock, chunk.as_mut_ptr(), chunk.len() as i32, 0) };
            if n > 0 {
                self.buf.extend_from_slice(&chunk[..n as usize]);
                continue;
            }
            if n == 0 {
                return Err("Twitch closed the connection");
            }
            // SAFETY: as above.
            let e = unsafe { (self.ws.last_error)() };
            if e == WSAEWOULDBLOCK || e == WSAENOTCONN {
                break;
            }
            return Err("the connection dropped");
        }
        let mut out = Vec::new();
        while let Some(end) = self.buf.windows(2).position(|w| w == b"\r\n") {
            let line: Vec<u8> = self.buf.drain(..end + 2).take(end).collect();
            let line = String::from_utf8_lossy(&line).into_owned();
            if let Some(rest) = line.strip_prefix("PING ") {
                let pong = alloc::format!("PONG {rest}\r\n");
                self.send_raw(pong.as_bytes());
            } else if let Some(msg) = parse_privmsg(&line) {
                out.push(msg);
            } else if line.contains(" 366 ") || line.contains(" JOIN #") {
                self.joined = true;
            }
        }
        if self.buf.len() > MAX_LINE {
            self.buf.clear();
        }
        Ok(out)
    }
}

impl Drop for Chat {
    fn drop(&mut self) {
        // SAFETY: the socket this connection opened.
        unsafe { (self.ws.closesocket)(self.sock) };
    }
}

/// `(user, text)` of a chat line: `:user!user@user.tmi.twitch.tv PRIVMSG #channel :text`.
pub fn parse_privmsg(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix(':')?;
    let (prefix, rest) = rest.split_once(' ')?;
    let rest = rest.strip_prefix("PRIVMSG ")?;
    let (_, text) = rest.split_once(" :")?;
    let user = prefix.split('!').next()?;
    Some((String::from(user), String::from(text)))
}

/// The option (0-based) a chat message votes for, out of `options`: `1`, `#2`, `3!`.
pub fn vote_of(text: &str, options: usize) -> Option<usize> {
    let t = text.trim().trim_start_matches('#').trim_end_matches(|c: char| !c.is_ascii_digit());
    let n: usize = t.parse().ok()?;
    (1..=options).contains(&n).then(|| n - 1)
}
