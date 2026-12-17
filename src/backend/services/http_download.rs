use crate::backend::error::AppResult;
use crate::backend::error::AppError;
use log::{debug, warn};
use reqwest::StatusCode;
use reqwest::header::RANGE;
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

/// Stream `url` into `dest_path`, creating parent dirs, reporting
/// `(downloaded, total)` per chunk. Optionally sends one extra header and
/// hashes the body into `hasher` as it goes.
///
/// Stalled or dropped connections are retried, resuming with a `Range`
/// request when the server supports it. Gives up after `MAX_ATTEMPTS`
/// consecutive attempts that make no progress.
pub fn download_file<F>(
    url: &str,
    dest_path: &Path,
    extra_header: Option<(&str, String)>,
    mut hasher: Option<&mut Sha256>,
    mut on_progress: F,
) -> AppResult<()>
where
    F: FnMut(u64, Option<u64>),
{
    if let Some(parent) = dest_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let client = http_client(CONNECT_TIMEOUT, STALL_TIMEOUT)?;
    let mut file = File::create(dest_path)?;
    let mut downloaded = 0u64;
    let mut failures = 0;

    loop {
        let before = downloaded;
        let error = match download_attempt(
            &client,
            url,
            extra_header.as_ref(),
            &mut file,
            &mut downloaded,
            hasher.as_deref_mut(),
            &mut on_progress,
        ) {
            Ok(()) => return Ok(()),
            Err(Attempt::Fatal(error)) => return Err(error),
            Err(Attempt::Retry(error)) => error,
        };
        failures = if downloaded > before { 1 } else { failures + 1 };
        if failures >= MAX_ATTEMPTS {
            return Err(error);
        }
        warn!("Download of {url} interrupted at {downloaded} bytes, retrying: {error}");
        std::thread::sleep(Duration::from_secs(u64::from(failures)));
    }
}

enum Attempt {
    /// Network trouble: worth another try.
    Retry(AppError),
    /// The server refused or the disk failed: retrying won't help.
    Fatal(AppError),
}

/// One request, resuming from `downloaded` bytes already in `file`.
fn download_attempt<F>(
    client: &reqwest::blocking::Client,
    url: &str,
    extra_header: Option<&(&str, String)>,
    file: &mut File,
    downloaded: &mut u64,
    mut hasher: Option<&mut Sha256>,
    on_progress: &mut F,
) -> Result<(), Attempt>
where
    F: FnMut(u64, Option<u64>),
{
    let retry = |e: reqwest::Error| Attempt::Retry(e.into());
    let fatal = |e: std::io::Error| Attempt::Fatal(e.into());

    let mut request = client.get(url);
    if let Some((name, value)) = extra_header {
        request = request.header(*name, value);
    }
    if *downloaded > 0 {
        request = request.header(RANGE, format!("bytes={downloaded}-"));
    }
    let mut response = request.send().map_err(retry)?;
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

    // Anything but a partial response is the whole body again.
    if *downloaded > 0 && status != StatusCode::PARTIAL_CONTENT {
        *downloaded = 0;
        file.set_len(0).map_err(fatal)?;
        file.rewind().map_err(fatal)?;
        if let Some(hasher) = hasher.as_deref_mut() {
            *hasher = Sha256::new();
        }
    }
    let total = response.content_length().map(|len| *downloaded + len);

    let mut buf = vec![0u8; READ_CHUNK];
    loop {
        let n = response
            .read(&mut buf)
            .map_err(|e| Attempt::Retry(e.into()))?;
        if n == 0 {
            break;
        }
        if let Some(hasher) = hasher.as_deref_mut() {
            hasher.update(&buf[..n]);
        }
        file.write_all(&buf[..n]).map_err(fatal)?;
        *downloaded += n as u64;
        on_progress(*downloaded, total);
    }

    // A connection closed early must not pass for a complete file.
    match total {
        Some(total) if *downloaded < total => Err(Attempt::Retry(AppError::other(format!(
            "connection closed after {downloaded} of {total} bytes"
        )))),
        _ => Ok(()),
    }
}

/// Hex digest of everything hashed so far. Call after `download_file` when
/// verifying a checksum.
pub fn finish_digest(hasher: &mut Sha256) -> String {
    crate::backend::services::hex_digest(std::mem::take(hasher).finalize())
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

    /// Serve `body`, dropping the first connection halfway through. Returns
    /// the URL and a handle yielding each request's `Range` header.
    fn flaky_server(body: Vec<u8>) -> (String, std::thread::JoinHandle<Vec<Option<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/file.zip", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let mut ranges = Vec::new();
            for attempt in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut range = None;
                for line in BufReader::new(stream.try_clone().unwrap()).lines() {
                    let line = line.unwrap();
                    if line.is_empty() {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                        range = Some(value.trim_end_matches('-').to_string());
                    }
                }
                let start: usize = range.as_deref().map_or(0, |r| r.parse().unwrap());
                ranges.push(range);
                let status = if start > 0 { "206 Partial Content" } else { "200 OK" };
                let rest = &body[start..];
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    rest.len()
                )
                .unwrap();
                let sent = if attempt == 0 { rest.len() / 2 } else { rest.len() };
                stream.write_all(&rest[..sent]).unwrap();
            }
            ranges
        });
        (url, handle)
    }

    #[test]
    fn dropped_connection_resumes_where_it_stopped() {
        let body: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let (url, server) = flaky_server(body.clone());
        let dir = TempDir::new("download-resume");
        let dest = dir.0.join("file.zip");
        let mut hasher = Sha256::new();

        download_file(&url, &dest, None, Some(&mut hasher), |_, _| {}).unwrap();

        assert_eq!(fs::read(&dest).unwrap(), body);
        assert_eq!(finish_digest(&mut hasher), {
            let mut expected = Sha256::new();
            expected.update(&body);
            finish_digest(&mut expected)
        });
        assert_eq!(
            server.join().unwrap(),
            vec![None, Some((body.len() / 2).to_string())]
        );
    }
}
