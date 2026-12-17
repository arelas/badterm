//! A newer BadTerm: asking for the newest release on the project's
//! Forgejo, one HTTPS request made only while the user has the check on;
//! and, when the user says so, getting one of its files. Neither sends
//! anything but the request itself (with a "BadTerm/x.y.z" user agent).

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use ring::digest::{Context as Context256, SHA256};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

const HOST: &str = "git.badcluster.dev";
/// The newest few: the newest one made may be a fix for an older line, a
/// test, or one without every system's files.
const PATH: &str = "/api/v1/repos/arelas/badterm/releases?limit=20";
/// Where people download BadTerm.
pub const DOWNLOAD_PAGE: &str = "https://badterm.com/";
const TIMEOUT: Duration = Duration::from_secs(20);
/// More than any release listing needs.
const MAX_RESPONSE: usize = 1 << 20;
/// More than any package of BadTerm is.
const MAX_FILE: u64 = 200 << 20;

/// The newest release: its version, without the "v".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
}

/// Ask for the newest release this BadTerm can update to. `file` names the
/// release's file it would need of a version (None: it needs none), and a
/// release without it is passed over. Blocks; run it on its own thread.
pub fn latest(current: &str, file: &dyn Fn(&str) -> Option<String>) -> Result<Release> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let body = rt
        .block_on(async {
            tokio::time::timeout(TIMEOUT, async { get(&mut connect().await?, PATH, current).await }).await
        })
        .map_err(|_| anyhow!("timed out"))??;
    parse(&body, current, file)
}

/// Whether `candidate` ("0.1.8", "1.1.0-rc1") is a later version than
/// `current`.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (order(candidate), order(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

/// Only digits and dots.
fn version(v: &str) -> Option<Vec<u64>> {
    v.trim().trim_start_matches('v').split('.').map(|n| n.parse().ok()).collect()
}

/// A version's numbers, and what follows a `-` in it: "rc1".
fn semver(v: &str) -> Option<(Vec<u64>, Option<&str>)> {
    let v = v.trim().trim_start_matches('v');
    let (numbers, test) = match v.split_once('-') {
        Some((n, t)) => (n, Some(t)),
        None => (v, None),
    };
    Some((version(numbers)?, test))
}

/// How versions follow one another: 1.1.0-rc1 before 1.1.0.
fn order(v: &str) -> Option<(Vec<u64>, bool, String)> {
    semver(v).map(|(n, test)| (n, test.is_none(), test.unwrap_or_default().to_string()))
}

fn parse(body: &[u8], current: &str, file: &dyn Fn(&str) -> Option<String>) -> Result<Release> {
    let releases: serde_json::Value = serde_json::from_slice(body).context("reading the release list")?;
    let mine = semver(current);
    // Before 1.0 every release is marked a test one; after it, the tests are
    // for whoever runs one.
    let tester = mine.as_ref().is_none_or(|(n, test)| n.first() < Some(&1) || test.is_some());
    let flag = |r: &serde_json::Value, key| r.get(key).and_then(serde_json::Value::as_bool).unwrap_or(false);
    let usable = |r: &serde_json::Value| -> Option<String> {
        let tag = r.get("tag_name")?.as_str()?.trim_start_matches('v');
        let (_, test) = semver(tag)?;
        if flag(r, "draft") || (flag(r, "prerelease") || test.is_some()) && !tester {
            return None;
        }
        if test.is_some() && mine.as_ref().is_some_and(|(_, t)| t.is_none()) {
            return None;
        }
        let files = r.get("assets").and_then(serde_json::Value::as_array);
        let has =
            |name: &str| files.is_some_and(|f| f.iter().any(|a| a.get("name").and_then(|n| n.as_str()) == Some(name)));
        file(tag).is_none_or(|name| has(&name)).then(|| tag.to_string())
    };
    let all = releases.as_array().map(Vec::as_slice).unwrap_or_default();
    let best = all.iter().filter_map(usable).max_by_key(|v| order(v));
    best.map(|version| Release { version }).ok_or_else(|| anyhow!("no releases listed"))
}

/// Get the file `name` of the release `version` into `to`, and check it
/// against the release's SHA256SUMS; `progress` hears how much of how much
/// there is so far. Blocks; run it on its own thread. A file that is not
/// what it should be is removed.
pub fn download(version: &str, name: &str, to: &Path, current: &str, progress: &dyn Fn(u64, u64)) -> Result<()> {
    // Only digits and dots: it becomes part of an address and of a path.
    if self::version(version).is_none() || version.starts_with('v') {
        bail!("{version:?} is not a version");
    }
    let path = |file: &str| format!("/arelas/badterm/releases/download/v{version}/{file}");
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(async {
        let sums = async { get(&mut connect().await?, &path("SHA256SUMS"), current).await };
        let sums = tokio::time::timeout(TIMEOUT, sums).await.map_err(|_| anyhow!("timed out"))??;
        let want = checksum(&String::from_utf8_lossy(&sums), name)?;
        let mut server = tokio::time::timeout(TIMEOUT, connect()).await.map_err(|_| anyhow!("timed out"))??;
        let got = save(&mut server, &path(name), current, to, progress).await;
        match got {
            Ok(got) if got == want => Ok(()),
            got => {
                let _ = std::fs::remove_file(to);
                got.and_then(|_| bail!("{name} did not arrive as it was released"))
            }
        }
    })
}

/// The SHA-256 of `name` in a SHA256SUMS file, in lower-case hexadecimal.
fn checksum(sums: &str, name: &str) -> Result<String> {
    sums.lines()
        .filter_map(|l| l.split_once(char::is_whitespace))
        .find(|(_, file)| file.trim_start().trim_start_matches('*') == name)
        .map(|(sum, _)| sum.to_ascii_lowercase())
        .filter(|sum| sum.len() == 64)
        .ok_or_else(|| anyhow!("the release has no {name}"))
}

async fn connect() -> Result<TlsStream<TcpStream>> {
    let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    // Each address a few seconds: a dead IPv6 route must leave time for IPv4.
    let mut tcp = Err(anyhow!("no address"));
    for addr in tokio::net::lookup_host((HOST, 443)).await? {
        tcp = match tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(addr)).await {
            Ok(Ok(s)) => Ok(s),
            Ok(Err(e)) => Err(e.into()),
            Err(_) => Err(anyhow!("timed out")),
        };
        if tcp.is_ok() {
            break;
        }
    }
    let tcp = tcp.with_context(|| format!("connecting to {HOST}"))?;
    let name = ServerName::try_from(HOST)?;
    Ok(TlsConnector::from(Arc::new(config)).connect(name, tcp).await?)
}

async fn ask<S: AsyncWrite + Unpin>(server: &mut S, path: &str, current: &str) -> Result<()> {
    // HTTP/1.0: the reply ends when the connection does.
    let request =
        format!("GET {path} HTTP/1.0\r\nHost: {HOST}\r\nUser-Agent: BadTerm/{current}\r\nAccept: */*\r\n\r\n");
    Ok(server.write_all(request.as_bytes()).await?)
}

/// The next of the reply; nothing at its end.
async fn more<S: AsyncRead + Unpin>(server: &mut S, buf: &mut [u8]) -> Result<usize> {
    match tokio::time::timeout(TIMEOUT, server.read(buf)).await.map_err(|_| anyhow!("the server went quiet"))? {
        Ok(n) => Ok(n),
        // Servers often close without TLS's close_notify.
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(0),
        Err(e) => Err(e.into()),
    }
}

async fn get<S: AsyncRead + AsyncWrite + Unpin>(server: &mut S, path: &str, current: &str) -> Result<Vec<u8>> {
    ask(server, path, current).await?;
    let mut response = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match more(server, &mut buf).await? {
            0 => break,
            n => response.extend_from_slice(&buf[..n]),
        }
        if response.len() > MAX_RESPONSE {
            bail!("reply too long");
        }
    }
    body(&response)
}

/// Save a file as it comes. Its SHA-256.
async fn save<S: AsyncRead + AsyncWrite + Unpin>(
    server: &mut S,
    path: &str,
    current: &str,
    to: &Path,
    progress: &dyn Fn(u64, u64),
) -> Result<String> {
    ask(server, path, current).await?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut head = Vec::new();
    let split = loop {
        if let Some(at) = head.windows(4).position(|w| w == b"\r\n\r\n") {
            break at;
        }
        match more(server, &mut buf).await? {
            0 => bail!("no HTTP headers"),
            _ if head.len() > 64 * 1024 => bail!("no HTTP headers"),
            n => head.extend_from_slice(&buf[..n]),
        }
    };
    let mut start = head.split_off(split + 4);
    // A 200, and not in chunks (body() says what it was otherwise).
    body(&head)?;
    let text = String::from_utf8_lossy(&head).to_ascii_lowercase();
    let length = text.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|n| n.trim().parse().ok());
    let Some(length @ 1..=MAX_FILE) = length else { bail!("the server did not say how long the file is") };
    let mut file = std::fs::File::create(to).with_context(|| format!("writing {}", to.display()))?;
    let mut sum = Context256::new(&SHA256);
    let mut done = 0;
    while !start.is_empty() {
        done += start.len() as u64;
        if done > length {
            bail!("more came than the server said");
        }
        sum.update(&start);
        std::io::Write::write_all(&mut file, &start).with_context(|| format!("writing {}", to.display()))?;
        progress(done, length);
        start.clear();
        if done < length {
            let n = more(server, &mut buf).await?;
            start.extend_from_slice(&buf[..n]);
        }
    }
    if done < length {
        bail!("the connection closed early");
    }
    file.sync_all()?;
    Ok(sum.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect())
}

/// The body of an HTTP response, checking for a 200 and undoing chunked
/// transfer encoding if the server used it anyway.
fn body(response: &[u8]) -> Result<Vec<u8>> {
    let split = response.windows(4).position(|w| w == b"\r\n\r\n").ok_or_else(|| anyhow!("no HTTP headers"))?;
    let head = String::from_utf8_lossy(&response[..split]).to_ascii_lowercase();
    let status = head.lines().next().unwrap_or("");
    if status.split_whitespace().nth(1) != Some("200") {
        bail!("the server answered {status}");
    }
    let mut body = &response[split + 4..];
    if !head.lines().any(|l| l.starts_with("transfer-encoding:") && l.contains("chunked")) {
        return Ok(body.to_vec());
    }
    let mut out = Vec::new();
    loop {
        let end = body.windows(2).position(|w| w == b"\r\n").ok_or_else(|| anyhow!("bad chunk"))?;
        let size_text = String::from_utf8_lossy(&body[..end]);
        let size = usize::from_str_radix(size_text.split(';').next().unwrap_or("").trim(), 16)?;
        body = &body[end + 2..];
        if size == 0 {
            return Ok(out);
        }
        let chunk = body.get(..size).ok_or_else(|| anyhow!("short chunk"))?;
        out.extend_from_slice(chunk);
        body = body.get(size + 2..).unwrap_or(&[]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert!(is_newer("0.1.8", "0.1.7"));
        assert!(is_newer("v0.2.0", "0.1.10"));
        assert!(is_newer("0.1.10", "0.1.9"));
        assert!(!is_newer("0.1.7", "0.1.7"));
        assert!(!is_newer("0.1.6", "0.1.7"));
        assert!(!is_newer("nightly", "0.1.7"));
        assert!(is_newer("1.1.0-rc1", "1.0.0") && is_newer("1.1.0", "1.1.0-rc1") && is_newer("1.1.0-rc2", "1.1.0-rc1"));
    }

    /// The newest made is not always the one to take.
    #[test]
    fn which_release() {
        let release = |tag: &str, test: bool, draft: bool, files: &[&str]| {
            let files: Vec<_> =
                files.iter().map(|f| serde_json::json!({ "name": format!("badterm-{tag}-{f}") })).collect();
            serde_json::json!({ "tag_name": tag, "prerelease": test, "draft": draft, "assets": files })
        };
        let all = ["x.deb", "x.dmg"];
        let list = serde_json::json!([
            release("v1.0.2", false, true, &all),     // a draft
            release("v1.2.0-rc1", true, false, &all), // a test
            release("v1.0.1", false, false, &all),    // a fix for the line before
            release("v1.1.0", false, false, &["x.deb"]),
            release("v0.9.0", true, false, &all),
        ]);
        let body = serde_json::to_vec(&list).unwrap();
        let newest = |current: &str, kind: &str| {
            let kind = kind.to_string();
            parse(&body, current, &move |v: &str| (!kind.is_empty()).then(|| format!("badterm-v{v}-{kind}")))
                .map(|r| r.version)
        };
        assert_eq!(newest("1.0.0", "x.deb").unwrap(), "1.1.0");
        // No disk image in 1.1.0: a Mac is told of 1.0.1.
        assert_eq!(newest("1.0.0", "x.dmg").unwrap(), "1.0.1");
        assert_eq!(newest("1.0.0", "").unwrap(), "1.1.0");
        // One who runs a test is told of the next.
        assert_eq!(newest("1.1.0-rc0", "x.deb").unwrap(), "1.2.0-rc1");
        // Before 1.0 the releases are all marked tests.
        let early = serde_json::to_vec(&serde_json::json!([release("v0.4.18", true, false, &all)])).unwrap();
        assert_eq!(parse(&early, "0.4.17", &|_| None).unwrap().version, "0.4.18");
        assert!(newest("1.0.0", "x.exe").is_err());
    }

    /// What a server that answers `reply` is asked, and what is saved.
    fn saved(reply: &[u8]) -> (String, Result<(String, Vec<u8>, u64)>) {
        let dir = std::env::temp_dir().join(format!("badterm-update-{}-{:p}", std::process::id(), reply.as_ptr()));
        std::fs::create_dir_all(&dir).unwrap();
        let to = dir.join("file");
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let out = rt.block_on(async {
            let (mut us, mut them) = tokio::io::duplex(1 << 20);
            let last = std::cell::Cell::new(0);
            let serve = async {
                let mut asked = vec![0; 4096];
                let n = them.read(&mut asked).await.unwrap();
                // In pieces, as it comes over a line.
                for piece in reply.chunks(1000) {
                    if them.write_all(piece).await.is_err() {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
                drop(them);
                String::from_utf8_lossy(&asked[..n]).to_string()
            };
            let (asked, got) = tokio::join!(serve, async {
                let got = save(&mut us, "/a/file", "0.4.18", &to, &|done, _| last.set(done)).await;
                drop(us);
                got
            });
            (asked, got.map(|sum| (sum, std::fs::read(&to).unwrap(), last.get())))
        });
        std::fs::remove_dir_all(&dir).unwrap();
        out
    }

    #[test]
    fn files_are_saved_whole_or_not_at_all() {
        let data: Vec<u8> = (0..150_000u32).map(|i| (i * 7) as u8).collect();
        let reply =
            |len: usize| [format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\n\r\n").as_bytes(), &data[..]].concat();
        let (asked, got) = saved(&reply(data.len()));
        assert!(asked.starts_with("GET /a/file HTTP/1.0\r\nHost: git.badcluster.dev\r\n"), "{asked}");
        let (sum, file, last) = got.unwrap();
        assert!(file == data);
        assert_eq!(last, data.len() as u64);
        assert_eq!(sum.len(), 64);
        // "abc", as the standard has it.
        let (_, abc) = saved(b"HTTP/1.1 200 OK\r\ncontent-length: 3\r\n\r\nabc");
        assert_eq!(abc.unwrap().0, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        // Cut short, too long, not there, of no known length, or moved.
        assert!(saved(&reply(data.len() + 1)).1.is_err());
        assert!(saved(&reply(data.len() - 1)).1.is_err());
        assert!(saved(b"HTTP/1.1 404 Not Found\r\nContent-Length: 3\r\n\r\nabc").1.is_err());
        assert!(saved(b"HTTP/1.1 200 OK\r\n\r\nabc").1.is_err());
        assert!(saved(b"HTTP/1.1 302 Found\r\nLocation: https://elsewhere/\r\nContent-Length: 0\r\n\r\n").1.is_err());
        assert!(saved(b"").1.is_err());
    }

    #[test]
    fn checksums() {
        let sum = "0123456789ABCDEF".repeat(4);
        let sums = format!("{sum}  badterm-a.zip\n{sum} *badterm-b.zip\nshort  badterm-c.zip\n");
        assert_eq!(checksum(&sums, "badterm-a.zip").unwrap(), sum.to_ascii_lowercase());
        assert!(checksum(&sums, "badterm-b.zip").is_ok());
        assert!(checksum(&sums, "badterm-c.zip").is_err());
        assert!(checksum(&sums, "badterm").is_err());
        // Nothing that is not a version is asked for.
        for bad in ["../0.1", "0.1/..", "v0.1.2", "", "0.1.x"] {
            let e = download(bad, "f", Path::new("/nonexistent/f"), "0", &|_, _| {}).unwrap_err();
            assert!(e.to_string().contains("not a version"), "{bad}: {e}");
        }
    }

    /// `cargo test -p badterm-core --release the_real_server -- --ignored`
    #[test]
    #[ignore]
    fn the_real_server() {
        let v = latest("test", &|_| None).unwrap().version;
        let to = std::env::temp_dir().join(format!("badterm-real-{}", std::process::id()));
        let name = format!("badterm-v{v}-windows-x64.msi");
        download(&v, &name, &to, "test", &|_, _| {}).unwrap();
        println!("{name}: {} bytes", std::fs::metadata(&to).unwrap().len());
        std::fs::remove_file(&to).unwrap();
    }

    #[test]
    fn responses() {
        let json = br#"[{"tag_name":"v0.1.8","name":"v0.1.8"}]"#;
        let plain = [b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n".as_slice(), json].concat();
        assert_eq!(parse(&body(&plain).unwrap(), "0.1.7", &|_| None).unwrap().version, "0.1.8");
        let chunked = [
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".as_slice(),
            format!("{:x}\r\n", 10).as_bytes(),
            &json[..10],
            b"\r\n",
            format!("{:x}\r\n", json.len() - 10).as_bytes(),
            &json[10..],
            b"\r\n0\r\n\r\n",
        ]
        .concat();
        assert_eq!(body(&chunked).unwrap(), json);
        assert!(body(b"HTTP/1.1 404 Not Found\r\n\r\n").is_err());
        assert!(parse(b"[]", "0.1.7", &|_| None).is_err());
    }
}
