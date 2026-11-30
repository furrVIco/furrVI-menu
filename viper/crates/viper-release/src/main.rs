//! `viper-release`: the maintainer's side of signed updates and the mod store.
//!
//! ```text
//! viper-release keygen                          new key pair: secret (hex) on stdout, public key to keys/update.pub
//! viper-release update-manifest --version V --zip viper-V-windows.zip --zip-url URL --out update-v1.toml
//! viper-release add-test --groups 0000-3fff --release test.toml update-v1.toml
//!                                               offer the release in test.toml to some A/B test groups
//! viper-release store-index --source store/mods.toml --tag TAG --out store-v1.toml
//! viper-release renew <file>...                 push a document's expiry out again (then sign it)
//! viper-release sign <file>...                  writes <file>.sig with the key(s) in $VIPER_SIGNING_KEY
//! viper-release verify <file>...                checks <file>.sig against the built-in public keys
//! ```
//!
//! The secret key is read only from the `VIPER_SIGNING_KEY` environment variable (64 hex digits;
//! several, comma-separated, to sign with each while rotating keys), so it never has to sit in a
//! file. Documents expire ([`DEFAULT_EXPIRY_DAYS`] unless `--expires-days` says otherwise) so an
//! old copy can't be served forever; renew and re-sign them before then. See `docs/releasing.md`.

use std::path::{Path, PathBuf};
use std::process::exit;

use ed25519_dalek::{Signer, SigningKey};
use serde::Deserialize;
use viper_patch::signed::{
    self, hex, sha256_hex, unhex, FileEntry, StoreIndex, StoreMod, UpdateManifest, KIND_STORE, KIND_UPDATE, PLATFORM,
};

const HELP: &str = "\
viper-release: sign VIper updates and the mod store index

  viper-release keygen [--public FILE]          new key pair; the secret key (hex) goes to stdout,
                                                the public key to FILE (default keys/update.pub)
  viper-release update-manifest --version V --zip ZIP --zip-url URL --out FILE [--expires-days N]
                                                (or --base-url URL <package-dir>: one asset per file)
  viper-release add-test --groups RANGES --release TEST FILE
                                                add the release of manifest TEST to manifest FILE as a
                                                test release for A/B test groups RANGES (hex, comma-
                                                separated: 0000-3fff,a7c0); then sign FILE
  viper-release store-index --source FILE --tag TAG --out FILE [--expires-days N]
  viper-release renew [--expires-days N] FILE...  move a document's expiry to N days from now
  viper-release sign FILE...                    sign with the key(s) in $VIPER_SIGNING_KEY
  viper-release verify FILE...                  check FILE.sig with the built-in public keys
";

/// How long a document stays valid unless `--expires-days` says otherwise.
const DEFAULT_EXPIRY_DAYS: u64 = 180;

/// Files in a package that belong to the user once installed.
const USER_FILES: &[&str] = &["viper.toml"];

fn fail(m: impl std::fmt::Display) -> ! {
    eprintln!("viper-release: {m}");
    exit(1)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first() else {
        print!("{HELP}");
        exit(2)
    };
    let rest = &args[1..];
    match cmd.as_str() {
        "keygen" => keygen(rest),
        "update-manifest" => update_manifest(rest),
        "add-test" => add_test(rest),
        "store-index" => store_index(rest),
        "renew" => renew(rest),
        "sign" => rest.iter().for_each(|f| sign(Path::new(f))),
        "verify" => rest.iter().for_each(|f| verify(Path::new(f))),
        "-h" | "--help" => print!("{HELP}"),
        c => fail(format!("unknown command {c}\n\n{HELP}")),
    }
}

/// `--name value` options, and the positional arguments.
fn options(args: &[String], names: &[&str]) -> (Vec<(String, String)>, Vec<String>) {
    let (mut opts, mut pos) = (Vec::new(), Vec::new());
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if let Some(n) = a.strip_prefix("--") {
            if !names.contains(&n) {
                fail(format!("unknown option --{n}"));
            }
            let v = it.next().unwrap_or_else(|| fail(format!("--{n} needs a value")));
            opts.push((n.to_string(), v.clone()));
        } else {
            pos.push(a.clone());
        }
    }
    (opts, pos)
}

fn opt<'a>(opts: &'a [(String, String)], n: &str) -> Option<&'a str> {
    opts.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_str())
}

fn need<'a>(opts: &'a [(String, String)], n: &str) -> &'a str {
    opt(opts, n).unwrap_or_else(|| fail(format!("--{n} is required")))
}

fn keygen(args: &[String]) {
    let (opts, _) = options(args, &["public"]);
    let public = PathBuf::from(opt(&opts, "public").unwrap_or("keys/update.pub"));
    let mut seed = [0u8; 32];
    getrandom::getrandom(&mut seed).unwrap_or_else(|e| fail(format!("no system randomness: {e}")));
    let key = SigningKey::from_bytes(&seed);
    std::fs::write(&public, format!("{}\n", hex(key.verifying_key().as_bytes())))
        .unwrap_or_else(|e| fail(format!("cannot write {}: {e}", public.display())));
    println!("{}", hex(&seed));
    eprintln!(
        "viper-release: public key written to {}; the secret key is on stdout: store it somewhere safe, never in the repository",
        public.display()
    );
}

fn signing_keys() -> Vec<SigningKey> {
    let text = std::env::var("VIPER_SIGNING_KEY").unwrap_or_else(|_| fail("VIPER_SIGNING_KEY is not set"));
    let trusted = signed::release_keys();
    text.split(',')
        .map(|t| {
            let seed: [u8; 32] = unhex(t)
                .ok()
                .and_then(|b| b.try_into().ok())
                .unwrap_or_else(|| fail("VIPER_SIGNING_KEY must be 64 hex digits (several: comma-separated)"));
            let key = SigningKey::from_bytes(&seed);
            if !trusted.contains(&key.verifying_key()) {
                fail("VIPER_SIGNING_KEY holds a key that is not in keys/update.pub, which installed copies trust");
            }
            key
        })
        .collect()
}

fn expiry(opts: &[(String, String)]) -> u64 {
    let days = opt(opts, "expires-days").map_or(DEFAULT_EXPIRY_DAYS, |d| {
        d.parse()
            .ok()
            .filter(|&d| (1..=3650).contains(&d))
            .unwrap_or_else(|| fail("--expires-days takes 1 to 3650"))
    });
    signed::now() + days * 86_400
}

fn renew(args: &[String]) {
    let (opts, files) = options(args, &["expires-days"]);
    let expires = expiry(&opts);
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap_or_else(|e| fail(format!("cannot read {f}: {e}")));
        let mut v: toml::Table = toml::from_str(&text).unwrap_or_else(|e| fail(format!("{f}: {e}")));
        if v.get("expires").is_none() {
            fail(format!("{f} has no `expires`"));
        }
        v.insert("expires".into(), toml::Value::Integer(expires as i64));
        if let Some(serial) = v.get("serial").and_then(|s| s.as_integer()) {
            // A renewed store index is a new index: it must not be older than the one it replaces.
            v.insert("serial".into(), toml::Value::Integer(serial.max(signed::now() as i64)));
        }
        std::fs::write(&f, toml::to_string(&v).unwrap_or_else(|e| fail(e))).unwrap_or_else(|e| fail(format!("cannot write {f}: {e}")));
        eprintln!("renewed {f}; sign it again");
    }
}

fn sig_path(f: &Path) -> PathBuf {
    let mut s = f.as_os_str().to_owned();
    s.push(".sig");
    PathBuf::from(s)
}

fn sign(f: &Path) {
    let keys = signing_keys();
    let doc = std::fs::read(f).unwrap_or_else(|e| fail(format!("cannot read {}: {e}", f.display())));
    let sig: String = keys.iter().map(|k| format!("{}\n", hex(&k.sign(&doc).to_bytes()))).collect();
    // Check it the way viper-patch will, including the document's own rules.
    let parsed = match toml::from_str::<toml::Value>(std::str::from_utf8(&doc).unwrap_or("")) {
        Ok(v) => v.get("kind").and_then(|k| k.as_str()).map(str::to_string),
        Err(_) => None,
    };
    let checked = match parsed.as_deref() {
        Some(KIND_UPDATE) => signed::parse_update(&doc, sig.as_bytes(), &signed::release_keys(), signed::now()).map(|_| ()),
        Some(KIND_STORE) => signed::parse_store(&doc, sig.as_bytes(), &signed::release_keys(), signed::now()).map(|_| ()),
        _ => Err(format!("{} is neither an update manifest nor a store index", f.display())),
    };
    checked.unwrap_or_else(|e| fail(format!("{}: {e}", f.display())));
    std::fs::write(sig_path(f), sig).unwrap_or_else(|e| fail(format!("cannot write the signature: {e}")));
    eprintln!("signed {}", f.display());
}

fn verify(f: &Path) {
    let doc = std::fs::read(f).unwrap_or_else(|e| fail(format!("cannot read {}: {e}", f.display())));
    let sig = std::fs::read(sig_path(f)).unwrap_or_else(|e| fail(format!("cannot read the signature: {e}")));
    signed::verify(&doc, &sig, &signed::release_keys()).unwrap_or_else(|e| fail(format!("{}: {e}", f.display())));
    println!("{}: good signature", f.display());
}

/// The release asset name of a package file: its file name (assets are flat).
fn asset_name(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

fn walk(dir: &Path, rel: &str, out: &mut Vec<(String, PathBuf)>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| fail(format!("cannot list {}: {e}", dir.display())))
        .map(|e| e.unwrap_or_else(|e| fail(e)))
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = e.file_name().to_string_lossy().into_owned();
        let r = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
        if e.path().is_dir() {
            walk(&e.path(), &r, out);
        } else {
            out.push((r, e.path()));
        }
    }
}

fn update_manifest(args: &[String]) {
    let (opts, pos) = options(args, &["version", "base-url", "zip", "zip-url", "out", "notes", "expires-days"]);
    let version = need(&opts, "version");
    semver::Version::parse(version).unwrap_or_else(|e| fail(format!("--version {version}: {e}")));
    let entry = |rel: String, data: &[u8], url: String| {
        signed::check_rel_path(&rel).unwrap_or_else(|e| fail(e));
        FileEntry {
            url,
            sha256: sha256_hex(data),
            size: data.len() as u64,
            keep: USER_FILES.contains(&rel.as_str()),
            optional: rel.starts_with("mods/"),
            path: rel,
            member: None,
            archive_sha256: None,
            archive_size: None,
        }
    };
    let mut entries = Vec::new();
    match (opt(&opts, "zip"), pos.as_slice()) {
        // The release download: every file in the zip, taken out of it by the updater.
        (Some(zip_path), []) => {
            use std::io::Read;
            let url = need(&opts, "zip-url").to_string();
            let zip = std::fs::read(zip_path).unwrap_or_else(|e| fail(format!("cannot read {zip_path}: {e}")));
            let mut z = zip::ZipArchive::new(std::io::Cursor::new(&zip)).unwrap_or_else(|e| fail(format!("{zip_path}: {e}")));
            for i in 0..z.len() {
                let mut f = z.by_index(i).unwrap_or_else(|e| fail(format!("{zip_path}: {e}")));
                if f.is_dir() {
                    continue;
                }
                let name = f.name().replace('\\', "/");
                let mut data = Vec::new();
                f.read_to_end(&mut data)
                    .unwrap_or_else(|e| fail(format!("{zip_path}: {name}: {e}")));
                let mut e = entry(name.clone(), &data, url.clone());
                e.member = Some(name);
                e.archive_sha256 = Some(sha256_hex(&zip));
                e.archive_size = Some(zip.len() as u64);
                entries.push(e);
            }
        }
        // A folder laid out like an install, each file its own release asset.
        (None, [dir]) => {
            let base = need(&opts, "base-url").trim_end_matches('/');
            let mut files = Vec::new();
            walk(Path::new(dir), "", &mut files);
            let mut assets = std::collections::BTreeSet::new();
            for (rel, path) in files {
                if !assets.insert(asset_name(&rel).to_ascii_lowercase()) {
                    fail(format!("two package files would share the release asset name {}", asset_name(&rel)));
                }
                let data = std::fs::read(&path).unwrap_or_else(|e| fail(format!("cannot read {}: {e}", path.display())));
                let url = format!("{base}/{}", asset_name(&rel));
                entries.push(entry(rel, &data, url));
            }
        }
        _ => fail("give either --zip FILE --zip-url URL, or --base-url URL and one package folder"),
    }
    let m = UpdateManifest {
        kind: KIND_UPDATE.into(),
        format: signed::FORMAT,
        expires: expiry(&opts),
        version: version.into(),
        platform: PLATFORM.into(),
        abi: viper_layout::ABI_VERSION,
        notes: opt(&opts, "notes").unwrap_or("").into(),
        files: entries,
        tests: Vec::new(),
    };
    write_toml(Path::new(need(&opts, "out")), &m);
}

fn read_manifest(f: &str) -> UpdateManifest {
    let text = std::fs::read_to_string(f).unwrap_or_else(|e| fail(format!("cannot read {f}: {e}")));
    toml::from_str(&text).unwrap_or_else(|e| fail(format!("{f}: {e}")))
}

/// Adds the release of one manifest (written with `update-manifest`) to another as a test release.
fn add_test(args: &[String]) {
    let (opts, pos) = options(args, &["groups", "release"]);
    let [file] = pos.as_slice() else {
        fail("give one manifest to add the test release to")
    };
    let groups: Vec<String> = need(&opts, "groups").split(',').map(|g| g.trim().to_ascii_lowercase()).collect();
    for g in &groups {
        viper_patch::ab::parse_range(g).unwrap_or_else(|e| fail(e));
    }
    let t = read_manifest(need(&opts, "release"));
    let mut m = read_manifest(file);
    if !t.tests.is_empty() {
        fail("the test release's manifest has test releases of its own");
    }
    if !signed::is_newer(&t.version, &m.version) {
        fail(format!(
            "test release {} is not newer than {}, the release for everyone: no copy would take it",
            t.version, m.version
        ));
    }
    // Replacing a test release of the same version (to change its groups) is fine.
    m.tests.retain(|x| x.version != t.version);
    m.tests.push(signed::TestRelease {
        groups,
        version: t.version,
        abi: t.abi,
        notes: t.notes,
        files: t.files,
    });
    write_toml(Path::new(file), &m);
}

/// A store entry as kept in the repository: either complete, or with `path` (a file built with
/// the release), from which `sha256` and `size` are filled in and `{tag}` in `url` is replaced.
#[derive(Deserialize)]
struct SourceMod {
    id: String,
    name: String,
    version: String,
    author: String,
    description: String,
    file: String,
    url: String,
    #[serde(default)]
    sha256: Option<String>,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    path: Option<PathBuf>,
    abi: u32,
    #[serde(default)]
    source: String,
    #[serde(default)]
    license: String,
}

#[derive(Deserialize)]
struct Source {
    #[serde(default, rename = "mod")]
    mods: Vec<SourceMod>,
    #[serde(default)]
    revoked: Vec<signed::Revoked>,
}

fn store_index(args: &[String]) {
    let (opts, _) = options(args, &["source", "tag", "out", "expires-days"]);
    let src_path = need(&opts, "source");
    let tag = need(&opts, "tag");
    let text = std::fs::read_to_string(src_path).unwrap_or_else(|e| fail(format!("cannot read {src_path}: {e}")));
    let src: Source = toml::from_str(&text).unwrap_or_else(|e| fail(format!("{src_path}: {e}")));
    let base = Path::new(src_path).parent().unwrap_or(Path::new("."));
    let mods = src
        .mods
        .into_iter()
        .map(|m| {
            let (sha256, size) = match (&m.path, m.sha256, m.size) {
                (Some(p), _, _) => {
                    let p = if p.is_relative() { base.join("..").join(p) } else { p.clone() };
                    let data = std::fs::read(&p).unwrap_or_else(|e| fail(format!("{}: cannot read {}: {e}", m.id, p.display())));
                    (sha256_hex(&data), data.len() as u64)
                }
                (None, Some(s), Some(n)) => (s, n),
                _ => fail(format!("{}: give either `path` or both `sha256` and `size`", m.id)),
            };
            StoreMod {
                id: m.id,
                name: m.name,
                version: m.version,
                author: m.author,
                description: m.description,
                file: m.file,
                url: m.url.replace("{tag}", tag),
                sha256,
                size,
                abi: m.abi,
                source: m.source,
                license: m.license,
            }
        })
        .collect();
    write_toml(
        Path::new(need(&opts, "out")),
        &StoreIndex {
            kind: KIND_STORE.into(),
            format: signed::FORMAT,
            expires: expiry(&opts),
            // The time: always newer than any index before it (and never far ahead of it, which
            // would lock out the indexes after it).
            serial: signed::now(),
            mods,
            revoked: src.revoked,
        },
    );
}

fn write_toml<T: serde::Serialize>(out: &Path, v: &T) {
    let text = toml::to_string(v).unwrap_or_else(|e| fail(e));
    std::fs::write(out, text).unwrap_or_else(|e| fail(format!("cannot write {}: {e}", out.display())));
    eprintln!("wrote {}", out.display());
}
