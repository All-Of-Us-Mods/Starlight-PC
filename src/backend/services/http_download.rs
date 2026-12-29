use crate::backend::error::AppError;
use crate::backend::error::AppResult;
use log::{debug, warn};
use reqwest::StatusCode;
use reqwest::header::{CONTENT_RANGE, ETAG, HeaderMap, IF_RANGE, LAST_MODIFIED, RANGE};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Seek, Write};
use std::path::Path;
use std::time::Duration;
use zip::ZipArchive;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Blocking reqwest applies its timeout to each wait (the response head and
/// every body read), so this bounds how long a silent connection is trusted,
/// not how long a whole download may take.
const STALL_TIMEOUT: Duration = Duration::from_secs(30);
/// Consecutive failed attempts, without any new bytes, before giving up.
const MAX_ATTEMPTS: u32 = 5;
/// Wait before a retry, multiplied by the failures so far.
const RETRY_DELAY: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 1000 });
const READ_CHUNK: usize = 64 * 1024;

/// Blocking HTTP client with the given timeouts, shared by every backend
/// fetcher so connection behavior stays consistent.
pub fn http_client(
    connect_timeout: Duration,
    request_timeout: Duration,
) -> AppResult<reqwest::blocking::Client> {
    Ok(reqwest::blocking::Client::builder()
        .connect_timeout(connect_timeout)
        .timeout(request_timeout)
        .build()?)
}

/// The client for fetching files, whose size makes a total timeout useless.
pub fn file_client() -> AppResult<reqwest::blocking::Client> {
    http_client(CONNECT_TIMEOUT, STALL_TIMEOUT)
}

/// Stream `url` into `dest_path`, creating parent dirs, reporting
/// `(downloaded, total)` per chunk. Optionally sends one extra header and
/// hashes the body into `hasher` as it goes.
///
/// Stalled or dropped connections are retried. A retry resumes with a `Range`
/// request only when the server identified the file (`ETag` or
/// `Last-Modified`) and answers with exactly the requested range of that same
/// file; otherwise it starts over. Gives up after `MAX_ATTEMPTS` consecutive
/// attempts that make no progress.
pub fn download_file<F>(
    url: &str,
    dest_path: &Path,
    extra_header: Option<(&str, String)>,
    hasher: Option<&mut Sha256>,
    mut on_progress: F,
) -> AppResult<()>
where
    F: FnMut(u64, Option<u64>),
{
    if let Some(parent) = dest_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let client = file_client()?;
    let mut partial = Partial {
        file: File::create(dest_path)?,
        hasher,
        downloaded: 0,
        total: None,
        validator: None,
    };
    let mut failures = 0;

    loop {
        let before = partial.downloaded;
        let error = match partial.attempt(&client, url, extra_header.as_ref(), &mut on_progress) {
            Ok(()) => return Ok(()),
            Err(Attempt::Fatal(error)) => return Err(error),
            Err(Attempt::Retry(error)) => error,
        };
        failures = if partial.downloaded > before {
            1
        } else {
            failures + 1
        };
        if failures >= MAX_ATTEMPTS {
            return Err(error);
        }
        warn!(
            "Download of {url} interrupted at {} bytes, retrying: {error}",
            partial.downloaded
        );
        std::thread::sleep(RETRY_DELAY * failures);
    }
}

enum Attempt {
    /// Network trouble: worth another try.
    Retry(AppError),
    /// The server refused or the disk failed: retrying won't help.
    Fatal(AppError),
}

fn fatal(error: std::io::Error) -> Attempt {
    Attempt::Fatal(error.into())
}

/// A download in progress: the bytes in `file` so far, and what is needed to
/// safely append the rest.
struct Partial<'a> {
    file: File,
    hasher: Option<&'a mut Sha256>,
    downloaded: u64,
    /// Full size of the file, when the server stated it.
    total: Option<u64>,
    /// `ETag` or `Last-Modified` of the file the bytes came from, sent as
    /// `If-Range` so the server only continues that exact version.
    validator: Option<String>,
}

impl Partial<'_> {
    fn restart(&mut self) -> Result<(), Attempt> {
        self.downloaded = 0;
        self.total = None;
        self.validator = None;
        self.file.set_len(0).map_err(fatal)?;
        self.file.rewind().map_err(fatal)?;
        if let Some(hasher) = self.hasher.as_deref_mut() {
            *hasher = Sha256::new();
        }
        Ok(())
    }

    /// One request, resuming after the bytes already downloaded when that is
    /// safe.
    fn attempt<F>(
        &mut self,
        client: &reqwest::blocking::Client,
        url: &str,
        extra_header: Option<&(&str, String)>,
        on_progress: &mut F,
    ) -> Result<(), Attempt>
    where
        F: FnMut(u64, Option<u64>),
    {
        // Without a validator, appending could mix two versions of the file;
        // without the full size, a range can't be checked against it.
        if self.downloaded > 0 && (self.validator.is_none() || self.total.is_none()) {
            self.restart()?;
        }

        let mut request = client.get(url);
        if let Some((name, value)) = extra_header {
            request = request.header(*name, value);
        }
        if let Some(validator) = self.validator.as_ref().filter(|_| self.downloaded > 0) {
            request = request
                .header(RANGE, format!("bytes={}-", self.downloaded))
                .header(IF_RANGE, validator);
        }
        let mut response = request.send().map_err(|e| Attempt::Retry(e.into()))?;
        let status = response.status();
        if let Err(error) = response.error_for_status_ref() {
            return Err(
                if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
                    Attempt::Retry(error.into())
                } else {
                    Attempt::Fatal(error.into())
                },
            );
        }

        if self.downloaded > 0 && status == StatusCode::PARTIAL_CONTENT {
            // Append only if this is exactly the continuation we asked for.
            let range = response
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|value| value.to_str().ok())
                .and_then(parse_content_range);
            match range {
                Some((start, total)) if start == self.downloaded && Some(total) == self.total => {}
                _ => {
                    self.restart()?;
                    return Err(Attempt::Retry(AppError::other(
                        "server sent an unexpected range",
                    )));
                }
            }
        } else {
            // A full body: either the first request, or the file changed
            // and `If-Range` sent it whole.
            if self.downloaded > 0 {
                self.restart()?;
            }
            self.total = response.content_length();
            self.validator = validator(response.headers());
        }

        let mut buf = vec![0u8; READ_CHUNK];
        loop {
            let n = response
                .read(&mut buf)
                .map_err(|e| Attempt::Retry(e.into()))?;
            if n == 0 {
                break;
            }
            if let Some(hasher) = self.hasher.as_deref_mut() {
                hasher.update(&buf[..n]);
            }
            self.file.write_all(&buf[..n]).map_err(fatal)?;
            self.downloaded += n as u64;
            on_progress(self.downloaded, self.total);
        }

        // Compare against the full size, not this response's length, so a
        // closed connection or a capped range never passes for the whole file.
        match self.total {
            Some(total) if self.downloaded != total => Err(Attempt::Retry(AppError::other(
                format!("received {} of {total} bytes", self.downloaded),
            ))),
            _ => Ok(()),
        }
    }
}

/// A strong `ETag`, else `Last-Modified`. Weak ETags aren't valid in `If-Range`.
fn validator(headers: &HeaderMap) -> Option<String> {
    let header = |name| headers.get(name).and_then(|value| value.to_str().ok());
    header(ETAG)
        .filter(|etag| !etag.starts_with("W/"))
        .or_else(|| header(LAST_MODIFIED))
        .map(str::to_string)
}

/// `(first byte, full size)` from `Content-Range: bytes first-last/size`.
fn parse_content_range(value: &str) -> Option<(u64, u64)> {
    let (range, total) = value.strip_prefix("bytes ")?.split_once('/')?;
    let (first, last) = range.split_once('-')?;
    let (first, last, total) = (
        first.parse().ok()?,
        last.parse::<u64>().ok()?,
        total.parse().ok()?,
    );
    (first <= last && last < total).then_some((first, total))
}

/// Hex digest of everything hashed so far. Call after `download_file` when
/// verifying a checksum.
pub fn finish_digest(hasher: &mut Sha256) -> String {
    crate::backend::services::hex_digest(std::mem::take(hasher).finalize())
}

/// Whether every entry of the archive at `path` reads back with a valid CRC.
/// Tells a damaged archive apart from a destination that can't be written.
pub fn zip_is_intact(path: &Path) -> bool {
    let check = || -> AppResult<()> {
        let mut archive = ZipArchive::new(File::open(path)?)?;
        for i in 0..archive.len() {
            std::io::copy(&mut archive.by_index(i)?, &mut std::io::sink())?;
        }
        Ok(())
    };
    check().is_ok()
}

pub fn extract_zip<F>(zip_path: &Path, dest_path: &Path, mut on_progress: F) -> AppResult<()>
where
    F: FnMut(usize, usize),
{
    let file = File::open(zip_path)?;
    let mut archive = ZipArchive::new(file)?;

    let total_entries = archive.len();
    if total_entries == 0 {
        return Ok(());
    }

    for i in 0..total_entries {
        let mut entry = archive.by_index(i)?;
        let Some(entry_path) = entry.enclosed_name().map(|p| p.to_path_buf()) else {
            continue;
        };

        let output_path = dest_path.join(entry_path);
        if entry.is_dir() {
            fs::create_dir_all(&output_path)?;
        } else {
            if let Some(parent) = output_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut output = File::create(&output_path)?;
            std::io::copy(&mut entry, &mut output)?;
        }

        on_progress(i + 1, total_entries);
    }

    debug!(
        "Extracted zip archive with {} entries from {}",
        total_entries,
        zip_path.display()
    );

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::test_support::TempDir;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    #[derive(Debug, PartialEq)]
    struct Request {
        range_start: Option<usize>,
        if_range: Option<String>,
    }

    /// What one connection answers: the head's extra headers, the body as
    /// `(first, last)` bytes of `content`, and how many bytes to actually send.
    struct Reply {
        partial: bool,
        etag: Option<&'static str>,
        content: Vec<u8>,
        first: usize,
        last: usize,
        sent: usize,
    }

    fn whole(content: &[u8], etag: Option<&'static str>, sent: usize) -> Reply {
        Reply {
            partial: false,
            etag,
            content: content.to_vec(),
            first: 0,
            last: content.len() - 1,
            sent,
        }
    }

    fn range(content: &[u8], first: usize, last: usize) -> Reply {
        Reply {
            partial: true,
            etag: Some("\"v1\""),
            content: content.to_vec(),
            first,
            last,
            sent: last + 1 - first,
        }
    }

    type Handler = Box<dyn FnOnce(&Request) -> Reply + Send>;

    /// Answer one connection per `reply`, built from that request. Returns
    /// the URL and a handle yielding the requests received.
    fn server(replies: Vec<Handler>) -> (String, std::thread::JoinHandle<Vec<Request>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/file.zip", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for reply in replies {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = Request {
                    range_start: None,
                    if_range: None,
                };
                for line in BufReader::new(stream.try_clone().unwrap()).lines() {
                    let line = line.unwrap();
                    if line.is_empty() {
                        break;
                    }
                    let (name, value) = line.split_once(": ").unwrap_or_default();
                    match name.to_ascii_lowercase().as_str() {
                        "range" => {
                            let start = value.strip_prefix("bytes=").unwrap();
                            request.range_start =
                                Some(start.trim_end_matches('-').parse().unwrap());
                        }
                        "if-range" => request.if_range = Some(value.to_string()),
                        _ => {}
                    }
                }
                let reply = reply(&request);
                requests.push(request);

                let mut head = if reply.partial {
                    format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {}-{}/{}\r\n",
                        reply.first,
                        reply.last,
                        reply.content.len()
                    )
                } else {
                    "HTTP/1.1 200 OK\r\n".to_string()
                };
                if let Some(etag) = reply.etag {
                    head.push_str(&format!("ETag: {etag}\r\n"));
                }
                let body = &reply.content[reply.first..=reply.last];
                head.push_str(&format!(
                    "Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                ));
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(&body[..reply.sent]).unwrap();
            }
            requests
        });
        (url, handle)
    }

    fn content(seed: u32) -> Vec<u8> {
        (0..200_000u32).map(|i| ((i + seed) % 251) as u8).collect()
    }

    fn sha(bytes: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        finish_digest(&mut hasher)
    }

    /// Download from `url`, asserting the file and its streamed hash are `expected`.
    fn download_and_check(url: &str, expected: &[u8]) {
        let dir = TempDir::new("download");
        let dest = dir.0.join("file.zip");
        let mut hasher = Sha256::new();
        download_file(url, &dest, None, Some(&mut hasher), |_, _| {}).unwrap();
        assert!(fs::read(&dest).unwrap() == expected);
        assert_eq!(finish_digest(&mut hasher), sha(expected));
    }

    fn resumed(start: usize) -> Request {
        Request {
            range_start: Some(start),
            if_range: Some("\"v1\"".to_string()),
        }
    }

    const FRESH: Request = Request {
        range_start: None,
        if_range: None,
    };

    #[test]
    fn dropped_connection_resumes_the_same_file() {
        let v1 = content(0);
        let half = v1.len() / 2;
        let (a, b) = (v1.clone(), v1.clone());
        let (url, server) = server(vec![
            Box::new(move |_| whole(&a, Some("\"v1\""), half)),
            Box::new(move |_| range(&b, half, b.len() - 1)),
        ]);
        download_and_check(&url, &v1);
        assert_eq!(server.join().unwrap(), vec![FRESH, resumed(half)]);
    }

    #[test]
    fn capped_range_keeps_downloading_to_the_full_size() {
        let v1 = content(0);
        let (a, b, c) = (v1.clone(), v1.clone(), v1.clone());
        let (url, server) = server(vec![
            Box::new(move |_| whole(&a, Some("\"v1\""), 50_000)),
            // A complete response that still ends short of the file.
            Box::new(move |_| range(&b, 50_000, 99_999)),
            Box::new(move |_| range(&c, 100_000, c.len() - 1)),
        ]);
        download_and_check(&url, &v1);
        assert_eq!(
            server.join().unwrap(),
            vec![FRESH, resumed(50_000), resumed(100_000)]
        );
    }

    #[test]
    fn changed_file_is_downloaded_whole_instead_of_appended() {
        let (v1, v2) = (content(0), content(7));
        let expected = v2.clone();
        let (url, server) = server(vec![
            Box::new(move |_| whole(&v1, Some("\"v1\""), 50_000)),
            // `If-Range: "v1"` no longer matches, so the server sends v2 whole.
            Box::new(move |_| whole(&v2, Some("\"v2\""), v2.len())),
        ]);
        download_and_check(&url, &expected);
        assert_eq!(server.join().unwrap(), vec![FRESH, resumed(50_000)]);
    }

    #[test]
    fn unidentified_file_is_not_resumed() {
        let v1 = content(0);
        let (a, b) = (v1.clone(), v1.clone());
        let (url, server) = server(vec![
            Box::new(move |_| whole(&a, None, 50_000)),
            Box::new(move |_| whole(&b, None, b.len())),
        ]);
        download_and_check(&url, &v1);
        assert_eq!(server.join().unwrap(), vec![FRESH, FRESH]);
    }

    #[test]
    fn mismatched_content_range_restarts() {
        let v1 = content(0);
        let (a, b, c) = (v1.clone(), v1.clone(), v1.clone());
        let (url, server) = server(vec![
            Box::new(move |_| whole(&a, Some("\"v1\""), 50_000)),
            // Starts somewhere other than where we asked.
            Box::new(move |_| range(&b, 40_000, b.len() - 1)),
            Box::new(move |_| whole(&c, Some("\"v1\""), c.len())),
        ]);
        download_and_check(&url, &v1);
        assert_eq!(server.join().unwrap(), vec![FRESH, resumed(50_000), FRESH]);
    }

    #[test]
    fn content_range_parsing() {
        assert_eq!(parse_content_range("bytes 10-19/100"), Some((10, 100)));
        assert_eq!(parse_content_range("bytes 10-19/*"), None);
        assert_eq!(parse_content_range("bytes 20-19/100"), None);
        assert_eq!(parse_content_range("bytes 10-100/100"), None);
    }
}
