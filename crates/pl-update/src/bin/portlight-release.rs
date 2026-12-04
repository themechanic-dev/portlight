//! For making a release (never shipped): the signing key, and the signed feed of a version's files.
//!
//!   portlight-release keygen KEYFILE        a new key: the secret half (PKCS#8) to KEYFILE, the public half printed
//!   portlight-release public KEYFILE        the public half of a key, as `TRUSTED_KEYS` wants it
//!   portlight-release feed --key KEYFILE --version V --base URL [--note TEXT]... [--page URL] [--published DAY]
//!                          TARGET=FILE...   the signed feed to stdout; each file's address is URL/its name
//!   portlight-release check FEEDFILE [--feed-url URL]
//!                                            whether a feed opens with the keys built in (as an agent would)
//!
//! Targets: linux-app, linux-agent, windows-app, windows-agent, android-app.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use pl_update::feed::{self, Feed, FileRef, Target};

fn usage() -> ! {
    eprintln!("{}", include_str!("portlight-release.rs").lines().skip(2).take(10).map(|l| l.trim_start_matches("//!").trim_start_matches(' ')).collect::<Vec<_>>().join("\n"));
    std::process::exit(2)
}

fn keygen(out: &Path) -> Result<()> {
    if out.exists() {
        bail!("{} is already there: a key is never written over", out.display());
    }
    let (pkcs8, public) = feed::new_key()?;
    {
        use std::io::Write as _;
        #[cfg(unix)]
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        options.open(out)?.write_all(&pkcs8)?;
    }
    print_public(&public);
    Ok(())
}

fn print_public(public: &[u8; 32]) {
    let bytes: Vec<String> = public.iter().map(|b| format!("0x{b:02x}")).collect();
    println!("public key (hex) {}", feed::hex(public));
    println!("fingerprint      SHA256:{}", feed::hex(ring::digest::digest(&ring::digest::SHA256, public).as_ref()));
    println!("for TRUSTED_KEYS [{}]", bytes.join(", "));
}

fn make_feed(args: &[String]) -> Result<()> {
    let (mut key, mut version, mut base, mut page, mut published) = (None, None, None, String::new(), String::new());
    let mut notes = Vec::new();
    let mut files = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().with_context(|| format!("{a} needs a value"));
        match a.as_str() {
            "--key" => key = Some(PathBuf::from(val()?)),
            "--version" => version = Some(val()?.clone()),
            "--base" => base = Some(val()?.trim_end_matches('/').to_owned()),
            "--note" => notes.push(val()?.clone()),
            "--page" => page = val()?.clone(),
            "--published" => published = val()?.clone(),
            other => {
                let (target, file) = other.split_once('=').with_context(|| format!("not TARGET=FILE: {other}"))?;
                if Target::from_key(target).is_none() {
                    bail!("unknown target {target}");
                }
                files.push((target.to_owned(), PathBuf::from(file)));
            }
        }
    }
    let (Some(key), Some(version), Some(base)) = (key, version, base) else { usage() };
    let pkcs8 = std::fs::read(&key).with_context(|| format!("read {}", key.display()))?;
    let mut feed = Feed { version, published, notes, page, files: Default::default() };
    for (target, path) in files {
        let name = path.file_name().and_then(|n| n.to_str()).context("a file name")?;
        let size = std::fs::metadata(&path).with_context(|| format!("{}", path.display()))?.len();
        let sha256 = pl_update::fetch::sha256_file(&path)?;
        feed.files.insert(target, FileRef { url: format!("{base}/{name}"), sha256, size });
    }
    print!("{}", feed::sign(&feed, &pkcs8)?);
    Ok(())
}

fn check(args: &[String]) -> Result<()> {
    let file = args.first().map(PathBuf::from).unwrap_or_else(|| usage());
    let url = match args.get(1).map(String::as_str) {
        Some("--feed-url") => args.get(2).cloned().unwrap_or_else(|| usage()),
        _ => pl_update::FEED_URL.to_owned(),
    };
    let feed = feed::open(&std::fs::read(&file)?, pl_update::TRUSTED_KEYS, &url)?;
    println!("signed with Portlight's key: version {}, {} file(s)", feed.version, feed.files.len());
    for (target, f) in &feed.files {
        println!("  {target}: {} ({} bytes, {})", f.url, f.size, &f.sha256[..12]);
    }
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("keygen") => keygen(Path::new(args.get(1).unwrap_or_else(|| usage()))),
        Some("public") => {
            let pkcs8 = std::fs::read(args.get(1).unwrap_or_else(|| usage()))?;
            print_public(&feed::public_key(&pkcs8)?);
            Ok(())
        }
        Some("feed") => make_feed(&args[1..]),
        Some("check") => check(&args[1..]),
        _ => usage(),
    }
}
