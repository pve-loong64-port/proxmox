//! # Proxmox REST server
//!
//! This module provides convenient building blocks to implement a
//! REST server.
//!
//! ## Features
//!
//! * highly threaded code, uses Rust async
//! * static API definitions using schemas
//! * support for long running worker tasks (threads or async tokio tasks)
//! * supports separate access and authentication log files
//! * extra control socket to trigger management operations
//!   - logfile rotation
//!   - worker task management
//! * generic interface to authenticate user

#![cfg_attr(docsrs, feature(doc_cfg, doc_auto_cfg))]

use std::fmt;
use std::sync::LazyLock;

use anyhow::{Error, format_err};
use nix::unistd::Pid;

use proxmox_sys::fs::CreateOptions;
use proxmox_sys::linux::procfs::PidStat;

mod compression;
pub use compression::*;

pub mod formatter;

mod environment;
pub use environment::*;

mod api_config;
pub use api_config::{ApiConfig, AuthError, AuthHandler, IndexHandler};

mod rest;
pub use rest::{Redirector, RestServer};

mod static_files;

pub mod connection;

mod worker_task;
pub use worker_task::*;

mod h2service;
pub use h2service::*;

static PID: LazyLock<i32> = LazyLock::new(|| unsafe { libc::getpid() });
static PSTART: LazyLock<u64> = LazyLock::new(|| {
    PidStat::read_from_pid(Pid::from_raw(*PID))
        .unwrap()
        .starttime
});

/// Returns the current process ID (see [libc::getpid])
///
/// The value is cached at startup (so it is invalid after a fork)
pub(crate) fn pid() -> i32 {
    *PID
}

/// Returns the starttime of the process (see [PidStat])
///
/// The value is cached at startup (so it is invalid after a fork)
pub(crate) fn pstart() -> u64 {
    *PSTART
}

/// Helper to write the PID into a file
pub fn write_pid(pid_fn: &str) -> Result<(), Error> {
    let pid_str = format!("{}\n", *PID);
    proxmox_sys::fs::replace_file(pid_fn, pid_str.as_bytes(), CreateOptions::new(), false)
}

/// Helper to read the PID from a file
pub fn read_pid(pid_fn: &str) -> Result<i32, Error> {
    let pid = proxmox_sys::fs::file_get_contents(pid_fn)?;
    let pid = std::str::from_utf8(&pid)?.trim();
    pid.parse()
        .map_err(|err| format_err!("could not parse pid - {}", err))
}

/// Extract a specific cookie from cookie header.
/// We assume cookie_name is already url encoded.
pub fn extract_cookie(cookie: &str, cookie_name: &str) -> Option<String> {
    for pair in cookie.split(';') {
        // skip anything that is not a `name=value` pair instead of giving up on the whole header,
        // a single bogus cookie must not hide the one we are looking for
        let Some((name, value)) = pair.split_once('=') else {
            continue;
        };
        let (name, value) = (name.trim(), value.trim());

        if name == cookie_name {
            use percent_encoding::percent_decode;
            if let Ok(value) = percent_decode(value.as_bytes()).decode_utf8() {
                return Some(value.into());
            } else {
                return None; // Cookie format error
            }
        }
    }

    None
}

/// Extract a specific cookie from a HeaderMap's `Cookie` headers.
/// We assume `cookie_name` is already url encoded.
pub fn cookie_from_header(headers: &http::HeaderMap, cookie_name: &str) -> Option<String> {
    for value in headers.get_all(http::header::COOKIE) {
        let Ok(cookie) = value.to_str() else {
            continue;
        };
        if let Some(found) = extract_cookie(cookie, cookie_name) {
            return Some(found);
        }
    }
    None
}

/// normalize uri path
///
/// Do not allow ".", "..", or hidden files ".XXXX"
/// Also remove empty path components
pub fn normalize_path_with_components(
    path: &str,
) -> Result<(String, Vec<&str>), IllegalPathComponents> {
    let items = path.split('/');

    let mut path = String::new();
    let mut components = vec![];

    for name in items {
        if name.is_empty() {
            continue;
        }
        if name.starts_with('.') {
            return Err(IllegalPathComponents);
        }
        path.push('/');
        path.push_str(name);
        components.push(name);
    }

    Ok((path, components))
}

#[derive(Debug)]
pub struct IllegalPathComponents;

impl std::error::Error for IllegalPathComponents {}

impl fmt::Display for IllegalPathComponents {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("path contains illegal components")
    }
}

/// Normalize a uri path by stripping empty components.
/// Components starting with a '.' are illegal.
pub fn normalize_path(path: &str) -> Result<String, IllegalPathComponents> {
    let mut output = String::with_capacity(path.len());
    for item in path.split('/') {
        if item.is_empty() {
            continue;
        }

        if item.starts_with('.') {
            return Err(IllegalPathComponents);
        }

        output.push('/');
        output.push_str(item);
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_stripped_of_empty_components() {
        assert_eq!(normalize_path("/a//b///c/").unwrap(), "/a/b/c");
        assert_eq!(normalize_path("a/b").unwrap(), "/a/b");
        assert_eq!(normalize_path("/").unwrap(), "");
        assert_eq!(normalize_path("").unwrap(), "");
    }

    #[test]
    fn dot_components_are_rejected() {
        for path in [
            "/..",
            "/a/../b",
            "/./a",
            "/a/.hidden",
            "/.git/config",
            "/a/..",
        ] {
            assert!(normalize_path(path).is_err(), "accepted {path}");
            assert!(
                normalize_path_with_components(path).is_err(),
                "accepted {path}"
            );
        }
    }

    #[test]
    fn percent_encoding_is_left_untouched() {
        // the path is used as-is for file lookups, so it must not be decoded here: if decoding is
        // ever added it has to happen *before* the dot check, not after
        let (path, components) = normalize_path_with_components("/%2e%2e/etc").unwrap();

        assert_eq!(path, "/%2e%2e/etc");
        assert_eq!(components, ["%2e%2e", "etc"]);
    }

    #[test]
    fn components_match_the_normalized_path() {
        let (path, components) = normalize_path_with_components("//api2//json/").unwrap();

        assert_eq!(path, "/api2/json");
        assert_eq!(components, ["api2", "json"]);
    }

    #[test]
    fn cookies_are_looked_up_by_exact_name() {
        let cookie = "foo=1; PBSAuthCookie=ticket; foobar=2";

        assert_eq!(
            extract_cookie(cookie, "PBSAuthCookie"),
            Some("ticket".to_string())
        );
        assert_eq!(extract_cookie(cookie, "AuthCookie"), None);
        assert_eq!(extract_cookie(cookie, "foo"), Some("1".to_string()));
    }

    #[test]
    fn cookie_values_are_percent_decoded() {
        assert_eq!(
            extract_cookie("PBSAuthCookie=PBS%3Aroot%40pam%3A1234", "PBSAuthCookie"),
            Some("PBS:root@pam:1234".to_string())
        );
    }

    #[test]
    fn a_bogus_pair_does_not_hide_later_cookies() {
        assert_eq!(
            extract_cookie("bogus; PBSAuthCookie=ticket", "PBSAuthCookie"),
            Some("ticket".to_string())
        );
        assert_eq!(extract_cookie("", "PBSAuthCookie"), None);
    }

    #[test]
    fn cookies_are_read_from_the_header_map() {
        let mut headers = http::HeaderMap::new();
        assert_eq!(cookie_from_header(&headers, "PBSAuthCookie"), None);

        headers.insert("cookie", "PBSAuthCookie=ticket".parse().unwrap());
        assert_eq!(
            cookie_from_header(&headers, "PBSAuthCookie"),
            Some("ticket".to_string())
        );

        // HTTP/2 clients may split cookies across multiple Cookie header fields (RFC 9113 §8.2.3).
        headers.append("cookie", "PBSLangCookie=de".parse().unwrap());
        headers.append("cookie", "PBSThemeCookie=dark".parse().unwrap());
        assert_eq!(
            cookie_from_header(&headers, "PBSLangCookie"),
            Some("de".to_string())
        );
        assert_eq!(
            cookie_from_header(&headers, "PBSThemeCookie"),
            Some("dark".to_string())
        );
    }
}
