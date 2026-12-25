//! Reading cache entries from a local directory or a static `https://` site.

use super::BinaryCacheError;
use crate::source::{AcquisitionError, DEFAULT_DOWNLOAD_TIMEOUT, HttpTransport};
use std::fmt;
use std::fs;
use std::io::{self, Read, Write};
use std::path::PathBuf;

/// Where one binary cache is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Location {
    Directory(PathBuf),
    /// Without a trailing slash.
    Https(String),
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Directory(path) => write!(f, "{}", path.display()),
            Self::Https(url) => f.write_str(url),
        }
    }
}

impl Location {
    /// An absolute directory path or an `https://` base URL.
    pub fn parse(text: &str) -> Result<Self, BinaryCacheError> {
        if let Some(rest) = text.strip_prefix("https://") {
            let host = rest.split('/').next().unwrap_or_default();
            if host.is_empty() || host.contains('@') || rest.contains(['?', '#']) {
                return Err(BinaryCacheError::Config(
                    "a cache URL needs a host and no credentials, query or fragment".to_string(),
                ));
            }
            return Ok(Self::Https(text.trim_end_matches('/').to_string()));
        }
        let path = PathBuf::from(text);
        if text.contains("://") || !path.is_absolute() {
            return Err(BinaryCacheError::Config(format!(
                "cache '{text}' must be an absolute directory path or an https:// URL"
            )));
        }
        Ok(Self::Directory(path))
    }

    /// Streams the file at `relative` into `out`, reading at most `max` bytes.
    /// `Ok(false)` means the cache is reachable and has no such file.
    pub(crate) fn fetch(
        &self,
        relative: &str,
        max: u64,
        out: &mut dyn Write,
        transport: &dyn HttpTransport,
    ) -> Result<bool, BinaryCacheError> {
        let too_large = || {
            BinaryCacheError::Rejected(format!("'{relative}' is larger than the {max} byte limit"))
        };
        match self {
            Self::Directory(root) => {
                let unreachable = |err: io::Error| {
                    BinaryCacheError::Unreachable(format!("cannot read '{self}': {err}"))
                };
                if !fs::metadata(root).map_err(unreachable)?.is_dir() {
                    return Err(unreachable(io::Error::other("not a directory")));
                }
                let path = root.join(relative);
                let meta = match fs::metadata(&path) {
                    Ok(meta) => meta,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
                    Err(err) => return Err(unreachable(err)),
                };
                // Also keeps a pipe or device from being opened.
                if !meta.is_file() {
                    return Err(BinaryCacheError::Rejected(format!(
                        "'{relative}' is not a regular file"
                    )));
                }
                let mut file = fs::File::open(path).map_err(unreachable)?.take(max + 1);
                if io::copy(&mut file, out)? > max {
                    return Err(too_large());
                }
                Ok(true)
            }
            Self::Https(base) => {
                let url = format!("{base}/{relative}");
                match transport.download_to(&url, out, max, DEFAULT_DOWNLOAD_TIMEOUT) {
                    Ok(_) => Ok(true),
                    Err(AcquisitionError::DownloadFailed {
                        status: Some(404), ..
                    }) => Ok(false),
                    Err(AcquisitionError::DownloadSizeExceeded { .. }) => Err(too_large()),
                    Err(err) => Err(BinaryCacheError::Unreachable(err.to_string())),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::MockHttpTransport;

    #[test]
    fn only_absolute_directories_and_https_are_accepted() {
        for bad in [
            "relative/dir",
            "http://host/c",
            "file:///tmp/c",
            "https://",
            "",
        ] {
            assert!(Location::parse(bad).is_err(), "{bad}");
        }
        assert!(Location::parse("https://user:pw@host/c").is_err());
        assert_eq!(
            Location::parse("https://host/c/").unwrap(),
            Location::Https("https://host/c".to_string())
        );
    }

    #[test]
    fn https_reads_are_limited_and_distinguish_a_miss() {
        let transport = MockHttpTransport::new();
        transport.add_response("https://host/c/a", vec![7; 16]);
        transport.add_network_error("https://host/c/down", "refused");
        let cache = Location::parse("https://host/c").unwrap();
        let mut out = Vec::new();
        assert!(cache.fetch("a", 16, &mut out, &transport).unwrap());
        assert_eq!(out, vec![7; 16]);
        assert!(!cache.fetch("b", 16, &mut out, &transport).unwrap());
        assert!(matches!(
            cache.fetch("a", 15, &mut Vec::new(), &transport),
            Err(BinaryCacheError::Rejected(_))
        ));
        assert!(matches!(
            cache.fetch("down", 16, &mut Vec::new(), &transport),
            Err(BinaryCacheError::Unreachable(_))
        ));
    }
}
