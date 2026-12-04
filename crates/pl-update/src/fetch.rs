//! The feed and the files, over the network: our own User-Agent (the site's Cloudflare turns away programs that
//! do not say who they are), the feed read fresh, a file whole and with the SHA-256 the feed names, or not at all.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use ring::digest::{Context as Digest, SHA256};

use crate::feed::{self, Feed, FileRef, MAX_FEED};

fn client(total: Duration) -> Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .user_agent(crate::USER_AGENT)
        .connect_timeout(Duration::from_secs(15))
        .timeout(total)
        .build()
        .context("the network client")
}

/// The feed at `url`, opened with Portlight's keys.
pub fn feed(url: &str) -> Result<Feed> {
    let response = client(Duration::from_secs(30))?
        .get(url)
        .header(reqwest::header::CACHE_CONTROL, "no-cache")
        .send()
        .with_context(|| format!("read the update feed ({url})"))?;
    let status = response.status();
    if !status.is_success() {
        bail!("the update feed answered {status} ({url})");
    }
    let mut bytes = Vec::new();
    response.take(MAX_FEED as u64 + 1).read_to_end(&mut bytes).context("read the update feed")?;
    feed::open(&bytes, crate::TRUSTED_KEYS, url)
}

/// A file's name in the folder: the last part of its address, with only plain letters, digits, "." "-" "_".
fn file_name(url: &str) -> String {
    let last = reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.path_segments().and_then(|mut s| s.next_back().map(str::to_owned)))
        .unwrap_or_default();
    let clean: String = last.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')).collect();
    if clean.is_empty() || clean.starts_with('.') { "update.bin".to_owned() } else { clean }
}

/// The SHA-256 of a file (lower-case hex).
pub fn sha256_file(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut digest = Digest::new(&SHA256);
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        digest.update(&buf[..n]);
    }
    Ok(feed::hex(digest.finish().as_ref()))
}

/// `file` into `dir`, its SHA-256 checked: a cut or changed file never stays there. One already there and whole
/// is not fetched again. `progress` hears (bytes so far, bytes in all); `cancel` stops it.
pub fn download(file: &FileRef, dir: &Path, mut progress: impl FnMut(u64, u64), cancel: &AtomicBool) -> Result<PathBuf> {
    std::fs::create_dir_all(dir).with_context(|| format!("make {}", dir.display()))?;
    let path = dir.join(file_name(&file.url));
    if path.exists() && sha256_file(&path).is_ok_and(|h| h == file.sha256) {
        return Ok(path);
    }
    let part = path.with_extension(format!("{}.part", path.extension().and_then(|e| e.to_str()).unwrap_or("")));
    let result = (|| -> Result<()> {
        let mut response = client(Duration::from_secs(60 * 60))?
            .get(&file.url)
            .send()
            .with_context(|| format!("download {}", file.url))?;
        let status = response.status();
        if !status.is_success() {
            bail!("the site answered {status} for {}", file.url);
        }
        let total = response.content_length().unwrap_or(file.size);
        if file.size > 0 && total > file.size {
            bail!("{} is bigger than the update names", file.url);
        }
        let mut out = std::fs::File::create(&part).with_context(|| format!("write {}", part.display()))?;
        let mut digest = Digest::new(&SHA256);
        let mut buf = vec![0u8; 1 << 20];
        let mut done = 0u64;
        loop {
            if cancel.load(Ordering::Relaxed) {
                bail!("cancelled");
            }
            let n = response.read(&mut buf).context("download")?;
            if n == 0 {
                break;
            }
            done += n as u64;
            if file.size > 0 && done > file.size {
                bail!("{} is bigger than the update names", file.url);
            }
            digest.update(&buf[..n]);
            std::io::Write::write_all(&mut out, &buf[..n])?;
            progress(done, total);
        }
        out.sync_all()?;
        let got = feed::hex(digest.finish().as_ref());
        if got != file.sha256 {
            bail!("the downloaded file is not the one the update names (its SHA-256 differs): not kept");
        }
        Ok(())
    })();
    match result {
        Ok(()) => {
            std::fs::rename(&part, &path)?;
            Ok(path)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead as _, BufReader, Write as _};

    /// A tiny web server for one file, on 127.0.0.1: answers every request with `body`.
    fn serve(body: Vec<u8>, requests: usize) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for conn in listener.incoming().take(requests) {
                let mut c = conn.unwrap();
                let mut reader = BufReader::new(c.try_clone().unwrap());
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                    line.clear();
                }
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = c.write_all(head.as_bytes()).and_then(|_| c.write_all(&body));
            }
        });
        format!("http://127.0.0.1:{port}")
    }

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pl-update-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn a_whole_file_is_kept_and_a_wrong_one_is_not() {
        let body = b"portlight 0.2.0".to_vec();
        let site = serve(body.clone(), 2);
        let sha = feed::hex(ring::digest::digest(&SHA256, &body).as_ref());
        let dir = temp_dir("dl");
        let right = FileRef { url: format!("{site}/files/portlight_0.2.0_amd64.deb"), sha256: sha.clone(), size: body.len() as u64 };
        let mut seen = 0;
        let path = download(&right, &dir, |done, _| seen = done, &AtomicBool::new(false)).unwrap();
        assert_eq!(path.file_name().unwrap(), "portlight_0.2.0_amd64.deb");
        assert_eq!(std::fs::read(&path).unwrap(), body);
        assert_eq!(seen, body.len() as u64);
        // Already there and whole: not fetched again (the server would have answered only once more).
        assert_eq!(download(&right, &dir, |_, _| {}, &AtomicBool::new(false)).unwrap(), path);
        // Another hash: nothing is kept.
        let wrong = FileRef { url: format!("{site}/files/other.deb"), sha256: "00".repeat(32), size: 0 };
        let e = download(&wrong, &dir, |_, _| {}, &AtomicBool::new(false)).unwrap_err();
        assert!(e.to_string().contains("SHA-256"), "{e}");
        assert!(!dir.join("other.deb").exists() && !dir.join("other.deb.part").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_bigger_than_named_is_stopped() {
        let site = serve(vec![7u8; 4096], 1);
        let dir = temp_dir("big");
        let f = FileRef { url: format!("{site}/x.bin"), sha256: "00".repeat(32), size: 100 };
        assert!(download(&f, &dir, |_, _| {}, &AtomicBool::new(false)).unwrap_err().to_string().contains("bigger"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_names_are_plain() {
        assert_eq!(file_name("https://a.b/d/Portlight-0.2.0-Setup.exe"), "Portlight-0.2.0-Setup.exe");
        // Never a way out of the folder, never a hidden name.
        assert_eq!(file_name("https://a.b/d/..%2F..%2Fetc%2Fpasswd"), "update.bin");
        assert_eq!(file_name("https://a.b/d/a%2Fb.deb"), "a2Fb.deb");
        assert_eq!(file_name("https://a.b/"), "update.bin");
    }
}
