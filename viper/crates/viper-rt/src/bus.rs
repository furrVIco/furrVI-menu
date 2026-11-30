//! The bus: one block of memory every VIper mod in the game process shares, for events between
//! mods and calls into each other's exports.
//!
//! Each mod is a separate image with its own copy of the runtime, so nothing in one mod's statics
//! is visible to another. The bus is found without the patcher and without game memory: the first
//! mod to start commits a block at a fixed address ([`ADDRESSES`], the first one free) with the
//! game's `VirtualAlloc` import; every later mod finds it there by its header. All mods built on
//! the same [`VERSION`] of this layout share it. The block is never freed.
//!
//! ## Layout (version 1)
//!
//! Plain `#[repr(C)]` data, the same for every mod whatever compiler built it: a [`Header`], then
//! [`MOD_SLOTS`] [`ModSlot`]s, [`EXPORT_SLOTS`] [`ExportSlot`]s and a ring of [`EVENT_SLOTS`]
//! [`EventSlot`]s. Everything after the header is read and written only under the header's lock
//! (a slim reader/writer lock, exclusive). Names are UTF-8, NUL-padded.
//!
//! * A mod takes a mod slot by its package name when it starts (a new copy of the same mod takes
//!   over its slot and bumps the generation), stores its call entry and refreshes its heartbeat
//!   on every hook call.
//! * Exports name the mod slot that owns them; a mod replaces all of its exports at once.
//! * An event is written at `next_seq % EVENT_SLOTS` with its sequence number; each mod reads the
//!   events after the last one it saw.
//!
//! ## Calls
//!
//! A mod's call entry is [`CallFn`]. Arguments and results are [`Args`] in their byte encoding
//! ([`Args::encode`]); on failure the output holds a UTF-8 message.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::ptr::{addr_of, addr_of_mut, read_volatile, write_volatile};

use crate::math::Vec3;
use crate::sys;

/// `"VIPRBUS1"`.
pub const MAGIC: u64 = u64::from_le_bytes(*b"VIPRBUS1");
/// The layout version; mods on another version don't share a bus with this one.
pub const VERSION: u32 = 1;
/// Where the bus may be, tried in order. In the middle of the 47-bit user address space, away from
/// where Windows puts images, heaps and stacks.
pub const ADDRESSES: [usize; 4] = [0x0000_5649_5000_0000, 0x0000_5649_6000_0000, 0x0000_5649_7000_0000, 0x0000_5649_8000_0000];
/// The bytes committed at the address.
pub const SIZE: usize = 256 * 1024;
pub const NAME_LEN: usize = 48;
pub const HELP_LEN: usize = 120;
pub const MOD_SLOTS: usize = 64;
pub const EXPORT_SLOTS: usize = 512;
pub const EVENT_SLOTS: usize = 256;
/// The largest event payload (encoded [`Args`]).
pub const PAYLOAD_LEN: usize = 448;
/// A mod that hasn't had a hook call for this long is taken as not running.
pub const HEARTBEAT_STALE_MS: u64 = 5000;

/// A mod's call entry: runs export `name` (`kind`: [`KIND_EXPORT`] or [`KIND_COMMAND`]) with the
/// encoded `args`, writes the encoded result (or an error message) to `out` (at most `out_cap`
/// bytes) and its length to `*out_len`. Returns one of the `CALL_*` codes.
pub type CallFn = unsafe extern "C" fn(kind: u32, name: *const u8, name_len: usize, args: *const u8, args_len: usize, out: *mut u8, out_cap: usize, out_len: *mut usize) -> i32;

pub const KIND_EXPORT: u8 = 1;
/// An export the console offers as a command.
pub const KIND_COMMAND: u8 = 2;

pub const CALL_OK: i32 = 0;
pub const CALL_NO_EXPORT: i32 = -1;
pub const CALL_BUSY: i32 = -2;
/// The export returned an error; `out` holds the message.
pub const CALL_FAILED: i32 = -3;
pub const CALL_NOT_RUNNING: i32 = -4;
pub const CALL_TOO_LARGE: i32 = -5;
/// The arguments didn't decode.
pub const CALL_BAD_ARGS: i32 = -6;
/// The largest call result.
pub const OUT_LEN: usize = 4096;

#[repr(C)]
pub struct Header {
    pub magic: u64,
    pub version: u32,
    pub size: u32,
    /// SRWLOCK guarding everything below.
    pub lock: usize,
    /// 1 once the creating mod has filled the header.
    pub ready: u32,
    pub _pad: u32,
    pub next_seq: u64,
    pub _reserved: [u64; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ModSlot {
    pub name: [u8; NAME_LEN],
    /// 0 = free.
    pub generation: u32,
    pub _pad: u32,
    pub heartbeat_ms: u64,
    /// [`CallFn`] as an address (0: none).
    pub call: usize,
    pub version: [u8; 16],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ExportSlot {
    /// Index of the owning [`ModSlot`] plus one (0 = free).
    pub owner: u16,
    pub kind: u8,
    pub _pad: [u8; 5],
    pub name: [u8; NAME_LEN],
    pub help: [u8; HELP_LEN],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct EventSlot {
    pub seq: u64,
    /// Index of the sending [`ModSlot`] plus one.
    pub sender: u16,
    pub len: u16,
    pub _pad: u32,
    pub name: [u8; NAME_LEN],
    pub payload: [u8; PAYLOAD_LEN],
}

#[repr(C)]
pub struct Block {
    pub header: Header,
    pub mods: [ModSlot; MOD_SLOTS],
    pub exports: [ExportSlot; EXPORT_SLOTS],
    pub events: [EventSlot; EVENT_SLOTS],
}

const _: () = {
    assert!(core::mem::size_of::<Header>() == 64);
    assert!(core::mem::size_of::<ModSlot>() == 88);
    assert!(core::mem::size_of::<ExportSlot>() == 176);
    assert!(core::mem::size_of::<EventSlot>() == 512);
    assert!(core::mem::size_of::<Block>() <= SIZE);
};

/// Copies `s` into a NUL-padded name field (cut at a character boundary to fit).
pub fn put_name<const N: usize>(field: &mut [u8; N], s: &str) {
    *field = [0; N];
    let mut n = s.len().min(N - 1);
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    field[..n].copy_from_slice(&s.as_bytes()[..n]);
}

/// The text of a NUL-padded name field.
pub fn name_of(field: &[u8]) -> &str {
    let n = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    core::str::from_utf8(&field[..n]).unwrap_or("")
}

/// Whether a name fits a name field: 1 to `NAME_LEN - 1` bytes, no NUL.
pub fn name_ok(s: &str) -> bool {
    !s.is_empty() && s.len() < NAME_LEN && !s.contains('\0')
}

// --- Finding the bus -------------------------------------------------------------------------------

/// The bus, locked while this lives.
pub struct Locked {
    block: *mut Block,
}

impl Locked {
    pub fn block(&mut self) -> &mut Block {
        // SAFETY: the lock is held; the block is committed for the life of the process.
        unsafe { &mut *self.block }
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        // SAFETY: we hold it.
        unsafe { sys::srw_release(addr_of_mut!((*self.block).header.lock)) };
    }
}

/// A handle to the shared block.
#[derive(Clone, Copy)]
pub struct Bus {
    block: *mut Block,
    /// Our mod slot (index), once registered.
    pub me: Option<usize>,
}

/// Why there is no bus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoBus {
    /// The game imports no `VirtualAlloc` / `VirtualQueryEx`.
    NoImports,
    /// Every address is taken by something else (or by a bus of another version).
    NoAddress,
}

impl Bus {
    /// Finds the bus, creating it if this is the first mod. Call once, on the home thread.
    pub fn open() -> Result<Self, NoBus> {
        for &addr in &ADDRESSES {
            if sys::alloc_at(addr, SIZE) {
                // We created it: fill the header, then mark it ready.
                let b = addr as *mut Block;
                // SAFETY: freshly committed, zeroed, ours.
                unsafe {
                    write_volatile(addr_of_mut!((*b).header.magic), MAGIC);
                    write_volatile(addr_of_mut!((*b).header.version), VERSION);
                    write_volatile(addr_of_mut!((*b).header.size), SIZE as u32);
                    write_volatile(addr_of_mut!((*b).header.next_seq), 1);
                    core::sync::atomic::fence(core::sync::atomic::Ordering::Release);
                    write_volatile(addr_of_mut!((*b).header.ready), 1);
                }
                return Ok(Self { block: b, me: None });
            }
            let Some(r) = sys::query(addr) else { return Err(NoBus::NoImports) };
            if !r.writable() || r.base != addr || r.size < SIZE {
                continue; // free (and VirtualAlloc refused it anyway) or someone else's
            }
            let b = addr as *mut Block;
            // A bus being created by another mod right now: wait for its header (briefly).
            for _ in 0..50 {
                // SAFETY: committed read-write memory (checked above).
                let (magic, ready) = unsafe { (read_volatile(addr_of!((*b).header.magic)), read_volatile(addr_of!((*b).header.ready))) };
                if magic != 0 && magic != MAGIC {
                    break;
                }
                if magic == MAGIC && ready == 1 {
                    core::sync::atomic::fence(core::sync::atomic::Ordering::Acquire);
                    // SAFETY: as above.
                    let version = unsafe { read_volatile(addr_of!((*b).header.version)) };
                    if version != VERSION {
                        break;
                    }
                    return Ok(Self { block: b, me: None });
                }
                sys::sleep_ms(1);
            }
        }
        Err(NoBus::NoAddress)
    }

    /// The bus's address (for the log).
    pub fn address(&self) -> usize {
        self.block as usize
    }

    pub fn lock(&self) -> Locked {
        // SAFETY: the block lives for the process; the lock word is an SRWLOCK.
        unsafe { sys::srw_acquire(addr_of_mut!((*self.block).header.lock)) };
        Locked { block: self.block }
    }

    /// Takes (or takes over) the mod slot named `name`. Returns the slot and its generation.
    pub fn register(&mut self, name: &str, version: &str, call: CallFn, now: u64) -> Option<(usize, u32)> {
        let mut l = self.lock();
        let b = l.block();
        let found = b.mods.iter().position(|m| m.generation != 0 && name_of(&m.name) == name);
        let i = found.or_else(|| b.mods.iter().position(|m| m.generation == 0))?;
        let m = &mut b.mods[i];
        put_name(&mut m.name, name);
        put_name(&mut m.version, version);
        m.generation = m.generation.wrapping_add(1).max(1);
        m.heartbeat_ms = now;
        m.call = call as usize;
        let generation = m.generation;
        drop(l);
        self.me = Some(i);
        Some((i, generation))
    }

    /// Refreshes our heartbeat (no lock: one aligned 8-byte store).
    pub fn beat(&self, now: u64) {
        if let Some(i) = self.me {
            // SAFETY: our own slot; a reader sees the old or the new value.
            unsafe { write_volatile(addr_of_mut!((*self.block).mods[i].heartbeat_ms), now) };
        }
    }

    /// Replaces all of our exports with `list` (`(kind, name, help)`). Returns how many fit.
    pub fn set_exports(&self, list: &[(u8, &str, &str)]) -> usize {
        let Some(me) = self.me else { return 0 };
        let owner = me as u16 + 1;
        let mut l = self.lock();
        let b = l.block();
        for e in b.exports.iter_mut().filter(|e| e.owner == owner) {
            e.owner = 0;
        }
        let mut n = 0;
        for &(kind, name, help) in list {
            let Some(e) = b.exports.iter_mut().find(|e| e.owner == 0) else { break };
            e.owner = owner;
            e.kind = kind;
            put_name(&mut e.name, name);
            put_name(&mut e.help, help);
            n += 1;
        }
        n
    }

    /// Every export of every mod: `(mod name, kind, export name, help, running)`.
    pub fn exports(&self, now: u64) -> Vec<ExportInfo> {
        let mut l = self.lock();
        let b = l.block();
        let mut out = Vec::new();
        for e in b.exports.iter().filter(|e| e.owner != 0) {
            let Some(m) = b.mods.get(e.owner as usize - 1) else { continue };
            out.push(ExportInfo {
                module: name_of(&m.name).to_string(),
                kind: e.kind,
                name: name_of(&e.name).to_string(),
                help: name_of(&e.help).to_string(),
                running: m.generation != 0 && now.saturating_sub(m.heartbeat_ms) < HEARTBEAT_STALE_MS,
            });
        }
        out
    }

    /// Every mod on the bus: `(name, version, running)`.
    pub fn mods(&self, now: u64) -> Vec<(String, String, bool)> {
        let mut l = self.lock();
        let b = l.block();
        b.mods
            .iter()
            .filter(|m| m.generation != 0)
            .map(|m| (name_of(&m.name).to_string(), name_of(&m.version).to_string(), now.saturating_sub(m.heartbeat_ms) < HEARTBEAT_STALE_MS))
            .collect()
    }

    /// The call entry of the running mod `name` (`None`: unknown, not running, or its code is no
    /// longer mapped).
    pub fn entry(&self, name: &str, now: u64) -> Option<CallFn> {
        let call = {
            let mut l = self.lock();
            let b = l.block();
            let m = b.mods.iter().find(|m| m.generation != 0 && name_of(&m.name) == name)?;
            if now.saturating_sub(m.heartbeat_ms) >= HEARTBEAT_STALE_MS || m.call == 0 {
                return None;
            }
            m.call
        };
        // A mod unloaded by a development tool may have had its memory freed.
        if !sys::query(call).is_some_and(|r| r.executable()) {
            return None;
        }
        // SAFETY: the address a mod registered as its `CallFn`, still executable.
        Some(unsafe { core::mem::transmute::<usize, CallFn>(call) })
    }

    /// The sequence number the next event will get.
    pub fn next_seq(&self) -> u64 {
        let mut l = self.lock();
        l.block().header.next_seq
    }

    /// Posts an event. `false` if the payload is too large or the name doesn't fit.
    pub fn post(&self, name: &str, payload: &[u8]) -> bool {
        if payload.len() > PAYLOAD_LEN || !name_ok(name) {
            return false;
        }
        let sender = self.me.map_or(0, |i| i as u16 + 1);
        let mut l = self.lock();
        let b = l.block();
        let seq = b.header.next_seq;
        let e = &mut b.events[(seq % EVENT_SLOTS as u64) as usize];
        e.seq = seq;
        e.sender = sender;
        e.len = payload.len() as u16;
        put_name(&mut e.name, name);
        e.payload[..payload.len()].copy_from_slice(payload);
        b.header.next_seq = seq + 1;
        true
    }

    /// The events from `*since` on: `(name, sender mod name, payload)`. Advances `*since`; returns
    /// how many were overwritten before they could be read, too.
    pub fn read(&self, since: &mut u64) -> (Vec<RawEvent>, u64) {
        let mut l = self.lock();
        let b = l.block();
        let next = b.header.next_seq;
        let mut lost = 0;
        if next.saturating_sub(*since) > EVENT_SLOTS as u64 {
            lost = next - *since - EVENT_SLOTS as u64;
            *since = next - EVENT_SLOTS as u64;
        }
        let mut out = Vec::new();
        while *since < next {
            let e = &b.events[(*since % EVENT_SLOTS as u64) as usize];
            if e.seq == *since {
                let sender = (e.sender as usize).checked_sub(1).and_then(|i| b.mods.get(i)).map_or("", |m| name_of(&m.name));
                out.push(RawEvent {
                    name: name_of(&e.name).to_string(),
                    sender: sender.to_string(),
                    payload: e.payload[..(e.len as usize).min(PAYLOAD_LEN)].to_vec(),
                });
            }
            *since += 1;
        }
        (out, lost)
    }
}

/// An event as read from the bus.
#[derive(Clone, Debug, PartialEq)]
pub struct RawEvent {
    pub name: String,
    pub sender: String,
    pub payload: Vec<u8>,
}

/// An export as listed by [`Bus::exports`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportInfo {
    pub module: String,
    pub kind: u8,
    pub name: String,
    pub help: String,
    /// Whether its mod is running (has had a hook call lately).
    pub running: bool,
}

// --- Values ----------------------------------------------------------------------------------------

/// One argument of an event, an export call or a command.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(String),
    Vec3(Vec3),
}

impl Value {
    /// The value as a whole number (an integral float counts).
    pub fn as_i64(&self) -> Option<i64> {
        match *self {
            Value::Int(i) => Some(i),
            Value::Float(f) if f.abs() < 9.0e15 && (f as i64) as f64 == f => Some(f as i64),
            _ => None,
        }
    }
    /// The value as a number (an integer counts).
    pub fn as_f64(&self) -> Option<f64> {
        match *self {
            Value::Int(i) => Some(i as f64),
            Value::Float(f) => Some(f),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match *self {
            Value::Bool(b) => Some(b),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_vec3(&self) -> Option<Vec3> {
        match *self {
            Value::Vec3(v) => Some(v),
            _ => None,
        }
    }

    /// Reads a console word: an integer (`0x` hex too), a number, `true`/`false`, or else text.
    pub fn parse_word(w: &str) -> Value {
        if let Ok(i) = w.parse::<i64>() {
            return Value::Int(i);
        }
        if let Some(h) = w.strip_prefix("0x").or_else(|| w.strip_prefix("0X")) {
            if let Ok(i) = u64::from_str_radix(h, 16) {
                return Value::Int(i as i64);
            }
        }
        if let Ok(f) = w.parse::<f64>() {
            if f.is_finite() && w.bytes().any(|b| b.is_ascii_digit()) {
                return Value::Float(f);
            }
        }
        match w {
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            _ => Value::Str(w.to_string()),
        }
    }
}

impl core::fmt::Display for Value {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Value::Int(i) => write!(f, "{i}"),
            Value::Float(x) => write!(f, "{x}"),
            Value::Bool(b) => write!(f, "{b}"),
            Value::Str(s) => f.write_str(s),
            Value::Vec3(v) => write!(f, "({:.2}, {:.2}, {:.2})", v.x, v.y, v.z),
        }
    }
}

macro_rules! value_from {
    ($($t:ty => $v:ident $(as $c:ty)?),* $(,)?) => {
        $(impl From<$t> for Value {
            fn from(x: $t) -> Self { Value::$v(x $(as $c)?) }
        })*
    };
}
value_from!(i64 => Int, i32 => Int as i64, u32 => Int as i64, u16 => Int as i64, u8 => Int as i64, f64 => Float, f32 => Float as f64, bool => Bool, String => Str, Vec3 => Vec3);

impl From<&str> for Value {
    fn from(s: &str) -> Self {
        Value::Str(s.to_string())
    }
}

impl From<usize> for Value {
    fn from(x: usize) -> Self {
        Value::Int(x as i64)
    }
}

/// Arguments: a list of [`Value`]s.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Args(pub Vec<Value>);

const TAG_INT: u8 = 1;
const TAG_FLOAT: u8 = 2;
const TAG_BOOL: u8 = 3;
const TAG_STR: u8 = 4;
const TAG_VEC3: u8 = 5;

impl Args {
    pub fn new() -> Self {
        Self(Vec::new())
    }

    /// Adds a value (builder style).
    pub fn with(mut self, v: impl Into<Value>) -> Self {
        self.0.push(v.into());
        self
    }

    pub fn push(&mut self, v: impl Into<Value>) {
        self.0.push(v.into());
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn get(&self, i: usize) -> Option<&Value> {
        self.0.get(i)
    }
    pub fn int(&self, i: usize) -> Option<i64> {
        self.get(i)?.as_i64()
    }
    pub fn float(&self, i: usize) -> Option<f64> {
        self.get(i)?.as_f64()
    }
    pub fn bool(&self, i: usize) -> Option<bool> {
        self.get(i)?.as_bool()
    }
    pub fn str(&self, i: usize) -> Option<&str> {
        self.get(i)?.as_str()
    }
    pub fn vec3(&self, i: usize) -> Option<Vec3> {
        self.get(i)?.as_vec3()
    }
    pub fn iter(&self) -> impl Iterator<Item = &Value> {
        self.0.iter()
    }

    /// Splits a console line's arguments on spaces, reading each word with [`Value::parse_word`].
    pub fn parse_words(line: &str) -> Self {
        Self(line.split_whitespace().map(Value::parse_word).collect())
    }

    /// The byte encoding mods exchange: per value a tag byte, then i64 / f64 (8 bytes LE), a bool
    /// byte, a string (u16 LE length, UTF-8) or a position (3 × f32 LE).
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for v in &self.0 {
            match v {
                Value::Int(i) => {
                    out.push(TAG_INT);
                    out.extend_from_slice(&i.to_le_bytes());
                }
                Value::Float(f) => {
                    out.push(TAG_FLOAT);
                    out.extend_from_slice(&f.to_le_bytes());
                }
                Value::Bool(b) => out.extend_from_slice(&[TAG_BOOL, *b as u8]),
                Value::Str(s) => {
                    let mut n = s.len().min(u16::MAX as usize);
                    while !s.is_char_boundary(n) {
                        n -= 1;
                    }
                    out.push(TAG_STR);
                    out.extend_from_slice(&(n as u16).to_le_bytes());
                    out.extend_from_slice(&s.as_bytes()[..n]);
                }
                Value::Vec3(p) => {
                    out.push(TAG_VEC3);
                    for c in [p.x, p.y, p.z] {
                        out.extend_from_slice(&c.to_le_bytes());
                    }
                }
            }
        }
        out
    }

    /// Reads [`Args::encode`]'s bytes back; `None` if they are malformed.
    pub fn decode(mut b: &[u8]) -> Option<Self> {
        fn take<'a>(b: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
            if b.len() < n {
                return None;
            }
            let (h, t) = b.split_at(n);
            *b = t;
            Some(h)
        }
        let mut out = Vec::new();
        while let Some(&tag) = b.first() {
            b = &b[1..];
            out.push(match tag {
                TAG_INT => Value::Int(i64::from_le_bytes(take(&mut b, 8)?.try_into().ok()?)),
                TAG_FLOAT => Value::Float(f64::from_le_bytes(take(&mut b, 8)?.try_into().ok()?)),
                TAG_BOOL => Value::Bool(take(&mut b, 1)?[0] != 0),
                TAG_STR => {
                    let n = u16::from_le_bytes(take(&mut b, 2)?.try_into().ok()?) as usize;
                    Value::Str(core::str::from_utf8(take(&mut b, n)?).ok()?.to_string())
                }
                TAG_VEC3 => {
                    let p = take(&mut b, 12)?;
                    let f = |i: usize| f32::from_le_bytes([p[i], p[i + 1], p[i + 2], p[i + 3]]);
                    Value::Vec3(Vec3::new(f(0), f(4), f(8)))
                }
                _ => return None,
            });
        }
        Some(Self(out))
    }
}

impl core::fmt::Display for Args {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        for (i, v) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(" ")?;
            }
            write!(f, "{v}")?;
        }
        Ok(())
    }
}

impl<T: Into<Value>> FromIterator<T> for Args {
    fn from_iter<I: IntoIterator<Item = T>>(it: I) -> Self {
        Self(it.into_iter().map(Into::into).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args_round_trip() {
        let a = Args::new().with(-5i64).with(2.5f64).with(true).with("héllo").with(Vec3::new(1.0, 2.0, 3.0)).with(7u32);
        let b = Args::decode(&a.encode()).unwrap();
        assert_eq!(a, b);
        assert_eq!(b.int(0), Some(-5));
        assert_eq!(b.float(1), Some(2.5));
        assert_eq!(b.int(1), None);
        assert_eq!(b.float(5), Some(7.0), "an integer reads as a number");
        assert_eq!(b.str(3), Some("héllo"));
        assert_eq!(b.vec3(4), Some(Vec3::new(1.0, 2.0, 3.0)));
        assert_eq!(Args::decode(&[]).unwrap(), Args::new());
        assert!(Args::decode(&[9]).is_none());
        assert!(Args::decode(&[TAG_STR, 5, 0, b'a']).is_none());
        assert!(Args::decode(&[TAG_INT, 1, 2]).is_none());
    }

    #[test]
    fn console_words() {
        let a = Args::parse_words("  tp -12.5 30 home true 1e3x ");
        assert_eq!(
            a.0,
            vec![
                Value::Str("tp".into()),
                Value::Float(-12.5),
                Value::Int(30),
                Value::Str("home".into()),
                Value::Bool(true),
                Value::Str("1e3x".into())
            ]
        );
        assert_eq!(Value::parse_word("inf"), Value::Str("inf".into()));
        assert_eq!(Value::parse_word("0xA4D3299C"), Value::Int(0xA4D3_299C));
        assert_eq!(Value::parse_word("0xzz"), Value::Str("0xzz".into()));
        assert_eq!(Value::parse_word("nan"), Value::Str("nan".into()));
        assert_eq!(a.to_string(), "tp -12.5 30 home true 1e3x");
    }

    #[test]
    fn names() {
        let mut f = [0u8; 8];
        put_name(&mut f, "abcdefghij");
        assert_eq!(name_of(&f), "abcdefg");
        put_name(&mut f, "aé");
        assert_eq!(name_of(&f), "aé");
        put_name(&mut f, "abcdefé");
        assert_eq!(name_of(&f), "abcdef", "cut at a character boundary");
        assert!(name_ok("x") && !name_ok("") && !name_ok(&"x".repeat(NAME_LEN)));
    }

    /// The bus logic on plain memory (no OS): registration, exports, the event ring.
    #[test]
    fn ring_and_slots_on_plain_memory() {
        // A heap block stands in for the committed memory; the lock calls are no-ops on the host.
        let mut mem: Vec<u64> = alloc::vec![0; SIZE / 8];
        let b = mem.as_mut_ptr() as *mut Block;
        unsafe {
            (*b).header.magic = MAGIC;
            (*b).header.version = VERSION;
            (*b).header.next_seq = 1;
            (*b).header.ready = 1;
        }
        unsafe extern "C" fn nothing(_: u32, _: *const u8, _: usize, _: *const u8, _: usize, _: *mut u8, _: usize, _: *mut usize) -> i32 {
            0
        }
        let mut a = Bus { block: b, me: None };
        let mut c = Bus { block: b, me: None };
        assert_eq!(a.register("mod_a", "1.0", nothing, 100), Some((0, 1)));
        assert_eq!(c.register("mod_c", "2.0", nothing, 100), Some((1, 1)));
        assert_eq!(a.register("mod_a", "1.1", nothing, 200), Some((0, 2)), "a new copy takes over");
        assert_eq!(a.set_exports(&[(KIND_EXPORT, "count", "how many"), (KIND_COMMAND, "tp", "x y z")]), 2);
        assert_eq!(c.set_exports(&[(KIND_EXPORT, "ping", "")]), 1);
        assert_eq!(a.set_exports(&[(KIND_EXPORT, "count", "how many")]), 1, "replaces, doesn't add");
        let ex = a.exports(1000);
        assert_eq!(ex.len(), 2);
        assert!(ex.iter().any(|e| e.module == "mod_a" && e.name == "count" && e.help == "how many" && e.running));
        assert!(!a.exports(100_000).iter().any(|e| e.running), "stale heartbeats");
        let mods = a.mods(1000);
        assert_eq!(mods[0], ("mod_a".into(), "1.1".into(), true));

        let mut seen = a.next_seq();
        assert!(c.post("hello", &Args::new().with(1i64).encode()));
        assert!(!c.post("big", &[0; PAYLOAD_LEN + 1]));
        let (ev, lost) = a.read(&mut seen);
        assert_eq!(lost, 0);
        assert_eq!(ev.len(), 1);
        assert_eq!((ev[0].name.as_str(), ev[0].sender.as_str()), ("hello", "mod_c"));
        assert_eq!(Args::decode(&ev[0].payload).unwrap().int(0), Some(1));
        for i in 0..(EVENT_SLOTS + 10) {
            assert!(a.post("n", &[TAG_INT, i as u8, 0, 0, 0, 0, 0, 0, 0]));
        }
        let (ev, lost) = c.read(&mut seen);
        assert_eq!(lost, 10);
        assert_eq!(ev.len(), EVENT_SLOTS);
        assert_eq!(ev[0].payload[1], 10, "the oldest left in the ring");
        assert_eq!(a.read(&mut seen).0.len(), 0);
    }
}
