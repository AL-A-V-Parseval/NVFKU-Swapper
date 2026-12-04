//! Blocking HTTPS transport. Proxy URLs are never emitted in errors.
use crate::rolling::LookupError;
use reqwest::blocking::{Client, Response};
use reqwest::{redirect::Policy, Proxy};
use std::{
    io::{self, Read},
    time::Duration,
};

pub struct Http {
    clients: Vec<Client>,
}

const AMBIENT: &[&str] = &["https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"];

fn routes(explicit: &str, ambient: Option<&str>) -> Vec<String> {
    let explicit = explicit.trim();
    if !explicit.is_empty() && !explicit.eq_ignore_ascii_case("direct") {
        return vec![explicit.into(), String::new()];
    }
    let mut routes = vec![String::new()];
    if let Some(proxy) = ambient
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("direct"))
    {
        routes.push(proxy.into());
    }
    routes
}

enum Failure {
    Permanent(LookupError),
    Server(u16),
    Transient(LookupError),
}

fn attempt<T>(
    count: usize,
    attempts: usize,
    mut send: impl FnMut(usize) -> Result<T, Failure>,
    mut wait: impl FnMut(Duration),
) -> Result<T, LookupError> {
    for route in 0..count {
        for number in 0..attempts {
            let exhausted = number + 1 == attempts;
            match send(route) {
                Ok(value) => return Ok(value),
                Err(Failure::Permanent(error)) => return Err(error),
                Err(Failure::Server(code)) if exhausted => return Err(LookupError::Status(code)),
                Err(Failure::Transient(error)) if exhausted => {
                    if route + 1 == count {
                        return Err(error);
                    }
                    break;
                }
                Err(_) => wait(Duration::from_secs(1 << number)),
            }
        }
    }
    Err(LookupError::Other("no HTTPS route configured".into()))
}

fn transient_io(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut cause = Some(error);
    while let Some(source) = cause {
        if let Some(io) = source.downcast_ref::<io::Error>() {
            if matches!(
                io.kind(),
                io::ErrorKind::TimedOut
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::ConnectionAborted
                    | io::ErrorKind::UnexpectedEof
                    | io::ErrorKind::NetworkUnreachable
                    | io::ErrorKind::HostUnreachable
                    | io::ErrorKind::BrokenPipe
            ) || io.raw_os_error() == Some(libc::EAI_AGAIN)
            {
                return true;
            }
            // `io::Error::source()` can skip the wrapped error itself.
            cause = io
                .get_ref()
                .map(|inner| inner as &(dyn std::error::Error + 'static));
        } else {
            cause = source.source();
        }
    }
    false
}

fn request_failure(error: reqwest::Error) -> Failure {
    let transient = !error.is_redirect() && (error.is_timeout() || transient_io(&error));
    let detail = LookupError::Other(
        if error.is_timeout() {
            "HTTPS request timed out"
        } else {
            "HTTPS request failed"
        }
        .into(),
    );
    if transient {
        Failure::Transient(detail)
    } else {
        Failure::Permanent(detail)
    }
}

impl Http {
    pub fn new() -> Result<Self, LookupError> {
        let mode = std::env::var("DLSS5_HTTP_PROXY").unwrap_or_default();
        let ambient = if mode.trim().is_empty() || mode.trim().eq_ignore_ascii_case("direct") {
            AMBIENT
                .iter()
                .filter_map(|name| std::env::var(name).ok())
                .find(|value| {
                    !value.trim().is_empty() && !value.trim().eq_ignore_ascii_case("direct")
                })
        } else {
            None
        };
        // An invalid ambient proxy must not break a working direct connection.
        let mut routes = routes(&mode, ambient.as_deref()).into_iter();
        let first = Self::with_proxy(&routes.next().expect("primary route"))?;
        let mut clients = vec![first];
        clients.extend(routes.filter_map(|route| Self::with_proxy(&route).ok()));
        Ok(Self { clients })
    }

    fn with_proxy(mode: &str) -> Result<Client, LookupError> {
        let mut builder = Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(15))
            .user_agent("nvfku/0.1 (+https://github.com/; linux)")
            .redirect(Policy::custom(|attempt| {
                if attempt.previous().len() >= 10
                    || attempt.url().scheme() != "https"
                    || !attempt.url().username().is_empty()
                    || attempt.url().password().is_some()
                {
                    attempt.error("unsafe or excessive HTTPS redirects")
                } else {
                    attempt.follow()
                }
            }));
        if !mode.is_empty() && mode != "direct" {
            let invalid = |_| LookupError::Other("invalid DLSS5_HTTP_PROXY".into());
            let endpoint = reqwest::Url::parse(mode).map_err(invalid)?;
            if !matches!(endpoint.scheme(), "http" | "https") || endpoint.host().is_none() {
                return Err(LookupError::Other("invalid DLSS5_HTTP_PROXY".into()));
            }
            let proxy = Proxy::all(endpoint)
                .map_err(|_| LookupError::Other("invalid DLSS5_HTTP_PROXY".into()))?;
            builder = builder.proxy(proxy);
        }
        builder
            .build()
            .map_err(|_| LookupError::Other("could not initialize HTTPS client".into()))
    }

    fn get<T>(
        &self,
        url: &str,
        accept: &str,
        seconds: u64,
        attempts: usize,
        mut receive: impl FnMut(Response) -> Result<T, Failure>,
    ) -> Result<T, LookupError> {
        let endpoint = reqwest::Url::parse(url)
            .ok()
            .filter(|u| u.scheme() == "https" && u.username().is_empty() && u.password().is_none())
            .ok_or_else(|| LookupError::Other("invalid HTTPS endpoint".into()))?;
        attempt(
            self.clients.len(),
            attempts,
            |route| {
                let response = self.clients[route]
                    .get(endpoint.clone())
                    .header("Accept", accept)
                    .timeout(Duration::from_secs(seconds))
                    .send()
                    .map_err(request_failure)?;
                let status = response.status();
                if status.is_success() {
                    receive(response)
                } else if status.is_server_error() {
                    Err(Failure::Server(status.as_u16()))
                } else {
                    Err(Failure::Permanent(LookupError::Status(status.as_u16())))
                }
            },
            std::thread::sleep,
        )
    }

    pub fn github_json(&self, url: &str) -> Result<serde_json::Value, LookupError> {
        const MAX_BYTES: u64 = 16 * 1024 * 1024;
        let body = self.get(url, "application/vnd.github+json", 60, 3, |response| {
            read_bounded(response, MAX_BYTES, "GitHub API")
        })?;
        serde_json::from_slice(&body)
            .map_err(|_| LookupError::Other("invalid GitHub API JSON".into()))
    }

    pub fn artwork(&self, url: &str) -> io::Result<impl Read> {
        self.get(url, "image/jpeg", 30, 2, |response| {
            read_bounded(response, 16 * 1024 * 1024, "artwork")
        })
        .map(io::Cursor::new)
        .map_err(io::Error::other)
    }

    pub fn artifact(&self, url: &str) -> io::Result<impl Read> {
        // Each attempt spools privately from byte zero. The caller sees only a
        // complete response and still applies its own size and digest checks.
        const LIMIT: u64 = 256 * 1024 * 1024;
        self.get(url, "application/octet-stream", 300, 3, |response| {
            let expected = response.content_length();
            spool(response, LIMIT, expected)
        })
        .map_err(io::Error::other)
    }
}

fn read_bounded(reader: impl Read, limit: u64, label: &str) -> Result<Vec<u8>, Failure> {
    let mut body = Vec::new();
    reader
        .take(limit + 1)
        .read_to_end(&mut body)
        .map_err(|error| {
            let detail = LookupError::Other(format!("incomplete {label} response"));
            if transient_io(&error) {
                Failure::Transient(detail)
            } else {
                Failure::Permanent(detail)
            }
        })?;
    if body.len() as u64 > limit {
        return Err(Failure::Permanent(LookupError::Other(format!(
            "{label} response exceeds size limit"
        ))));
    }
    Ok(body)
}

fn spool(reader: impl Read, limit: u64, expected: Option<u64>) -> Result<std::fs::File, Failure> {
    use std::io::{Seek, Write};
    let disk_error = |_| {
        Failure::Permanent(LookupError::Other(
            "could not stage HTTPS artifact locally".into(),
        ))
    };
    let oversize = || {
        Failure::Permanent(LookupError::Other(
            "HTTPS artifact exceeds size limit".into(),
        ))
    };
    if expected.is_some_and(|size| size > limit) {
        return Err(oversize());
    }
    let mut file = tempfile::tempfile().map_err(disk_error)?;
    let mut reader = reader.take(limit + 1);
    let mut buffer = [0; 32 * 1024];
    loop {
        let count = match reader.read(&mut buffer) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                let detail = LookupError::Other("incomplete HTTPS artifact response".into());
                let response_failure = error
                    .get_ref()
                    .and_then(|source| source.downcast_ref::<reqwest::Error>())
                    .is_some_and(|error| {
                        error.is_timeout() || error.is_body() || error.is_decode()
                    });
                return Err(if transient_io(&error) || response_failure {
                    Failure::Transient(detail)
                } else {
                    Failure::Permanent(detail)
                });
            }
            Ok(0) => break,
            Ok(count) => count,
        };
        if reader.limit() == 0 {
            return Err(oversize());
        }
        file.write_all(&buffer[..count]).map_err(disk_error)?;
    }
    if expected.is_some_and(|size| size != limit + 1 - reader.limit()) {
        return Err(Failure::Transient(LookupError::Other(
            "incomplete HTTPS artifact response".into(),
        )));
    }
    file.rewind().map_err(disk_error)?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restarts_artifact_at_byte_zero_after_partial_read() {
        let mut calls = 0;
        let mut file = attempt(
            1,
            3,
            |_| {
                calls += 1;
                if calls == 1 {
                    let broken = io::repeat(0).take(2).chain(ReadError);
                    spool(broken, 8, Some(4))
                } else {
                    spool(&b"good"[..], 8, Some(4))
                }
            },
            |_| {},
        )
        .unwrap();
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"good");
        assert_eq!(calls, 2);
    }

    struct ReadError;
    impl Read for ReadError {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::from(io::ErrorKind::ConnectionReset))
        }
    }

    #[test]
    fn rejects_truncation_and_oversize_even_with_clean_eof() {
        assert!(matches!(
            spool(&b"abc"[..], 4, Some(4)),
            Err(Failure::Transient(_))
        ));
        assert!(matches!(
            spool(&b"abcde"[..], 4, None),
            Err(Failure::Permanent(_))
        ));
        assert!(matches!(
            spool(ReadError, 4, Some(5)),
            Err(Failure::Permanent(_))
        ));
        assert!(spool(&b"abcd"[..], 4, Some(4)).is_ok());
    }

    #[test]
    fn selects_explicit_then_direct_or_direct_then_ambient() {
        assert_eq!(routes("", None), [""]);
        assert_eq!(
            routes(" direct ", Some(" http://ambient:8080 ")),
            ["", "http://ambient:8080"]
        );
        assert_eq!(
            routes("http://explicit:8080", Some("http://ambient:8080")),
            ["http://explicit:8080", ""]
        );
    }

    #[test]
    fn only_transient_failures_switch_routes_after_three_attempts() {
        let mut calls = Vec::new();
        let mut delays = Vec::new();
        let result = attempt(
            2,
            3,
            |route| {
                calls.push(route);
                if route == 0 {
                    Err(Failure::Transient(LookupError::Other("network".into())))
                } else {
                    Ok("success")
                }
            },
            |delay| delays.push(delay.as_secs()),
        );
        assert_eq!(result.unwrap(), "success");
        assert_eq!(calls, [0, 0, 0, 1]);
        assert_eq!(delays, [1, 2]);

        for (code, times) in [(404, 1), (429, 1), (503, 3)] {
            let mut calls = 0;
            let result = attempt::<()>(
                2,
                3,
                |route| {
                    assert_eq!(route, 0);
                    calls += 1;
                    if code >= 500 {
                        Err(Failure::Server(code))
                    } else {
                        Err(Failure::Permanent(LookupError::Status(code)))
                    }
                },
                |_| {},
            );
            assert!(matches!(result, Err(LookupError::Status(status)) if status == code));
            assert_eq!(calls, times);
        }
    }

    #[test]
    fn retries_truncated_buffered_bodies_but_not_oversized_ones() {
        struct Truncated;
        impl Read for Truncated {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other(io::Error::from(
                    io::ErrorKind::UnexpectedEof,
                )))
            }
        }
        let mut sends = 0;
        let body = attempt(
            1,
            2,
            |_| {
                sends += 1;
                if sends == 1 {
                    read_bounded(Truncated, 3, "fixture")
                } else {
                    read_bounded(&b"abc"[..], 3, "fixture")
                }
            },
            |_| {},
        )
        .unwrap();
        assert_eq!(body, b"abc");
        assert_eq!(sends, 2);
        let result = attempt(
            2,
            3,
            |route| {
                assert_eq!(route, 0);
                read_bounded(&b"abcd"[..], 3, "fixture")
            },
            |_| panic!("size refusal must not retry"),
        );
        assert_eq!(
            result.unwrap_err().to_string(),
            "fixture response exceeds size limit"
        );
    }

    #[test]
    fn rejects_non_https_endpoints_and_redacts_credentials() {
        let client = Http {
            clients: vec![Http::with_proxy("direct").unwrap()],
        };
        for url in [
            "http://127.0.0.1:1",
            "file:///etc/passwd",
            "https://user:secret@example.test/",
        ] {
            assert_eq!(
                client.github_json(url).unwrap_err().to_string(),
                "invalid HTTPS endpoint"
            );
        }
        let result = Http::with_proxy("invalid://user:secret@example.test/");
        assert!(matches!(result, Err(error) if !error.to_string().contains("secret")));
    }
}
