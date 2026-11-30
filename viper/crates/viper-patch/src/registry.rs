//! Mirrors listed in a smart contract: a second way to reach releases and the store when the main
//! source (GitHub) can't be reached.
//!
//! The contract (`contracts/StringSetPublisher.sol`, deployed on Base, an Ethereum L2) holds a
//! list of strings that only its owner can change. Each is a mirror: an http(s) folder serving the
//! same file names as a release (`update-v1.toml`, `store-v1.toml`, their `.sig` files, the
//! release zip and the store's mods). An entry is a full URL (`https://dl.example.org/viper`), or
//! a bare address or host name, optionally with a port and a path (`203.0.113.7`,
//! `mirror.example.org:8080/viper`), which is read as plain `http://`.
//!
//! Reading the list needs no wallet and no key: it is a JSON-RPC `eth_call` of `getAll()` to a
//! public Base endpoint, sent with the same `curl` as every other download.
//!
//! Neither the contract, the RPC endpoint nor a mirror is trusted with anything but availability.
//! Whatever comes from a mirror goes through the same checks as from the main source: documents
//! must carry a release-key signature and must not be expired, and files must match the size and
//! SHA-256 that a signed document gives. A lying endpoint or a hostile mirror can therefore only
//! withhold updates, never install anything.
//!
//! The list is only read when the main source fails, at most once per run.

use std::sync::OnceLock;

use crate::fetch;

/// The deployed contract on Base. Empty: none deployed yet, so there are no mirrors (unless
/// [`ADDRESS_ENV`] names one).
pub const REGISTRY_ADDRESS: &str = "";
/// Overrides [`REGISTRY_ADDRESS`] (`0x` and 40 hex digits); `off` turns the mirrors off.
pub const ADDRESS_ENV: &str = "VIPER_REGISTRY";
/// Public Base JSON-RPC endpoints, tried in order.
pub const RPC_URLS: &[&str] = &[
    "https://mainnet.base.org",
    "https://base-rpc.publicnode.com",
    "https://base.llamarpc.com",
];
/// Overrides [`RPC_URLS`] with one endpoint (an Alchemy or Chainstack URL, say).
pub const RPC_ENV: &str = "VIPER_REGISTRY_RPC";
/// `getAll()`: the first 4 bytes of its Keccak-256.
const GET_ALL_SELECTOR: &str = "53ed5143";
/// At most this many mirrors are used, however many the contract lists.
pub const MAX_MIRRORS: usize = 8;
/// Longest entry accepted.
const MAX_ENTRY: usize = 512;
/// Largest RPC answer accepted.
const MAX_RESPONSE: u64 = 64 << 10;

/// What the contract lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    /// The mirrors, as http(s) folder URLs without a trailing `/`.
    pub mirrors: Vec<String>,
    /// The Base block the list was read at.
    pub block: u64,
}

/// The contract address in use, or `None` when mirrors are off.
pub fn address() -> Option<String> {
    let a = match std::env::var(ADDRESS_ENV) {
        Ok(v) if v.trim().eq_ignore_ascii_case("off") => return None,
        Ok(v) if !v.trim().is_empty() => v.trim().to_string(),
        _ => REGISTRY_ADDRESS.to_string(),
    };
    is_address(&a).then_some(a)
}

fn is_address(a: &str) -> bool {
    a.len() == 42 && a.starts_with("0x") && a[2..].bytes().all(|b| b.is_ascii_hexdigit())
}

fn rpc_urls() -> Vec<String> {
    match std::env::var(RPC_ENV) {
        Ok(u) if fetch::is_web_url(&u) => vec![u],
        _ => RPC_URLS.iter().map(|s| s.to_string()).collect(),
    }
}

/// Reads the contract at `address` through the first endpoint that answers.
pub fn read(address: &str) -> Result<Listing, String> {
    if !is_address(address) {
        return Err(format!("{address}: not a contract address"));
    }
    let body =
        format!(r#"{{"jsonrpc":"2.0","id":1,"method":"eth_call","params":[{{"to":"{address}","data":"0x{GET_ALL_SELECTOR}"}},"latest"]}}"#);
    let mut errors = Vec::new();
    for rpc in rpc_urls() {
        match fetch::post_json(&rpc, &body, MAX_RESPONSE)
            .and_then(|r| rpc_result(&r))
            .and_then(|d| decode_get_all(&d))
        {
            Ok((entries, block)) => {
                let mirrors = entries.iter().filter_map(|e| mirror_url(e)).take(MAX_MIRRORS).collect();
                return Ok(Listing { mirrors, block });
            }
            Err(e) => errors.push(format!("{rpc}: {e}")),
        }
    }
    Err(format!("cannot read the mirror list ({})", errors.join("; ")))
}

/// The mirrors, read from the chain once per run (empty when off or unreadable; the first caller's
/// `log` hears why).
pub fn mirrors(log: fn(&str)) -> &'static [String] {
    static LIST: OnceLock<Vec<String>> = OnceLock::new();
    LIST.get_or_init(|| {
        if cfg!(test) {
            return Vec::new();
        }
        let Some(addr) = address() else { return Vec::new() };
        log("VIper: the main source failed; reading the mirror list");
        match read(&addr) {
            Ok(l) if l.mirrors.is_empty() => {
                log("VIper: the mirror list is empty");
                Vec::new()
            }
            Ok(l) => l.mirrors,
            Err(e) => {
                log(&format!("VIper: {e}"));
                Vec::new()
            }
        }
    })
}

/// An entry as a folder URL: `http(s)://...` kept as it is, anything else read as `http://`.
/// Entries with spaces, control characters or quotes, or that are too long, are ignored.
pub fn mirror_url(entry: &str) -> Option<String> {
    let e = entry.trim();
    if e.is_empty() || e.len() > MAX_ENTRY || e.chars().any(|c| c.is_whitespace() || c.is_control() || "\"'<>\\`".contains(c)) {
        return None;
    }
    let url = if fetch::is_web_url(e) {
        e.to_string()
    } else if e.contains("://") {
        return None;
    } else {
        format!("http://{e}")
    };
    let url = url.trim_end_matches('/').to_string();
    let host = url.split("://").nth(1)?.split(['/', '?', '#']).next()?;
    (!host.is_empty() && !host.contains('@')).then_some(url)
}

/// The `result` of a JSON-RPC answer, as bytes.
fn rpc_result(resp: &[u8]) -> Result<Vec<u8>, String> {
    let text = std::str::from_utf8(resp).map_err(|_| "the answer is not text".to_string())?;
    let Some(at) = text.find("\"result\"") else {
        let msg = text.find("\"message\"").map(|i| &text[i..]).unwrap_or(text);
        return Err(format!("error: {}", msg.chars().take(200).collect::<String>()));
    };
    let rest = text[at + 8..]
        .trim_start()
        .strip_prefix(':')
        .ok_or("malformed answer")?
        .trim_start();
    let hex = rest.strip_prefix("\"0x").ok_or("the result is not hex")?;
    let end = hex.find('"').ok_or("malformed answer")?;
    from_hex(&hex[..end])
}

fn from_hex(h: &str) -> Result<Vec<u8>, String> {
    if !h.len().is_multiple_of(2) {
        return Err("odd-length hex".into());
    }
    (0..h.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&h[i..i + 2], 16).map_err(|_| "bad hex".to_string()))
        .collect()
}

/// Decodes the ABI encoding of `(string[] values, uint256 blockHeight)`.
pub fn decode_get_all(d: &[u8]) -> Result<(Vec<String>, u64), String> {
    const BAD: &str = "the contract's answer is not (string[], uint256)";
    let word = |at: usize| -> Result<u64, String> {
        let w = d.get(at..at.checked_add(32).ok_or(BAD)?).ok_or(BAD)?;
        if w[..24].iter().any(|&b| b != 0) {
            return Err(BAD.into());
        }
        Ok(u64::from_be_bytes(w[24..].try_into().expect("8 bytes")))
    };
    let usize_at = |at: usize| -> Result<usize, String> { usize::try_from(word(at)?).map_err(|_| BAD.to_string()) };
    if d.len() < 64 {
        return Err(if d.is_empty() {
            "no mirror list at that address (no contract, or not this one)".into()
        } else {
            BAD.into()
        });
    }
    let arr = usize_at(0)?;
    let block = word(32)?;
    let n = usize_at(arr)?;
    let base = arr.checked_add(32).ok_or(BAD)?;
    // Each element needs at least its offset and length words.
    if n > d.len() / 64 {
        return Err(BAD.into());
    }
    let mut out = Vec::with_capacity(n.min(MAX_MIRRORS * 4));
    for i in 0..n {
        let s = base.checked_add(usize_at(base + 32 * i)?).ok_or(BAD)?;
        let len = usize_at(s)?;
        let start = s.checked_add(32).ok_or(BAD)?;
        let bytes = d.get(start..start.checked_add(len).ok_or(BAD)?).ok_or(BAD)?;
        // Not UTF-8: not an address anyone meant; skip it rather than lose the rest.
        out.push(String::from_utf8(bytes.to_vec()).unwrap_or_default());
    }
    Ok((out, block))
}

/// Downloads a signed document and its `.sig` from `url`, or, if that fails, from the first mirror
/// that has both (under the same file name). Both always come from one place. When `url` itself
/// answers 404, the main source is up but has published no such document: that error (see
/// [`fetch::is_not_found`]) is returned as it is, without asking the mirrors.
pub fn get_signed(url: &str, max: u64, max_sig: u64, log: fn(&str)) -> Result<(Vec<u8>, Vec<u8>), String> {
    let both = |u: &str| Ok((fetch::get(u, max)?, fetch::get(&format!("{u}.sig"), max_sig)?));
    let doc = match fetch::get(url, max) {
        Err(e) if fetch::is_not_found(&e) => return Err(e),
        other => other,
    };
    let first = doc.and_then(|d| Ok((d, fetch::get(&format!("{url}.sig"), max_sig)?)));
    first.or_else(|main| {
        let alt = on_mirrors(mirrors(log), file_name(url));
        if alt.is_empty() {
            return Err(main);
        }
        fetch::first_ok(&alt, both).map_err(|e| format!("{main}; mirrors: {e}"))
    })
}

/// [`fetch::get_checked`] from `url`, or, if that fails, from the mirrors (under the same file
/// name). What a mirror sends is held to the same size and SHA-256.
pub fn get_checked(url: &str, size: u64, sha256: &str, log: fn(&str)) -> Result<Vec<u8>, String> {
    fetch::get_checked(url, size, sha256).or_else(|main| {
        let alt = on_mirrors(mirrors(log), file_name(url));
        if alt.is_empty() {
            return Err(main);
        }
        fetch::get_checked_any(&alt, size, sha256).map_err(|e| format!("{main}; mirrors: {e}"))
    })
}

/// Where `file` is on every mirror.
pub fn on_mirrors(mirrors: &[String], file: &str) -> Vec<String> {
    mirrors.iter().map(|m| format!("{m}/{file}")).collect()
}

/// The last path segment of `url` (the file name a mirror serves it under).
pub fn file_name(url: &str) -> &str {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    path.rsplit('/').next().unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(n: u64) -> Vec<u8> {
        let mut w = vec![0u8; 24];
        w.extend_from_slice(&n.to_be_bytes());
        w
    }

    /// What Solidity returns for `(string[], uint256)`.
    fn encode(values: &[&str], block: u64) -> Vec<u8> {
        let mut d = word(64);
        d.extend(word(block));
        d.extend(word(values.len() as u64));
        let mut tails = Vec::new();
        let mut off = 32 * values.len() as u64;
        for v in values {
            d.extend(word(off));
            let mut t = word(v.len() as u64);
            t.extend_from_slice(v.as_bytes());
            t.resize(32 + v.len().div_ceil(32) * 32, 0);
            off += t.len() as u64;
            tails.extend(t);
        }
        d.extend(tails);
        d
    }

    /// What the deployed contract's `getAll()` returned on a test chain after
    /// `replaceAll(["203.0.113.7", "mirror.example.org:8080/viper", ""])`.
    const REAL_ANSWER: &[&str] = &[
        "0000000000000000000000000000000000000000000000000000000000000040",
        "0000000000000000000000000000000000000000000000000000000000000006",
        "0000000000000000000000000000000000000000000000000000000000000003",
        "0000000000000000000000000000000000000000000000000000000000000060",
        "00000000000000000000000000000000000000000000000000000000000000a0",
        "00000000000000000000000000000000000000000000000000000000000000e0",
        "000000000000000000000000000000000000000000000000000000000000000b",
        "3230332e302e3131332e37000000000000000000000000000000000000000000",
        "000000000000000000000000000000000000000000000000000000000000001d",
        "6d6972726f722e6578616d706c652e6f72673a383038302f7669706572000000",
        "0000000000000000000000000000000000000000000000000000000000000000",
    ];

    #[test]
    fn decodes_a_real_answer() {
        let d = from_hex(&REAL_ANSWER.concat()).unwrap();
        let (entries, block) = decode_get_all(&d).unwrap();
        assert_eq!(entries, ["203.0.113.7", "mirror.example.org:8080/viper", ""]);
        assert!(block > 0);
        let urls: Vec<_> = entries.iter().filter_map(|e| mirror_url(e)).collect();
        assert_eq!(urls, ["http://203.0.113.7", "http://mirror.example.org:8080/viper"]);
    }

    #[test]
    fn decodes_the_contract_answer() {
        let long = "https://a-rather-long-mirror-name.example.org/some/deeper/path/viper";
        let d = encode(&["203.0.113.7", long, ""], 12345);
        assert_eq!(
            decode_get_all(&d).unwrap(),
            (vec!["203.0.113.7".into(), long.into(), String::new()], 12345)
        );
        assert_eq!(decode_get_all(&encode(&[], 7)).unwrap(), (vec![], 7));
    }

    #[test]
    fn refuses_malformed_answers() {
        assert!(decode_get_all(&[]).is_err());
        let d = encode(&["203.0.113.7"], 1);
        assert!(decode_get_all(&d[..d.len() - 40]).is_err(), "truncated");
        let mut huge = d.clone();
        huge[64 + 31] = 0xff; // element count
        assert!(decode_get_all(&huge).is_err());
        let mut far = d.clone();
        far[96 + 24] = 0x7f; // element offset far past the end
        assert!(decode_get_all(&far).is_err());
        let mut wide = d;
        wide[0] = 1; // a word wider than 64 bits
        assert!(decode_get_all(&wide).is_err());
    }

    #[test]
    fn reads_json_rpc_answers() {
        assert_eq!(rpc_result(br#"{"jsonrpc":"2.0","id":1,"result":"0x00ff"}"#).unwrap(), vec![0, 0xff]);
        assert_eq!(rpc_result(br#"{"id":1, "result" : "0x"}"#).unwrap(), Vec::<u8>::new());
        assert!(
            rpc_result(br#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"execution reverted"}}"#)
                .unwrap_err()
                .contains("execution reverted")
        );
        assert!(rpc_result(br#"{"result":"0x0"}"#).is_err());
    }

    #[test]
    fn entries_become_folder_urls() {
        assert_eq!(mirror_url("203.0.113.7").unwrap(), "http://203.0.113.7");
        assert_eq!(
            mirror_url(" mirror.example.org:8080/viper/ ").unwrap(),
            "http://mirror.example.org:8080/viper"
        );
        assert_eq!(mirror_url("https://dl.example.org/v").unwrap(), "https://dl.example.org/v");
        assert_eq!(mirror_url("HTTP://203.0.113.7").unwrap(), "HTTP://203.0.113.7");
        for bad in [
            "",
            "ftp://x.org",
            "file://host/etc",
            "a b",
            "x\"y",
            "http://",
            "http://user@host",
            "http:///x",
        ] {
            assert_eq!(mirror_url(bad), None, "{bad}");
        }
        assert_eq!(mirror_url(&"a".repeat(600)), None);
    }

    #[test]
    fn mirror_file_names() {
        assert_eq!(
            file_name("https://github.com/o/r/releases/download/v1/viper-1-windows.zip"),
            "viper-1-windows.zip"
        );
        assert_eq!(file_name("https://x.org/a.dll?raw=1"), "a.dll");
        assert_eq!(
            on_mirrors(&["http://1.2.3.4".into()], "update-v1.toml"),
            vec!["http://1.2.3.4/update-v1.toml"]
        );
    }

    #[test]
    fn addresses() {
        assert!(is_address("0x1234567890abcdef1234567890ABCDEF12345678"));
        assert!(!is_address("0x123"));
        assert!(!is_address("1234567890abcdef1234567890abcdef1234567890"));
    }
}
