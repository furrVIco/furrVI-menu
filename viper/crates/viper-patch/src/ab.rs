//! A/B test groups: which test releases an installed copy takes.
//!
//! Every computer has a fixed group, four hex digits (`0000` to `ffff`): the first two bytes of the
//! SHA-256 of the machine's ID (Windows' `MachineGuid`) and a VIper-specific label, so the group
//! can't be traced back to the ID and the same computer lands in the same group after a reinstall.
//! Without a machine ID, a random value kept in the VIper folder stands in for it.
//!
//! The group is never sent anywhere. Every copy downloads the same signed manifest and picks for
//! itself: a release in the manifest's `[[test]]` list names the groups it is for
//! (`groups = ["0000-3fff", "a7c0"]`: hex ranges, both ends included, or single groups), and a copy
//! whose group is in one of them takes it if it is newer than the release for everyone. A quarter
//! of all copies is `0000-3fff`, one in 256 is `0000-00ff`, one in 65,536 is a single group.

use sha2::{Digest, Sha256};

/// Overrides the group (four hex digits), to try a test release on purpose.
pub const GROUP_ENV: &str = "VIPER_AB_TEST_GROUP";
const LABEL: &[u8] = b"viper ab test group v1\0";

/// The group of a computer whose ID (or stored random value) is `id`.
pub fn group_of(id: &str) -> u16 {
    let mut h = Sha256::new();
    h.update(LABEL);
    h.update(id.trim().to_ascii_lowercase().as_bytes());
    let d = h.finalize();
    u16::from_be_bytes([d[0], d[1]])
}

/// `"3fff"` as 0x3fff: exactly four hex digits.
pub fn parse_group(s: &str) -> Result<u16, String> {
    let s = s.trim();
    if s.len() != 4 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("A/B test group `{s}`: give four hex digits, 0000 to ffff"));
    }
    u16::from_str_radix(s, 16).map_err(|e| e.to_string())
}

/// `"0000-3fff"` as (0x0000, 0x3fff), `"a7c0"` as (0xa7c0, 0xa7c0).
pub fn parse_range(s: &str) -> Result<(u16, u16), String> {
    let (lo, hi) = match s.split_once('-') {
        Some((lo, hi)) => (parse_group(lo)?, parse_group(hi)?),
        None => {
            let g = parse_group(s)?;
            (g, g)
        }
    };
    if lo > hi {
        return Err(format!("A/B test groups `{s}`: the range runs backwards"));
    }
    Ok((lo, hi))
}

/// Whether `group` is in one of `ranges` (which were checked when the manifest was read; a bad
/// one matches nothing).
pub fn in_ranges(ranges: &[String], group: u16) -> bool {
    ranges
        .iter()
        .filter_map(|r| parse_range(r).ok())
        .any(|(lo, hi)| (lo..=hi).contains(&group))
}

/// This computer's ID, when it has one.
pub fn machine_id() -> Option<String> {
    imp::machine_id().filter(|id| !id.trim().is_empty())
}

/// A new random value to stand in for a missing machine ID.
pub fn random_id() -> String {
    let mut b = [0u8; 16];
    if getrandom::getrandom(&mut b).is_err() {
        // Only spreads computers over groups; it needn't be secret.
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let mut h = Sha256::new();
        h.update(t.to_le_bytes());
        h.update(std::process::id().to_le_bytes());
        b.copy_from_slice(&h.finalize()[..16]);
    }
    crate::signed::hex(&b)
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::ptr::null_mut;

    const HKEY_LOCAL_MACHINE: isize = 0x8000_0002u32 as i32 as isize;
    const RRF_RT_REG_SZ: u32 = 0x2;
    /// The 64-bit view, also from a 32-bit program.
    const RRF_SUBKEY_WOW6464KEY: u32 = 0x1_0000;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegGetValueW(
            key: isize,
            subkey: *const u16,
            value: *const u16,
            flags: u32,
            kind: *mut u32,
            data: *mut c_void,
            size: *mut u32,
        ) -> i32;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    pub fn machine_id() -> Option<String> {
        let (key, value) = (wide("SOFTWARE\\Microsoft\\Cryptography"), wide("MachineGuid"));
        let mut buf = [0u16; 128];
        let mut size = std::mem::size_of_val(&buf) as u32;
        // SAFETY: `buf` holds `size` bytes; the call writes at most that and a terminating NUL.
        let r = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
                null_mut(),
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if r != 0 {
            return None;
        }
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..n]))
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn machine_id() -> Option<String> {
        std::fs::read_to_string("/etc/machine-id").ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(parse_range("0000-3fff"), Ok((0, 0x3fff)));
        assert_eq!(parse_range("A7C0"), Ok((0xa7c0, 0xa7c0)));
        assert_eq!(parse_range("0000-ffff"), Ok((0, 0xffff)));
        for bad in [
            "",
            "00",
            "3f",
            "00-3f",
            "10000",
            "3fff-0000",
            "0x10",
            "g000",
            "0000-",
            "-3fff",
            "0000-3fff-7fff",
            " 000-3fff",
        ] {
            assert!(parse_range(bad).is_err(), "{bad}");
        }
        let r = vec!["0000-0fff".to_string(), "8000".to_string()];
        assert!(in_ranges(&r, 0) && in_ranges(&r, 0x0fff) && in_ranges(&r, 0x8000));
        assert!(!in_ranges(&r, 0x1000) && !in_ranges(&r, 0x7fff) && !in_ranges(&r, 0x8001));
        assert!(!in_ranges(&[], 0));
    }

    #[test]
    fn groups_are_fixed_and_spread() {
        let id = "4c4c4544-0000-1000-8000-000000000000";
        assert_eq!(group_of(id), group_of(id));
        assert_eq!(group_of(id), group_of(&format!(" {} \n", id.to_uppercase())));
        let quarters = (0..4000).fold([0u32; 4], |mut q, i| {
            q[usize::from(group_of(&format!("machine {i}")) >> 14)] += 1;
            q
        });
        assert!(quarters.iter().all(|&n| (850..1150).contains(&n)), "{quarters:?}");
        assert_ne!(random_id(), random_id());
    }
}
