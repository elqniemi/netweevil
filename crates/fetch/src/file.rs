//! A file that is downloaded next to its final place, resumed after a break,
//! checked, and then renamed.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};

use crate::progress::Progress;
use crate::secrets::Secrets;
use crate::transport::{HttpRequest, HttpResponse, HttpTransport, send};

const COPY_BUFFER_BYTES: usize = 1 << 20;

fn last_segment(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// One request for an address that the user gave, without retries.
fn request(transport: &dyn HttpTransport, mut request: HttpRequest) -> Result<HttpResponse> {
    request.local_redirects = true;
    send(transport, &request, &Secrets::new())
}

/// A small text file. `None` when the server does not have it.
pub fn fetch_text(transport: &dyn HttpTransport, url: &str, limit: u64) -> Result<(u16, String)> {
    let response = request(transport, HttpRequest::get(url))?;
    let status = response.status;
    if status != 200 {
        return Ok((status, String::new()));
    }
    let text = response
        .text(limit)
        .with_context(|| format!("reading {url}"))?;
    Ok((status, text))
}

pub fn file_name_from_url(url: &str) -> Result<String> {
    let path = url
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .trim_end_matches('/');
    let (scheme, rest) = path
        .split_once("://")
        .ok_or_else(|| anyhow!("'{url}' is not an http(s) URL"))?;
    if scheme != "http" && scheme != "https" {
        bail!("'{url}' is not an http(s) URL");
    }
    match rest.split_once('/') {
        Some((_, file_path)) if !file_path.is_empty() => {
            let file = last_segment(file_path);
            if file.is_empty() || file == "." || file == ".." {
                bail!("'{url}' has no file name");
            }
            Ok(file.to_string())
        }
        _ => bail!("'{url}' has no file name"),
    }
}

/// The md5 hex digest from a `.md5` sidecar (`<hex>  <file>`).
pub fn parse_md5_sidecar(text: &str) -> Option<String> {
    let token = text.split_whitespace().next()?.to_ascii_lowercase();
    (token.len() == 32 && token.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(token)
}

/// Parses `Content-Range: bytes <start>-<end>/<total|*>`.
pub fn parse_content_range(value: &str) -> Option<(u64, u64, Option<u64>)> {
    let range = value.trim().strip_prefix("bytes")?.trim_start();
    let (span, total) = range.split_once('/')?;
    let (start, end) = span.split_once('-')?;
    let total = match total.trim() {
        "*" => None,
        total => Some(total.parse().ok()?),
    };
    Some((start.trim().parse().ok()?, end.trim().parse().ok()?, total))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumePlan {
    /// Start from an empty `.part` file.
    Restart,
    /// Request the remaining bytes from this offset.
    Resume(u64),
    /// The `.part` file already holds the full length.
    Complete,
}

/// Decides how to continue from a `.part` file of `part_len` bytes that was
/// written from `part_source` (the resolved URL and length recorded next to
/// it).
pub fn resume_plan(
    part_len: u64,
    part_source: Option<&str>,
    source: &str,
    remote_len: Option<u64>,
) -> ResumePlan {
    if part_len == 0 || part_source != Some(source) {
        return ResumePlan::Restart;
    }
    match remote_len {
        Some(total) if part_len == total => ResumePlan::Complete,
        Some(total) if part_len > total => ResumePlan::Restart,
        _ => ResumePlan::Resume(part_len),
    }
}

pub fn source_identity(url: &str, remote_len: Option<u64>) -> String {
    match remote_len {
        Some(len) => format!("{url} {len}"),
        None => url.to_string(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchStatus {
    Downloaded,
    Current,
}

#[derive(Debug)]
pub struct FetchOutcome {
    pub path: PathBuf,
    pub status: FetchStatus,
}

/// Remote facts about a download: the URL after redirects, its length and
/// its md5 when the server publishes a `.md5` sidecar.
#[derive(Debug)]
pub struct RemoteFile {
    pub url: String,
    pub len: Option<u64>,
    pub md5: Option<String>,
}

pub fn probe_remote(transport: &dyn HttpTransport, url: &str) -> Result<RemoteFile> {
    let response = request(transport, HttpRequest::head(url))?;
    let status = response.status;
    if !(200..300).contains(&status) {
        bail!("{url} returned HTTP {status}");
    }
    let len = response.content_length();
    let resolved = response.url;
    let mut md5 = fetch_md5(transport, &format!("{resolved}.md5"))?;
    if md5.is_none() && resolved != url {
        md5 = fetch_md5(transport, &format!("{url}.md5"))?;
    }
    Ok(RemoteFile {
        url: resolved,
        len,
        md5,
    })
}

fn fetch_md5(transport: &dyn HttpTransport, url: &str) -> Result<Option<String>> {
    let (status, text) = fetch_text(transport, url, 4096)?;
    if status != 200 {
        return Ok(None);
    }
    Ok(parse_md5_sidecar(&text))
}

fn file_md5(path: &Path) -> Result<String> {
    let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut context = md5::Context::new();
    hash_reader(&mut file, &mut context).with_context(|| format!("reading {}", path.display()))?;
    Ok(format!("{:x}", context.finalize()))
}

fn hash_reader(reader: &mut impl Read, context: &mut md5::Context) -> io::Result<u64> {
    let mut buffer = vec![0_u8; COPY_BUFFER_BYTES];
    let mut total = 0_u64;
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            return Ok(total);
        }
        context.consume(&buffer[..read]);
        total += read as u64;
    }
}

pub fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// Downloads a file into a directory under the name that it has in the URL.
/// A current file is left alone, and a broken download continues.
pub fn fetch_file(
    transport: &dyn HttpTransport,
    url: &str,
    out_dir: &Path,
    force: bool,
    show_progress: bool,
) -> Result<FetchOutcome> {
    let file_name = file_name_from_url(url)?;
    let path = out_dir.join(&file_name);
    let part_path = with_suffix(&path, ".part");
    let source_path = with_suffix(&path, ".part.source");
    let remote = probe_remote(transport, url)?;

    if !force && path.is_file() && local_is_current(&path, &remote)? {
        return Ok(FetchOutcome {
            path,
            status: FetchStatus::Current,
        });
    }

    fs::create_dir_all(out_dir).with_context(|| format!("creating {}", out_dir.display()))?;
    let source = source_identity(&remote.url, remote.len);
    let part_len = if force {
        0
    } else {
        fs::metadata(&part_path).map(|meta| meta.len()).unwrap_or(0)
    };
    let part_source = fs::read_to_string(&source_path).ok();
    let plan = resume_plan(
        part_len,
        part_source.as_deref().map(str::trim),
        &source,
        remote.len,
    );
    fs::write(&source_path, &source)
        .with_context(|| format!("writing {}", source_path.display()))?;

    let mut context = md5::Context::new();
    let offset = match plan {
        ResumePlan::Restart => {
            File::create(&part_path)
                .with_context(|| format!("creating {}", part_path.display()))?;
            0
        }
        ResumePlan::Resume(_) | ResumePlan::Complete => {
            let mut part = File::open(&part_path)
                .with_context(|| format!("opening {}", part_path.display()))?;
            hash_reader(&mut part, &mut context)
                .with_context(|| format!("reading {}", part_path.display()))?
        }
    };

    let written = if plan == ResumePlan::Complete {
        offset
    } else {
        download_into(
            transport,
            &remote,
            &part_path,
            offset,
            &mut context,
            show_progress,
        )?
    };

    if let Some(total) = remote.len
        && written != total
    {
        bail!(
            "{} has {written} bytes, expected {total}; run the command again to resume",
            part_path.display()
        );
    }
    let digest = format!("{:x}", context.finalize());
    if let Some(expected) = remote.md5.as_deref()
        && digest != expected
    {
        let _ = fs::remove_file(&part_path);
        let _ = fs::remove_file(&source_path);
        bail!(
            "md5 mismatch for {}: expected {expected}, got {digest}",
            remote.url
        );
    }
    fs::rename(&part_path, &path)
        .with_context(|| format!("renaming {} to {}", part_path.display(), path.display()))?;
    let _ = fs::remove_file(&source_path);
    Ok(FetchOutcome {
        path,
        status: FetchStatus::Downloaded,
    })
}

fn local_is_current(path: &Path, remote: &RemoteFile) -> Result<bool> {
    let local_len = fs::metadata(path)
        .with_context(|| format!("reading {}", path.display()))?
        .len();
    if remote.len.is_some_and(|len| len != local_len) {
        return Ok(false);
    }
    match remote.md5.as_deref() {
        Some(expected) => Ok(file_md5(path)? == expected),
        None => Ok(remote.len.is_some()),
    }
}

/// Streams the remote body into `part_path` from `offset`, restarting from
/// zero when the server ignores the range. Returns the final file length.
fn download_into(
    transport: &dyn HttpTransport,
    remote: &RemoteFile,
    part_path: &Path,
    offset: u64,
    context: &mut md5::Context,
    show_progress: bool,
) -> Result<u64> {
    let mut get = HttpRequest::get(&remote.url);
    if offset > 0 {
        get = get.header("Range", format!("bytes={offset}-"));
    }
    let response = request(transport, get)?;
    let status = response.status;
    let (start, mut file) = match status {
        206 => {
            let (start, _, _) = response
                .header("content-range")
                .and_then(parse_content_range)
                .ok_or_else(|| anyhow!("{} sent 206 without a Content-Range", remote.url))?;
            if start != offset {
                bail!("{} resumed at byte {start}, requested {offset}", remote.url);
            }
            let file = OpenOptions::new()
                .append(true)
                .open(part_path)
                .with_context(|| format!("opening {}", part_path.display()))?;
            (offset, file)
        }
        200 => {
            if offset > 0 {
                *context = md5::Context::new();
            }
            let file = File::create(part_path)
                .with_context(|| format!("creating {}", part_path.display()))?;
            (0, file)
        }
        416 => {
            let _ = fs::remove_file(part_path);
            bail!(
                "{} rejected the resume range; run the command again to restart",
                remote.url
            );
        }
        _ => bail!("{} returned HTTP {status}", remote.url),
    };

    let mut progress = Progress::new(start, remote.len, show_progress);
    let mut body = response.body;
    let written = copy_body(&mut body, &mut file, start, None, &mut |chunk, written| {
        context.consume(chunk);
        progress.update(written);
    })
    .with_context(|| format!("downloading {} to {}", remote.url, part_path.display()))?;
    file.sync_all()
        .with_context(|| format!("writing {}", part_path.display()))?;
    progress.finish(written);
    Ok(written)
}

/// Copies a body to a file. `start` is the number of bytes that the file
/// has already; `each` sees every block and the length of the file after it.
/// Returns the final length. With a `limit`, a longer file is an error.
pub fn copy_body(
    body: &mut dyn Read,
    file: &mut File,
    start: u64,
    limit: Option<u64>,
    each: &mut dyn FnMut(&[u8], u64),
) -> Result<u64> {
    let mut buffer = vec![0_u8; COPY_BUFFER_BYTES];
    let mut written = start;
    loop {
        let read = match body.read(&mut buffer) {
            Ok(0) => return Ok(written),
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error).context("the connection broke"),
        };
        written += read as u64;
        if let Some(limit) = limit
            && written > limit
        {
            bail!("the file is larger than the limit of {limit} bytes");
        }
        file.write_all(&buffer[..read])
            .context("writing the file")?;
        each(&buffer[..read], written);
    }
}
