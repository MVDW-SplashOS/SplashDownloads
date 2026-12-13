//! A small NNTP client (RFC 3977, RFC 4643): log in and fetch articles'
//! bodies by message id. Over TLS (usually port 563) unless the server is
//! set up without it.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// The news server, as set in Settings (Downloads' app settings).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Server {
    pub host: String,
    pub port: u16,
    pub tls: bool,
    pub user: String,
    pub password: String,
    /// at most this many at once (servers limit them per account)
    pub connections: usize,
}

impl Server {
    /// The server in the app settings' values file; None when no server is
    /// set.
    pub fn load(values: &Path) -> Option<Server> {
        let text = std::fs::read_to_string(values).ok()?;
        let v: serde_json::Value = serde_json::from_str(&text).ok()?;
        let s = |k: &str| {
            v.get(k)
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim()
                .to_string()
        };
        let n = |k: &str| v.get(k).and_then(|x| x.as_f64());
        let host = s("usenet-server");
        if host.is_empty() {
            return None;
        }
        let tls = v
            .get("usenet-tls")
            .and_then(|x| x.as_bool())
            .unwrap_or(true);
        Some(Server {
            host,
            port: n("usenet-port").map_or(if tls { 563 } else { 119 }, |p| {
                p.clamp(1.0, 65535.0) as u16
            }),
            tls,
            user: s("usenet-user"),
            password: v
                .get("usenet-password")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            connections: n("usenet-connections").map_or(8, |c| c.clamp(1.0, 50.0) as usize),
        })
    }
}

/// Why an article did not come.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// 430: the server does not have it (expired, or taken down)
    Missing,
    /// the account: wrong name or password, or no access
    Login(String),
    /// the connection broke, or the server said something unexpected: try
    /// again on a new connection
    Connection(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Missing => write!(f, "the server does not have the article"),
            Error::Login(e) | Error::Connection(e) => f.write_str(e),
        }
    }
}

enum Stream {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(s) => s.read(buf),
            Stream::Tls(s) => s.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(s) => s.write(buf),
            Stream::Tls(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Stream::Plain(s) => s.flush(),
            Stream::Tls(s) => s.flush(),
        }
    }
}

fn tls_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: std::sync::OnceLock<Arc<rustls::ClientConfig>> = std::sync::OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let roots = rustls::RootCertStore {
                roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
            };
            let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
            let c = rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .expect("TLS 1.2 and 1.3")
                .with_root_certificates(roots)
                .with_no_client_auth();
            Arc::new(c)
        })
        .clone()
}

/// One connection, logged in.
pub struct Connection {
    io: BufReader<Stream>,
}

const TIMEOUT: Duration = Duration::from_secs(60);

impl Connection {
    pub fn open(server: &Server) -> Result<Connection, Error> {
        let conn =
            |e: std::io::Error| Error::Connection(format!("Cannot reach {}: {e}", server.host));
        let addr = (server.host.as_str(), server.port)
            .to_socket_addrs()
            .map_err(conn)?
            .next()
            .ok_or_else(|| Error::Connection(format!("Cannot find the server {}", server.host)))?;
        let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(20)).map_err(conn)?;
        tcp.set_read_timeout(Some(TIMEOUT)).map_err(conn)?;
        tcp.set_write_timeout(Some(TIMEOUT)).map_err(conn)?;
        let stream = if server.tls {
            let name = rustls::pki_types::ServerName::try_from(server.host.clone())
                .map_err(|e| Error::Connection(format!("{}: {e}", server.host)))?;
            let c = rustls::ClientConnection::new(tls_config(), name)
                .map_err(|e| Error::Connection(e.to_string()))?;
            Stream::Tls(Box::new(rustls::StreamOwned::new(c, tcp)))
        } else {
            Stream::Plain(tcp)
        };
        let mut c = Connection {
            io: BufReader::with_capacity(256 << 10, stream),
        };
        let (code, text) = c.status()?;
        match code {
            200 | 201 => {}
            400 | 502 => {
                return Err(Error::Login(format!(
                    "The news server refuses the connection: {text}"
                )))
            }
            _ => {
                return Err(Error::Connection(format!(
                    "The news server says: {code} {text}"
                )))
            }
        }
        if !server.user.is_empty() {
            let (code, text) = c.command(&format!("AUTHINFO USER {}", server.user))?;
            let (code, text) = match code {
                281 => (code, text),
                381 => c.command(&format!("AUTHINFO PASS {}", server.password))?,
                _ => (code, text),
            };
            if code != 281 {
                return Err(Error::Login(format!(
                    "The news server does not accept the user name and password: {text}"
                )));
            }
        }
        Ok(c)
    }

    fn line(&mut self) -> Result<Vec<u8>, Error> {
        let mut l = Vec::new();
        let n = self
            .io
            .read_until(b'\n', &mut l)
            .map_err(|e| Error::Connection(format!("The connection broke: {e}")))?;
        if n == 0 {
            return Err(Error::Connection(
                "The news server closed the connection".into(),
            ));
        }
        while matches!(l.last(), Some(b'\n' | b'\r')) {
            l.pop();
        }
        Ok(l)
    }

    fn status(&mut self) -> Result<(u16, String), Error> {
        let l = String::from_utf8_lossy(&self.line()?).into_owned();
        let code = l
            .get(..3)
            .and_then(|c| c.parse().ok())
            .ok_or_else(|| Error::Connection(format!("Not a news server: {l}")))?;
        Ok((code, l.get(4..).unwrap_or("").to_string()))
    }

    fn command(&mut self, cmd: &str) -> Result<(u16, String), Error> {
        let s = self.io.get_mut();
        s.write_all(format!("{cmd}\r\n").as_bytes())
            .and_then(|_| s.flush())
            .map_err(|e| Error::Connection(format!("The connection broke: {e}")))?;
        self.status()
    }

    /// An article's body, a line at a time (dots unstuffed).
    pub fn body(&mut self, message_id: &str) -> Result<Vec<Vec<u8>>, Error> {
        let (code, text) = self.command(&format!("BODY <{message_id}>"))?;
        match code {
            222 => {}
            430 | 423 => return Err(Error::Missing),
            480 | 481 | 482 | 502 => {
                return Err(Error::Login(format!("The news server: {code} {text}")))
            }
            _ => return Err(Error::Connection(format!("The news server: {code} {text}"))),
        }
        let mut lines = Vec::new();
        loop {
            let mut l = self.line()?;
            if l == b"." {
                return Ok(lines);
            }
            if l.starts_with(b"..") {
                l.remove(0);
            }
            lines.push(l);
        }
    }

    pub fn quit(mut self) {
        let _ = self.io.get_mut().write_all(b"QUIT\r\n");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings() {
        let dir = std::env::temp_dir().join(format!("nntp-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("v.json");
        assert_eq!(Server::load(&p), None);
        std::fs::write(&p, r#"{"usenet-server": " news.example.com ", "usenet-user": "me", "usenet-password": " pw", "usenet-connections": 20}"#).unwrap();
        let s = Server::load(&p).unwrap();
        assert_eq!(
            (s.host.as_str(), s.port, s.tls, s.user.as_str()),
            ("news.example.com", 563, true, "me")
        );
        assert_eq!((s.password.as_str(), s.connections), (" pw", 20));
        std::fs::write(&p, r#"{"usenet-server": "n", "usenet-tls": false}"#).unwrap();
        assert_eq!(Server::load(&p).unwrap().port, 119);
        std::fs::write(&p, r#"{"usenet-server": ""}"#).unwrap();
        assert_eq!(Server::load(&p), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn declared_in_settings() {
        let d: serde_json::Value =
            serde_json::from_str(include_str!("../data/settings/com.splashos.Downloads.json"))
                .unwrap();
        let keys: Vec<&str> = d["groups"][0]["settings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["key"].as_str().unwrap())
            .collect();
        for k in [
            "usenet-server",
            "usenet-port",
            "usenet-tls",
            "usenet-user",
            "usenet-password",
            "usenet-connections",
        ] {
            assert!(keys.contains(&k), "{k}");
        }
    }

    #[test]
    fn talking() {
        let data = b"hello\n.dotted line\n".repeat(50);
        let (addr, _) = crate::testsupport::news_server(
            vec![(
                "a@x".into(),
                crate::yenc::encode("hi.txt", data.len() as u64, None, &data),
            )],
            Some(("me", "pw")),
        );
        let (host, port) = addr.rsplit_once(':').unwrap();
        let mut server = Server {
            host: host.into(),
            port: port.parse().unwrap(),
            tls: false,
            user: "me".into(),
            password: "pw".into(),
            connections: 1,
        };
        let mut c = Connection::open(&server).unwrap();
        let part = crate::yenc::decode(&c.body("a@x").unwrap()).unwrap();
        assert_eq!(part.data, data);
        assert_eq!(c.body("gone@x").unwrap_err(), Error::Missing);
        c.quit();
        server.password = "wrong".into();
        assert!(matches!(Connection::open(&server), Err(Error::Login(_))));
    }
}
