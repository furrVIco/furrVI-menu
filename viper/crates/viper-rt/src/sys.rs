//! The OS and CRT, called through the game's own import slots.
//!
//! Nothing here links against a system library: each call loads the function pointer from the
//! game's IAT slot recorded in the link block. The symbols a freestanding image must define
//! (`memcpy` and friends, the allocator, `__chkstk`) are emitted into the mod by
//! `viper::register!`, which forwards to the functions here.

use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ffi::c_void;
use core::ops::{Deref, DerefMut};

use viper_layout::Imp;

use crate::link::import;

macro_rules! imp {
    ($i:ident : fn($($a:ty),*) $(-> $r:ty)?) => {{
        let f = import(Imp::$i);
        // SAFETY: the patcher resolved this slot to the named import of the game.
        #[allow(unused_unsafe)]
        let f = unsafe { core::mem::transmute::<usize, unsafe extern "system" fn($($a),*) $(-> $r)?>(f) };
        f
    }};
}

// --- CRT -------------------------------------------------------------------------------------------

/// Ends the process through the CRT's `abort`.
pub fn abort() -> ! {
    unsafe { imp!(ABORT: fn())() };
    loop {
        core::hint::spin_loop();
    }
}

/// # Safety
/// As C `memcpy`.
pub unsafe fn memcpy(d: *mut c_void, s: *const c_void, n: usize) -> *mut c_void {
    imp!(MEMCPY: fn(*mut c_void, *const c_void, usize) -> *mut c_void)(d, s, n)
}
/// # Safety
/// As C `memmove`.
pub unsafe fn memmove(d: *mut c_void, s: *const c_void, n: usize) -> *mut c_void {
    imp!(MEMMOVE: fn(*mut c_void, *const c_void, usize) -> *mut c_void)(d, s, n)
}
/// # Safety
/// As C `memset`.
pub unsafe fn memset(d: *mut c_void, c: i32, n: usize) -> *mut c_void {
    imp!(MEMSET: fn(*mut c_void, i32, usize) -> *mut c_void)(d, c, n)
}
/// # Safety
/// As C `memcmp`.
pub unsafe fn memcmp(a: *const c_void, b: *const c_void, n: usize) -> i32 {
    imp!(MEMCMP: fn(*const c_void, *const c_void, usize) -> i32)(a, b, n)
}
/// # Safety
/// As MSVC's `__CxxFrameHandler3`.
pub unsafe fn cxx_frame_handler3(rec: *mut c_void, frame: *mut c_void, ctx: *mut c_void, dctx: *mut c_void) -> i32 {
    imp!(CXX_FRAME_HANDLER3: fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void) -> i32)(rec, frame, ctx, dctx)
}

/// The game's CRT heap as a Rust allocator. `malloc` is 16-byte aligned on x64; larger alignments
/// over-allocate and keep the original pointer just below the returned block.
pub struct GameHeap;

unsafe impl GlobalAlloc for GameHeap {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if l.align() <= 16 {
            return imp!(MALLOC: fn(usize) -> *mut u8)(l.size().max(1));
        }
        let raw = imp!(MALLOC: fn(usize) -> *mut u8)(l.size() + l.align() + 8);
        if raw.is_null() {
            return raw;
        }
        let p = ((raw as usize + 8 + l.align() - 1) & !(l.align() - 1)) as *mut u8;
        (p as *mut *mut u8).sub(1).write(raw);
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        let raw = if l.align() <= 16 { p } else { (p as *mut *mut u8).sub(1).read() };
        imp!(FREE: fn(*mut u8))(raw)
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        if l.align() <= 16 {
            return imp!(REALLOC: fn(*mut u8, usize) -> *mut u8)(p, new.max(1));
        }
        let n = self.alloc(Layout::from_size_align_unchecked(new, l.align()));
        if !n.is_null() {
            memcpy(n as *mut c_void, p as *const c_void, l.size().min(new));
            self.dealloc(p, l);
        }
        n
    }
}

// --- Threads, locks, time ----------------------------------------------------------------------------

/// Starts an OS thread running `f(arg)`. Returns whether it started.
///
/// Mods run their actions inside the hook; a thread is only for work that must not block it
/// (writing a large file, for example). It must not touch game state.
///
/// # Safety
/// `f` must be sound to run on another thread with `arg`, which must stay valid for as long as `f`
/// uses it.
pub unsafe fn spawn_thread(f: unsafe extern "system" fn(*mut c_void) -> u32, arg: *mut c_void) -> bool {
    let h = unsafe {
        imp!(CREATE_THREAD: fn(*mut c_void, usize, unsafe extern "system" fn(*mut c_void) -> u32, *mut c_void, u32, *mut u32) -> *mut c_void)(
            core::ptr::null_mut(),
            0,
            f,
            arg,
            0,
            core::ptr::null_mut(),
        )
    };
    if !h.is_null() {
        unsafe { imp!(CLOSE_HANDLE: fn(*mut c_void) -> i32)(h) };
    }
    !h.is_null()
}

pub fn sleep_ms(ms: u32) {
    unsafe { imp!(SLEEP: fn(u32))(ms) }
}

pub fn thread_id() -> u32 {
    unsafe { imp!(GET_CURRENT_THREAD_ID: fn() -> u32)() }
}

/// Milliseconds on a monotonic clock (arbitrary origin).
pub fn now_ms() -> u64 {
    now_us() / 1000
}

/// Microseconds on the same monotonic clock as [`now_ms`].
pub fn now_us() -> u64 {
    let (mut c, mut f) = (0i64, 0i64);
    unsafe {
        imp!(QPC: fn(*mut i64) -> i32)(&mut c);
        imp!(QPF: fn(*mut i64) -> i32)(&mut f);
    }
    if f <= 0 {
        return 0;
    }
    ((c as i128 * 1_000_000) / f as i128) as u64
}

/// A mutex on the game's slim reader/writer lock imports (`SRWLOCK_INIT` is all zeroes, so it can
/// be a `static`).
pub struct Mutex<T> {
    lock: UnsafeCell<usize>,
    value: UnsafeCell<T>,
}

unsafe impl<T: Send> Sync for Mutex<T> {}
unsafe impl<T: Send> Send for Mutex<T> {}

impl<T> Mutex<T> {
    pub const fn new(v: T) -> Self {
        Self {
            lock: UnsafeCell::new(0),
            value: UnsafeCell::new(v),
        }
    }
    pub fn lock(&self) -> MutexGuard<'_, T> {
        unsafe { imp!(ACQUIRE_SRW_EXCLUSIVE: fn(*mut usize))(self.lock.get()) };
        MutexGuard { m: self }
    }
}

/// Takes a slim reader/writer lock (exclusive) that lives anywhere, e.g. in memory mods share.
///
/// # Safety
/// `lock` must point at an SRWLOCK (a zero-initialised pointer-sized word) that stays valid.
pub unsafe fn srw_acquire(lock: *mut usize) {
    #[cfg(not(test))]
    imp!(ACQUIRE_SRW_EXCLUSIVE: fn(*mut usize))(lock);
    #[cfg(test)]
    let _ = lock;
}

/// Releases a lock taken with [`srw_acquire`].
///
/// # Safety
/// The calling thread must hold `lock`.
pub unsafe fn srw_release(lock: *mut usize) {
    #[cfg(not(test))]
    imp!(RELEASE_SRW_EXCLUSIVE: fn(*mut usize))(lock);
    #[cfg(test)]
    let _ = lock;
}

pub struct MutexGuard<'a, T> {
    m: &'a Mutex<T>,
}

impl<T> Deref for MutexGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        unsafe { &*self.m.value.get() }
    }
}
impl<T> DerefMut for MutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.m.value.get() }
    }
}
impl<T> Drop for MutexGuard<'_, T> {
    fn drop(&mut self) {
        unsafe { imp!(RELEASE_SRW_EXCLUSIVE: fn(*mut usize))(self.m.lock.get()) };
    }
}

// --- Debug output and files ----------------------------------------------------------------------------

/// Sends a NUL-terminated string to the debugger channel.
pub fn debug_string(s: &[u8]) {
    debug_assert_eq!(s.last(), Some(&0));
    unsafe { imp!(OUTPUT_DEBUG_STRING_A: fn(*const u8))(s.as_ptr()) }
}

type Handle = *mut c_void;
const INVALID_HANDLE: isize = -1;
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const FILE_SHARE_READ: u32 = 1;
const CREATE_NEW: u32 = 1;
/// Others may read, write, rename and delete the files VIper opens: a log can be followed,
/// rotated or removed while the game runs, and a mod loaded again by a tool can reopen its log.
const FILE_SHARE_ALL: u32 = 1 | 2 | 4;
const CREATE_ALWAYS: u32 = 2;
const OPEN_EXISTING: u32 = 3;
const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;

/// A NUL-terminated UTF-16 path.
#[derive(Clone)]
pub struct WidePath(Vec<u16>);

impl WidePath {
    /// The path plus `suffix` (e.g. `".tmp"`).
    pub fn with_suffix(&self, suffix: &str) -> Self {
        let mut v = self.0.clone();
        v.pop();
        v.extend(suffix.encode_utf16());
        v.push(0);
        Self(v)
    }

    /// The path without its terminating NUL.
    pub fn units(&self) -> &[u16] {
        &self.0[..self.0.len() - 1]
    }

    /// Joins UTF-16 parts and a UTF-8 tail.
    pub fn join(parts: &[&[u16]], tail: &str) -> Self {
        let mut v: Vec<u16> = parts.iter().flat_map(|p| p.iter().copied()).collect();
        v.extend(tail.encode_utf16());
        v.push(0);
        Self(v)
    }
}

/// An open file.
pub struct File(Handle);

unsafe impl Send for File {}

impl File {
    fn open(path: &WidePath, access: u32, disposition: u32) -> Option<Self> {
        Self::open_with_share(path, access, disposition, FILE_SHARE_READ)
    }

    fn open_with_share(path: &WidePath, access: u32, disposition: u32, share: u32) -> Option<Self> {
        let h = unsafe {
            imp!(CREATE_FILE_W: fn(*const u16, u32, u32, *mut c_void, u32, u32, Handle) -> Handle)(
                path.0.as_ptr(),
                access,
                share,
                core::ptr::null_mut(),
                disposition,
                FILE_ATTRIBUTE_NORMAL,
                core::ptr::null_mut(),
            )
        };
        (h as isize != INVALID_HANDLE && !h.is_null()).then_some(Self(h))
    }

    /// Creates (or truncates) a file for writing.
    pub fn create(path: &WidePath) -> Option<Self> {
        Self::open(path, GENERIC_WRITE, CREATE_ALWAYS)
    }

    /// Creates an exclusive new file without overwriting an unconsumed request.
    pub fn create_new_exclusive(path: &WidePath) -> Option<Self> {
        Self::open_with_share(path, GENERIC_WRITE, CREATE_NEW, 0)
    }

    /// Writes all of `data`. Returns whether it worked.
    pub fn write(&mut self, data: &[u8]) -> bool {
        let mut written = 0u32;
        let ok = unsafe {
            imp!(WRITE_FILE: fn(Handle, *const u8, u32, *mut u32, *mut c_void) -> i32)(
                self.0,
                data.as_ptr(),
                data.len() as u32,
                &mut written,
                core::ptr::null_mut(),
            )
        };
        ok != 0 && written as usize == data.len()
    }

    pub fn flush(&mut self) {
        unsafe { imp!(FLUSH_FILE_BUFFERS: fn(Handle) -> i32)(self.0) };
    }
}

impl Drop for File {
    fn drop(&mut self) {
        unsafe { imp!(CLOSE_HANDLE: fn(Handle) -> i32)(self.0) };
    }
}

/// Reads a whole small file (at most `max` bytes). `None` if it can't be opened.
pub fn read_file(path: &WidePath, max: usize) -> Option<Vec<u8>> {
    let f = File::open(path, GENERIC_READ, OPEN_EXISTING)?;
    let mut out = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        let mut n = 0u32;
        let ok = unsafe {
            imp!(READ_FILE: fn(Handle, *mut u8, u32, *mut u32, *mut c_void) -> i32)(
                f.0,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut n,
                core::ptr::null_mut(),
            )
        };
        if ok == 0 || n == 0 || out.len() >= max {
            break;
        }
        out.extend_from_slice(&buf[..n as usize]);
    }
    out.truncate(max);
    Some(out)
}

/// The game executable's folder, UTF-16 with a trailing separator (empty if unknown).
pub fn exe_dir() -> Vec<u16> {
    let mut buf = [0u16; 520];
    let n = unsafe {
        imp!(GET_MODULE_FILE_NAME_W: fn(*mut c_void, *mut u16, u32) -> u32)(core::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32)
    } as usize;
    if n == 0 || n >= buf.len() {
        return Vec::new();
    }
    let cut = buf[..n]
        .iter()
        .rposition(|&c| c == b'\\' as u16 || c == b'/' as u16)
        .map_or(0, |i| i + 1);
    buf[..cut].to_vec()
}

// --- Optional imports ------------------------------------------------------------------------------

/// A game import that is not in the link block, looked up by name once (see
/// [`crate::link::optional_import`]) and cached. `None` when the game doesn't import it.
macro_rules! opt_imp {
    ($name:literal : fn($($a:ty),*) $(-> $r:ty)?) => {{
        use core::sync::atomic::{AtomicUsize, Ordering};
        static CACHE: AtomicUsize = AtomicUsize::new(0);
        let mut f = CACHE.load(Ordering::Relaxed);
        if f == 0 && crate::link::is_linked() {
            f = crate::link::optional_import($name).unwrap_or(1);
            CACHE.store(f, Ordering::Relaxed);
        }
        if f <= 1 {
            None
        } else {
            // SAFETY: the game's import slot for this name; the signature is the documented one.
            Some(unsafe { core::mem::transmute::<usize, unsafe extern "system" fn($($a),*) $(-> $r)?>(f) })
        }
    }};
}

/// `LoadLibraryExW` from the game's IAT, when present.
pub fn load_library_ex_w() -> Option<unsafe extern "system" fn(*const u16, Handle, u32) -> Handle> {
    opt_imp!("LoadLibraryExW": fn(*const u16, Handle, u32) -> Handle)
}

/// `GetProcAddress` from the game's IAT, when present.
pub fn get_proc_address() -> Option<unsafe extern "system" fn(Handle, *const u8) -> usize> {
    opt_imp!("GetProcAddress": fn(Handle, *const u8) -> usize)
}

/// The PC's local time of day as `(hour, minute, second)` (`GetLocalTime`).
pub fn local_time() -> Option<(u32, u32, u32)> {
    let get = match opt_imp!("GetLocalTime": fn(*mut [u16; 8])) {
        Some(f) => f,
        None => {
            let name: Vec<u16> = "kernel32.dll\0".encode_utf16().collect();
            let module = unsafe { load_library_ex_w()?(name.as_ptr(), core::ptr::null_mut(), 0) };
            if module.is_null() {
                return None;
            }
            let addr = unsafe { get_proc_address()?(module, b"GetLocalTime\0".as_ptr()) };
            if addr == 0 {
                return None;
            }
            // SAFETY: kernel32's GetLocalTime(SYSTEMTIME*).
            unsafe { core::mem::transmute::<usize, unsafe extern "system" fn(*mut [u16; 8])>(addr) }
        }
    };
    // SYSTEMTIME: year, month, day-of-week, day, hour, minute, second, ms.
    let mut st = [0u16; 8];
    unsafe { get(&mut st) };
    Some((st[4] as u32, st[5] as u32, st[6] as u32))
}

const INVALID_ATTRIBUTES: u32 = u32::MAX;
const ATTRIBUTE_DIRECTORY: u32 = 0x10;

/// The file's attributes, `None` if it doesn't exist (or the game imports no `GetFileAttributesW`).
pub fn file_attributes(path: &WidePath) -> Option<u32> {
    let f = opt_imp!("GetFileAttributesW": fn(*const u16) -> u32)?;
    let a = unsafe { f(path.0.as_ptr()) };
    (a != INVALID_ATTRIBUTES).then_some(a)
}

/// Whether `path` exists and is a folder.
pub fn is_dir(path: &WidePath) -> bool {
    file_attributes(path).is_some_and(|a| a & ATTRIBUTE_DIRECTORY != 0)
}

/// Creates a folder (its parent must exist). True if it exists afterwards.
pub fn create_dir(path: &WidePath) -> bool {
    if is_dir(path) {
        return true;
    }
    let Some(f) = opt_imp!("CreateDirectoryW": fn(*const u16, *mut c_void) -> i32) else { return false };
    unsafe { f(path.0.as_ptr(), core::ptr::null_mut()) };
    is_dir(path)
}

/// Deletes a file. True if it is gone afterwards.
pub fn delete_file(path: &WidePath) -> bool {
    if let Some(f) = opt_imp!("DeleteFileW": fn(*const u16) -> i32) {
        unsafe { f(path.0.as_ptr()) };
    }
    file_attributes(path).is_none()
}

/// Renames `from` to `to`, replacing `to` if it exists. Returns whether it worked.
pub fn rename_replace(from: &WidePath, to: &WidePath) -> bool {
    const REPLACE_EXISTING: u32 = 1;
    const WRITE_THROUGH: u32 = 8;
    let Some(f) = opt_imp!("MoveFileExW": fn(*const u16, *const u16, u32) -> i32) else { return false };
    unsafe { f(from.0.as_ptr(), to.0.as_ptr(), REPLACE_EXISTING | WRITE_THROUGH) != 0 }
}

/// Writes a whole file so that a reader (or a crash) sees either the old or the new contents: the
/// data goes to `<path>.tmp`, which then replaces `path`. Without `MoveFileExW` in the game, the
/// file is written in place. Returns whether it worked.
pub fn write_file_atomic(path: &WidePath, data: &[u8]) -> bool {
    let tmp = path.with_suffix(".tmp");
    let written = File::create(&tmp).is_some_and(|mut f| {
        let ok = f.write(data);
        f.flush();
        ok
    });
    if written && rename_replace(&tmp, path) {
        return true;
    }
    delete_file(&tmp);
    File::create(path).is_some_and(|mut f| {
        let ok = f.write(data);
        f.flush();
        ok
    })
}

/// One entry of a folder listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: alloc::string::String,
    pub is_dir: bool,
    pub size: u64,
}

/// The entries of the folder `dir` (`.` and `..` left out). `None` if it can't be listed.
pub fn list_dir(dir: &WidePath) -> Option<Vec<DirEntry>> {
    let first = opt_imp!("FindFirstFileW": fn(*const u16, *mut u8) -> Handle)?;
    let next = opt_imp!("FindNextFileW": fn(Handle, *mut u8) -> i32)?;
    let close = opt_imp!("FindClose": fn(Handle) -> i32)?;
    let mut pattern: Vec<u16> = dir.units().to_vec();
    if !matches!(pattern.last(), Some(&c) if c == b'\\' as u16 || c == b'/' as u16) {
        pattern.push(b'\\' as u16);
    }
    pattern.extend("*".encode_utf16());
    pattern.push(0);
    // WIN32_FIND_DATAW: attributes (0), size high (28) and low (32), name (44, 260 units); 592 bytes.
    let mut data = [0u8; 640];
    let h = unsafe { first(pattern.as_ptr(), data.as_mut_ptr()) };
    if h as isize == INVALID_HANDLE || h.is_null() {
        return None;
    }
    let mut out = Vec::new();
    loop {
        let rd = |o: usize| u32::from_le_bytes([data[o], data[o + 1], data[o + 2], data[o + 3]]);
        let units: Vec<u16> = (0..260)
            .map(|i| u16::from_le_bytes([data[44 + 2 * i], data[45 + 2 * i]]))
            .take_while(|&c| c != 0)
            .collect();
        let name = alloc::string::String::from_utf16_lossy(&units);
        if name != "." && name != ".." {
            out.push(DirEntry {
                name,
                is_dir: rd(0) & ATTRIBUTE_DIRECTORY != 0,
                size: ((rd(28) as u64) << 32) | rd(32) as u64,
            });
        }
        if unsafe { next(h, data.as_mut_ptr()) } == 0 || out.len() >= 4096 {
            break;
        }
    }
    unsafe { close(h) };
    Some(out)
}

// --- Process-wide memory ---------------------------------------------------------------------------

const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE: u32 = 0x2000;
const PAGE_READWRITE: u32 = 0x04;

/// Commits `size` bytes of zeroed read-write memory at exactly `addr`. `false` if that range is
/// taken (by anything) or the game imports no `VirtualAlloc`.
pub fn alloc_at(addr: usize, size: usize) -> bool {
    let Some(f) = opt_imp!("VirtualAlloc": fn(usize, usize, u32, u32) -> usize) else { return false };
    unsafe { f(addr, size, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) == addr }
}

/// What the OS says about the page at `addr`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    pub base: usize,
    pub size: usize,
    pub committed: bool,
    /// Page protection (`PAGE_*`).
    pub protect: u32,
}

impl Region {
    pub fn readable(&self) -> bool {
        self.committed && self.protect & 0x100 == 0 && self.protect & 0xEE != 0
    }
    pub fn writable(&self) -> bool {
        self.committed && self.protect & 0x100 == 0 && self.protect & 0xCC != 0
    }
    pub fn executable(&self) -> bool {
        self.committed && self.protect & 0x100 == 0 && self.protect & 0xF0 != 0
    }
}

/// The region `addr` lies in (`VirtualQueryEx` on this process).
pub fn query(addr: usize) -> Option<Region> {
    let q = opt_imp!("VirtualQueryEx": fn(Handle, usize, *mut u8, usize) -> usize)?;
    let me = opt_imp!("GetCurrentProcess": fn() -> Handle)?;
    // MEMORY_BASIC_INFORMATION: base (0), region size (24), state (32), protect (36); 48 bytes.
    let mut m = [0u8; 48];
    if unsafe { q(me(), addr, m.as_mut_ptr(), m.len()) } < 40 {
        return None;
    }
    let u64_at = |o: usize| u64::from_le_bytes(m[o..o + 8].try_into().unwrap_or([0; 8]));
    let u32_at = |o: usize| u32::from_le_bytes(m[o..o + 4].try_into().unwrap_or([0; 4]));
    Some(Region {
        base: u64_at(0) as usize,
        size: u64_at(24) as usize,
        committed: u32_at(32) == MEM_COMMIT,
        protect: u32_at(36),
    })
}

// --- Launcher gate ---------------------------------------------------------------------------------

/// Set by `viper.exe` for the game it starts itself; the gate then does nothing.
const LAUNCHED_ENV: &str = "VIPER_LAUNCHED";
/// Set by VIctory when it restarts the game; the first start already ran the gate.
const RELAUNCHED_ENV: &str = "VICTORY_RELAUNCHED_FROM";
/// The launcher next to the game, and its argument for the gate.
const LAUNCHER: &str = "viper.exe";
const GATE_ARG: &str = "--gate";

/// Appends `s` to `buf` at `*n`; false when it doesn't fit (with room left for a NUL).
fn put_wide(buf: &mut [u16], n: &mut usize, s: &[u16]) -> bool {
    if *n + s.len() >= buf.len() {
        return false;
    }
    buf[*n..*n + s.len()].copy_from_slice(s);
    *n += s.len();
    true
}

fn put_str(buf: &mut [u16], n: &mut usize, s: &str) -> bool {
    s.encode_utf16().all(|c| put_wide(buf, n, &[c]))
}

/// An environment variable of the game's process, as UTF-16 without a terminating NUL (`None`: not set, or too long).
pub fn env_var(name: &str) -> Option<Vec<u16>> {
    let load = opt_imp!("LoadLibraryExW": fn(*const u16, Handle, u32) -> Handle)?;
    let proc_addr = opt_imp!("GetProcAddress": fn(Handle, *const u8) -> usize)?;
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (kernel, name) = (wide("kernel32.dll"), wide(name));
    // SAFETY: NUL-terminated names; kernel32 is always loaded; the documented signature of the export.
    unsafe {
        let k32 = load(kernel.as_ptr(), core::ptr::null_mut(), 0);
        let f = if k32.is_null() { 0 } else { proc_addr(k32, b"GetEnvironmentVariableW\0".as_ptr()) };
        if f == 0 {
            return None;
        }
        let get: unsafe extern "system" fn(*const u16, *mut u16, u32) -> u32 = core::mem::transmute(f);
        let mut out = [0u16; 1024];
        let n = get(name.as_ptr(), out.as_mut_ptr(), out.len() as u32) as usize;
        (n > 0 && n < out.len()).then(|| out[..n].to_vec())
    }
}

/// The launcher gate, run once at the game's entry point (before the game's own start-up), when
/// the game was started some other way than by `viper.exe` (a VIctory build of the player's own,
/// say). It starts `viper.exe --gate "<this file>" <pid>` from the game's folder, without a window
/// and without waiting: that waits for this game to end, then installs VIper updates and remakes
/// the modded copy, so updates and mod changes apply on the next start just as when the game is
/// started with `viper.exe`. Nothing happens when there is no `viper.exe` beside the game.
///
/// Runs before the game's C runtime is set up: stack buffers only, no allocation, and every
/// failure is silent.
pub fn gate() {
    let (Some(load), Some(proc_addr)) = (
        opt_imp!("LoadLibraryExW": fn(*const u16, Handle, u32) -> Handle),
        opt_imp!("GetProcAddress": fn(Handle, *const u8) -> usize),
    ) else {
        return;
    };
    let mut name = [0u16; 16];
    let mut n = 0;
    put_str(&mut name, &mut n, "kernel32.dll");
    // SAFETY: a NUL-terminated name; kernel32 is always loaded.
    let k32 = unsafe { load(name.as_ptr(), core::ptr::null_mut(), 0) };
    if k32.is_null() {
        return;
    }
    // SAFETY: NUL-terminated export names of kernel32.
    let (get_env, create, pid) = unsafe {
        (
            proc_addr(k32, b"GetEnvironmentVariableW\0".as_ptr()),
            proc_addr(k32, b"CreateProcessW\0".as_ptr()),
            proc_addr(k32, b"GetCurrentProcessId\0".as_ptr()),
        )
    };
    if get_env == 0 || create == 0 || pid == 0 {
        return;
    }
    // SAFETY: the documented signatures of these kernel32 exports.
    let get_env: unsafe extern "system" fn(*const u16, *mut u16, u32) -> u32 = unsafe { core::mem::transmute(get_env) };
    let pid: unsafe extern "system" fn() -> u32 = unsafe { core::mem::transmute(pid) };
    for var in [LAUNCHED_ENV, RELAUNCHED_ENV] {
        let (mut w, mut k) = ([0u16; 32], 0);
        put_str(&mut w, &mut k, var);
        let mut out = [0u16; 4];
        // SAFETY: NUL-terminated name, output buffer of the size given.
        if unsafe { get_env(w.as_ptr(), out.as_mut_ptr(), out.len() as u32) } != 0 {
            return;
        }
    }

    // This file's path, and the launcher beside it.
    let mut path = [0u16; 520];
    let len = unsafe {
        imp!(GET_MODULE_FILE_NAME_W: fn(*mut c_void, *mut u16, u32) -> u32)(core::ptr::null_mut(), path.as_mut_ptr(), path.len() as u32)
    } as usize;
    if len == 0 || len >= path.len() {
        return;
    }
    let path = &path[..len];
    let dir = path.iter().rposition(|&c| c == b'\\' as u16 || c == b'/' as u16).map_or(0, |i| i + 1);
    let mut app = [0u16; 560];
    let mut a = 0;
    if !(put_wide(&mut app, &mut a, &path[..dir]) && put_str(&mut app, &mut a, LAUNCHER)) {
        return;
    }
    // `"<launcher>" --gate "<this file>" <pid>`
    let mut cmd = [0u16; 1200];
    let mut c = 0;
    let mut digits = [0u8; 10];
    let mut d = digits.len();
    let mut p = unsafe { pid() };
    loop {
        d -= 1;
        digits[d] = b'0' + (p % 10) as u8;
        p /= 10;
        if p == 0 {
            break;
        }
    }
    let ok = put_str(&mut cmd, &mut c, "\"")
        && put_wide(&mut cmd, &mut c, &app[..a])
        && put_str(&mut cmd, &mut c, "\" ")
        && put_str(&mut cmd, &mut c, GATE_ARG)
        && put_str(&mut cmd, &mut c, " \"")
        && put_wide(&mut cmd, &mut c, path)
        && put_str(&mut cmd, &mut c, "\" ")
        && put_str(&mut cmd, &mut c, core::str::from_utf8(&digits[d..]).unwrap_or("0"));
    if !ok {
        return;
    }

    #[repr(C)]
    struct StartupInfoW {
        cb: u32,
        reserved: [usize; 3],
        coords: [u32; 8],
        flags: u32,
        show: u16,
        reserved2_len: u16,
        reserved2: usize,
        handles: [usize; 3],
    }
    #[repr(C)]
    struct ProcessInfo {
        process: Handle,
        thread: Handle,
        pid: u32,
        tid: u32,
    }
    type CreateProcessW = unsafe extern "system" fn(
        *const u16,
        *mut u16,
        *mut c_void,
        *mut c_void,
        i32,
        u32,
        *mut c_void,
        *const u16,
        *mut StartupInfoW,
        *mut ProcessInfo,
    ) -> i32;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // SAFETY: the documented signature; zeroed plain structs; NUL-terminated strings (the buffers
    // were zeroed and `put_*` leaves room for the NUL).
    unsafe {
        let create: CreateProcessW = core::mem::transmute(create);
        let mut si: StartupInfoW = core::mem::zeroed();
        si.cb = size_of::<StartupInfoW>() as u32;
        let mut pi: ProcessInfo = core::mem::zeroed();
        let mut dir_z = [0u16; 520];
        dir_z[..dir].copy_from_slice(&path[..dir]);
        let started = create(
            app.as_ptr(),
            cmd.as_mut_ptr(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            0,
            CREATE_NO_WINDOW,
            core::ptr::null_mut(),
            if dir > 0 { dir_z.as_ptr() } else { core::ptr::null() },
            &mut si,
            &mut pi,
        );
        if started != 0 {
            let close = imp!(CLOSE_HANDLE: fn(Handle) -> i32);
            close(pi.thread);
            close(pi.process);
        }
    }
}
