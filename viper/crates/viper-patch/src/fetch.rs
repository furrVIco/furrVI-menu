//! Downloads, through the `curl` that ships with Windows 10 and later (and with macOS and most
//! Linux systems), over https or plain http. Nothing downloaded is trusted for how it arrived:
//! signed documents are checked against the release keys and files against the SHA-256 the signed
//! document gives, so the transport only has to deliver bytes. https (what VIper's own addresses
//! use) adds privacy and makes withholding new documents harder; the documents' expiry covers that
//! on plain http.

use std::path::Path;
use std::process::Command;

use crate::signed::sha256_hex;

/// Downloads `url` (http or https) into memory, refusing more than `max` bytes. The limit holds
/// while the data arrives (a server that never stops sending can't fill memory or disk), and a
/// transfer that stalls (under 1 KiB/s for 30 s) is abandoned.
pub fn get(url: &str, max: u64) -> Result<Vec<u8>, String> {
    curl_to_memory(url, &[], max)
}

/// POSTs the JSON `body` to `url` (a JSON-RPC call) and returns the answer, at most `max` bytes.
pub fn post_json(url: &str, body: &str, max: u64) -> Result<Vec<u8>, String> {
    curl_to_memory(
        url,
        &["--header", "Content-Type: application/json", "--data-raw", body, "--max-time", "30"],
        max,
    )
}

/// Downloads the first of `urls` that answers (see [`get`]).
pub fn get_any(urls: &[String], max: u64) -> Result<Vec<u8>, String> {
    first_ok(urls, |u| get(u, max))
}

/// Downloads the first of `urls` that delivers exactly the signed file (see [`get_checked`]).
pub fn get_checked_any(urls: &[String], size: u64, sha256: &str) -> Result<Vec<u8>, String> {
    first_ok(urls, |u| get_checked(u, size, sha256))
}

/// `f` of each of `urls` until one succeeds; otherwise every error.
pub fn first_ok<T>(urls: &[String], mut f: impl FnMut(&str) -> Result<T, String>) -> Result<T, String> {
    let mut errors = Vec::new();
    for u in urls {
        match f(u) {
            Ok(v) => return Ok(v),
            Err(e) => errors.push(e),
        }
    }
    Err(if errors.is_empty() {
        "nowhere to download from".into()
    } else {
        errors.join("; ")
    })
}

fn curl_to_memory(url: &str, extra: &[&str], max: u64) -> Result<Vec<u8>, String> {
    use std::io::Read;
    use std::process::Stdio;
    if !is_web_url(url) {
        return Err(format!("{url}: only http and https URLs are fetched"));
    }
    let mut child = Command::new(curl())
        .args(["--fail", "--silent", "--show-error", "--location", "--max-redirs", "5"])
        .args(["--proto", "=http,https", "--proto-redir", "=http,https", "--tlsv1.2"])
        .args(["--connect-timeout", "15", "--max-time", "900", "--retry", "2"])
        .args(["--speed-limit", "1024", "--speed-time", "30"])
        .args(["--max-filesize", &max.to_string()])
        .args(extra)
        .arg("--")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .no_window()
        .spawn()
        .map_err(|e| format!("cannot run curl ({e}); it comes with Windows 10 and later"))?;
    let mut out = Vec::new();
    let mut stdout = child.stdout.take().expect("piped");
    let read = (&mut stdout).take(max + 1).read_to_end(&mut out);
    if out.len() as u64 > max {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("{url}: larger than {max} bytes; refusing it"));
    }
    drop(stdout);
    let mut err = String::new();
    if let Some(mut e) = child.stderr.take() {
        let _ = e.read_to_string(&mut err);
    }
    let status = child.wait().map_err(|e| format!("curl: {e}"))?;
    read.map_err(|e| format!("download of {url} failed: {e}"))?;
    if !status.success() {
        if err.contains("returned error: 404") {
            return Err(format!("{url}: {NOT_FOUND}"));
        }
        return Err(format!("download of {url} failed: {}", err.trim()));
    }
    Ok(out)
}

/// What a download error says when the server answered 404: the file isn't published.
const NOT_FOUND: &str = "not published (404)";

/// Whether `err`, from [`get`], means the server answered 404 (reachable, but no such file).
pub fn is_not_found(err: &str) -> bool {
    err.ends_with(NOT_FOUND)
}

/// Whether `url` is an http or https URL.
pub fn is_web_url(url: &str) -> bool {
    let u = url.to_ascii_lowercase();
    u.starts_with("https://") || u.starts_with("http://")
}

/// Downloads a file that must be exactly `size` bytes with SHA-256 `sha256`.
pub fn get_checked(url: &str, size: u64, sha256: &str) -> Result<Vec<u8>, String> {
    let data = get(url, size)?;
    if data.len() as u64 != size || !sha256_hex(&data).eq_ignore_ascii_case(sha256) {
        return Err(format!(
            "{url}: the download is not the file that was signed (size or SHA-256 differs)"
        ));
    }
    Ok(data)
}

fn curl() -> std::ffi::OsString {
    // Windows' own copy, so a curl.exe dropped into the game folder is never the one that runs.
    if cfg!(windows) {
        if let Some(root) = std::env::var_os("SystemRoot") {
            let p = Path::new(&root).join("System32").join("curl.exe");
            if p.exists() {
                return p.into_os_string();
            }
        }
    }
    "curl".into()
}

/// Takes `member` out of the zip `archive` (already checked), which must be exactly `size` bytes
/// with SHA-256 `sha256`. Reads at most `size + 1` bytes of it, so a zip bomb can't fill memory.
pub fn zip_member(archive: &[u8], member: &str, size: u64, sha256: &str) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(archive)).map_err(|e| format!("the release zip: {e}"))?;
    let mut f = z.by_name(member).map_err(|e| format!("the release zip has no {member}: {e}"))?;
    let mut out = Vec::with_capacity(size.min(64 << 20) as usize);
    (&mut f)
        .take(size + 1)
        .read_to_end(&mut out)
        .map_err(|e| format!("the release zip's {member}: {e}"))?;
    if out.len() as u64 != size || !sha256_hex(&out).eq_ignore_ascii_case(sha256) {
        return Err(format!(
            "{member} in the release zip is not the file that was signed (size or SHA-256 differs)"
        ));
    }
    Ok(out)
}

/// Writes `data` to `path` through a temporary file beside it, so a failure never leaves half a
/// file. Creates the parent folder.
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".download");
    let tmp = std::path::PathBuf::from(tmp);
    std::fs::write(&tmp, data).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("cannot replace {}: {e}", path.display())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zip_of(name: &str, data: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        w.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
        w.write_all(data).unwrap();
        w.finish().unwrap().into_inner()
    }

    #[test]
    #[ignore = "needs the network"]
    fn a_missing_file_is_not_found() {
        let e = get(
            "https://github.com/viper-community/viper/releases/download/v0.0.0-none/update-v1.toml",
            1 << 20,
        )
        .unwrap_err();
        assert!(is_not_found(&e), "{e}");
        assert!(!is_not_found("download of x failed: Could not resolve host"));
    }

    #[test]
    fn members_come_out_checked() {
        let z = zip_of("viper.exe", b"program bytes");
        let sha = sha256_hex(b"program bytes");
        assert_eq!(zip_member(&z, "viper.exe", 13, &sha).unwrap(), b"program bytes");
        assert!(zip_member(&z, "viper.exe", 13, &sha256_hex(b"other")).is_err(), "wrong hash");
        assert!(zip_member(&z, "viper.exe", 5, &sha).is_err(), "bigger than signed");
        assert!(zip_member(&z, "other.exe", 13, &sha).is_err(), "missing");
        assert!(zip_member(b"not a zip", "viper.exe", 13, &sha).is_err());
    }
}

/// Starts a console program without a console window: VIper is a windowed program, and each `curl`
/// would otherwise flash one up on the player's screen.
trait NoWindow {
    fn no_window(&mut self) -> &mut Self;
}

impl NoWindow for Command {
    #[cfg(windows)]
    fn no_window(&mut self) -> &mut Self {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        self.creation_flags(CREATE_NO_WINDOW)
    }
    #[cfg(not(windows))]
    fn no_window(&mut self) -> &mut Self {
        self
    }
}
