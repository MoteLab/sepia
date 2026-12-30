use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};

use sepia_core::{BookError, MAX_IMAGE_PIXELS, ResourceLimitKind};

/// Unified security & resource limits enforced at EPUB parse/load entrypoints (§4.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceLimits {
    pub max_zip_entries: usize,
    pub max_xhtml_bytes: u64,
    pub max_resource_bytes: u64,
    pub max_total_decompressed_bytes: u64,
    pub max_image_pixels: u64,
    pub max_dom_depth: usize,
    pub max_dom_nodes: usize,
    pub max_dom_text_bytes: usize,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            max_zip_entries: 20_000,
            max_xhtml_bytes: 32 * 1024 * 1024,
            max_resource_bytes: 64 * 1024 * 1024,
            max_total_decompressed_bytes: 1024 * 1024 * 1024,
            max_image_pixels: MAX_IMAGE_PIXELS,
            max_dom_depth: 256,
            max_dom_nodes: 200_000,
            max_dom_text_bytes: 32 * 1024 * 1024,
        }
    }
}

/// Reads from `reader` using `take(single_limit + 1)` so over-limit entries always return
/// an explicit `ResourceLimitExceeded` error and truncated data is NEVER handed to a parser.
/// Also tracks cumulative decompressed bytes across the book session.
pub fn read_bounded<R: Read>(
    reader: R,
    single_limit: u64,
    kind: ResourceLimitKind,
    session_decompressed: &AtomicU64,
    max_total: u64,
    context: &str,
) -> Result<Vec<u8>, BookError> {
    read_bounded_with_hint(
        reader,
        single_limit,
        kind,
        session_decompressed,
        max_total,
        context,
        0,
    )
}

pub(crate) fn read_bounded_with_hint<R: Read>(
    reader: R,
    single_limit: u64,
    kind: ResourceLimitKind,
    session_decompressed: &AtomicU64,
    max_total: u64,
    context: &str,
    size_hint: usize,
) -> Result<Vec<u8>, BookError> {
    let mut limited = reader.take(single_limit.saturating_add(1));
    let cap = size_hint
        .min(single_limit.min(usize::MAX as u64) as usize)
        .min(4 * 1024 * 1024);
    let mut out = Vec::with_capacity(cap);
    let mut chunk = [0u8; 16 * 1024];

    loop {
        let n = limited.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        let next_len = (out.len() as u64).saturating_add(n as u64);
        if next_len > single_limit {
            return Err(BookError::ResourceLimitExceeded {
                kind,
                limit: single_limit,
                actual: Some(next_len),
                context: context.to_string(),
            });
        }
        let new_total = session_decompressed
            .fetch_add(n as u64, Ordering::Relaxed)
            .saturating_add(n as u64);
        if new_total > max_total {
            return Err(BookError::ResourceLimitExceeded {
                kind: ResourceLimitKind::TotalDecompressedBytes,
                limit: max_total,
                actual: Some(new_total),
                context: context.to_string(),
            });
        }
        out.extend_from_slice(&chunk[..n]);
    }

    Ok(out)
}

/// Resolves a relative href against `current_doc_path` inside the EPUB archive,
/// blocking external/network/script URIs and any path traversal escaping the archive root.
pub fn resolve_relative_href(
    current_doc_path: &str,
    raw_href: &str,
) -> Result<(String, Option<String>), BookError> {
    let trimmed = raw_href.trim();
    let (before_frag, frag) = match trimmed.split_once('#') {
        Some((p, f)) => {
            let decoded_frag = percent_decode(f).unwrap_or_else(|_| f.to_string());
            (p, (!decoded_frag.is_empty()).then_some(decoded_frag))
        }
        None => (trimmed, None),
    };
    let path_part = before_frag.split('?').next().unwrap_or(before_frag).trim();

    if path_part.is_empty() {
        return Ok((current_doc_path.to_string(), frag));
    }

    let base_dir = match current_doc_path.rfind('/') {
        Some(pos) => &current_doc_path[..pos],
        None => "",
    };
    let normalized = normalize_path(base_dir, path_part, raw_href)?;
    Ok((normalized, frag))
}

/// Normalizes an archive-root-relative path (such as OPF `full-path` or ZIP entry names).
pub fn normalize_archive_root_path(raw_path: &str) -> Result<String, BookError> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return Err(BookError::PathTraversal(raw_path.to_string()));
    }
    normalize_path("", trimmed, raw_path)
}

fn normalize_path(base_dir: &str, path: &str, raw: &str) -> Result<String, BookError> {
    check_no_external_or_scheme(path, raw)?;
    let decoded;
    let path = if path.contains('%') {
        decoded = percent_decode(path)?;
        check_no_external_or_scheme(&decoded, raw)?;
        decoded.as_str()
    } else {
        path
    };
    if path.starts_with(['/', '\\']) {
        return Err(BookError::PathTraversal(raw.to_string()));
    }
    normalize_joined(base_dir, path, raw)
}

fn check_no_external_or_scheme(path: &str, raw_for_err: &str) -> Result<(), BookError> {
    if path.starts_with("//") || path.starts_with("\\\\") {
        return Err(BookError::ExternalAccessDenied(raw_for_err.to_string()));
    }
    // Check scheme or Windows drive letter in the first path segment (before `/` or `\`).
    let first_seg = path.split(['/', '\\']).next().unwrap_or(path);
    if let Some((prefix, _)) = first_seg.split_once(':') {
        let lower = prefix.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "http"
                | "https"
                | "file"
                | "ftp"
                | "ftps"
                | "mailto"
                | "javascript"
                | "vbscript"
                | "data"
                | "blob"
                | "about"
                | "ws"
                | "wss"
                | "tel"
        ) {
            return Err(BookError::ExternalAccessDenied(raw_for_err.to_string()));
        }
        // Single ASCII letter followed by `:` is a Windows drive path (`C:\...`).
        if prefix.len() == 1 && prefix.as_bytes()[0].is_ascii_alphabetic() {
            return Err(BookError::PathTraversal(raw_for_err.to_string()));
        }
        // Any other URI scheme before a slash is external/unsupported.
        if !prefix.is_empty()
            && prefix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        {
            return Err(BookError::ExternalAccessDenied(raw_for_err.to_string()));
        }
    }
    Ok(())
}

fn normalize_joined(base_dir: &str, rel: &str, raw_for_err: &str) -> Result<String, BookError> {
    // Keep a trailing slash per segment, so ".." removes exactly one
    // segment without allocating a separate stack of slices.
    let mut path = String::with_capacity(base_dir.len() + 1 + rel.len());
    for seg in base_dir.split(['/', '\\']) {
        if !seg.is_empty() && seg != "." {
            path.push_str(seg);
            path.push('/');
        }
    }
    for seg in rel.split(['/', '\\']) {
        match seg {
            "" | "." => continue,
            ".." => {
                if path.pop().is_none() {
                    return Err(BookError::PathTraversal(raw_for_err.to_string()));
                }
                path.truncate(path.rfind('/').map_or(0, |pos| pos + 1));
            }
            other => {
                if other.contains('\0') {
                    return Err(BookError::PathTraversal(raw_for_err.to_string()));
                }
                path.push_str(other);
                path.push('/');
            }
        }
    }
    if path.pop().is_none() {
        return Err(BookError::PathTraversal(raw_for_err.to_string()));
    }
    Ok(path)
}

pub fn percent_decode(input: &str) -> Result<String, BookError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            let b = (h << 4) | l;
            if b == 0 {
                return Err(BookError::PathTraversal(input.to_string()));
            }
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out)
        .map_err(|_| BookError::ParseError(format!("invalid UTF-8 in path: {input}")))
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_escaped_and_plain_segments_without_crossing_the_archive_root() {
        let from = "OEBPS/正文/ch.xhtml";
        for href in [
            "../Images/./封面.png",
            r"..\Images\\封面.png",
            "%2e%2e%2fImages//封面.png",
        ] {
            assert_eq!(
                resolve_relative_href(from, href).unwrap().0,
                "OEBPS/Images/封面.png"
            );
        }
        for href in [
            "../../../secret",
            "../%2e%2e/../secret",
            "x%00y",
            "x\0y",
            "C%3A/foo",
            "https%3A//example.invalid/file",
            "%2F%2Fexample.invalid/file",
        ] {
            assert!(resolve_relative_href(from, href).is_err(), "{href}");
            assert!(normalize_archive_root_path(href).is_err(), "{href}");
        }
    }
}
