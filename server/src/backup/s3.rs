//! The few requests of the S3 protocol that a repository needs: signed with
//! version 4, one connection each, with deadlines and bounded repeats. The
//! operator names the one bucket. No key, header or answer text of the
//! store ever reaches a message.
use super::super::{ApiError, Failure};
use axum::http::StatusCode;
use ring::{
    digest::{SHA256, digest},
    hmac,
};
use rustls_pki_types::ServerName;
use serde::Deserialize;
use std::{
    fs,
    io::{self, BufRead, BufReader, ErrorKind, Read, Write},
    net::{TcpStream, ToSocketAddrs},
    path::Path,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio_rustls::rustls::{ClientConfig, ClientConnection, StreamOwned};

type Result<T> = std::result::Result<T, ApiError>;

const CONNECT: Duration = Duration::from_secs(10);
/// Without any progress for this long a connection counts as lost.
const IDLE: Duration = Duration::from_secs(30);
/// One change, from the first to the last byte.
pub(super) const DEADLINE: Duration = Duration::from_secs(300);
/// The same for a request that only reads, and for all its repeats.
const READING: Duration = Duration::from_secs(120);
const TRIES: u32 = 6;
const HEAD: u64 = 64 * 1024;

pub(super) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(super) fn failed(reason: String) -> ApiError {
    ApiError(
        StatusCode::INTERNAL_SERVER_ERROR,
        "repository_exception",
        reason,
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    endpoint: String,
    region: String,
    bucket: String,
    prefix: Option<String>,
    ca: Option<String>,
    access_key_id: Option<String>,
    secret_access_key: Option<String>,
    session_token: Option<String>,
}

/// Where the operator allows repositories, and the keys for it. Has no
/// Debug on purpose.
pub(super) struct Client {
    host: String,
    port: u16,
    tls: Option<Arc<ClientConfig>>,
    region: String,
    pub bucket: String,
    /// Empty, or ending in a slash.
    pub prefix: String,
    key_id: String,
    secret: String,
    token: Option<String>,
}

#[cfg(unix)]
fn private(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    path.symlink_metadata()
        .is_ok_and(|meta| meta.is_file() && meta.mode() & 0o7777 == 0o600 && meta.len() <= 65536)
}

#[cfg(not(unix))]
fn private(_: &Path) -> bool {
    false
}

/// Parts of an object name that need no encoding anywhere.
fn plain_path(text: &str) -> bool {
    text.len() <= 256
        && text.split('/').all(|part| {
            !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        })
}

fn is_loopback(host: &str) -> bool {
    host == "localhost"
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback())
}

impl Client {
    /// Read the private file. Keys that it leaves out come from `env`.
    pub fn load(
        path: &Path,
        env: impl Fn(&str) -> Option<String>,
    ) -> std::result::Result<Self, Failure> {
        if !private(path) {
            return Err("the S3 file must be a regular file with mode 0600".into());
        }
        // The reason of the parser could quote a key.
        let file: File = serde_json::from_slice(&fs::read(path)?)
            .map_err(|_| "the S3 file is not a JSON object with the documented fields")?;
        let (secure, address) = match file.endpoint.split_once("://") {
            Some(("https", address)) => (true, address),
            Some(("http", address)) => (false, address),
            _ => return Err("the S3 endpoint must start with https://".into()),
        };
        let (host, port) = match address.split_once(':') {
            Some((host, port)) => (host, port.parse().map_err(|_| "invalid S3 endpoint")?),
            None => (address, if secure { 443 } else { 80 }),
        };
        let known = |text: &str, more: &[u8]| {
            (1..=253).contains(&text.len())
                && text
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || more.contains(&b))
        };
        if port == 0 || !known(host, b".-") {
            return Err("the S3 endpoint must be a host with an optional port".into());
        }
        if !secure && !is_loopback(host) {
            return Err("an S3 endpoint outside this machine needs https".into());
        }
        if !known(&file.region, b"-") || !known(&file.bucket, b".-") || !plain_path(&file.bucket) {
            return Err("invalid S3 region or bucket".into());
        }
        let prefix = match file.prefix {
            None => String::new(),
            Some(prefix) if plain_path(&prefix) => prefix + "/",
            Some(_) => return Err("invalid S3 prefix".into()),
        };
        let tls = match (secure, file.ca) {
            (true, Some(ca)) => {
                let ca = path.parent().unwrap_or(Path::new("")).join(ca);
                let config = crate::tls::client(&ca).map_err(|error| error.to_string())?;
                ServerName::try_from(host.to_owned()).map_err(|_| "invalid S3 endpoint")?;
                Some(config)
            }
            (false, None) => None,
            (true, None) => return Err("an https S3 endpoint needs ca, a PEM file".into()),
            (false, Some(_)) => return Err("ca belongs to an https S3 endpoint".into()),
        };
        let (key_id, secret, token) = match (file.access_key_id, file.secret_access_key) {
            (Some(id), Some(secret)) => (id, secret, file.session_token),
            (None, None) if file.session_token.is_none() => {
                match (env("AWS_ACCESS_KEY_ID"), env("AWS_SECRET_ACCESS_KEY")) {
                    (Some(id), Some(secret)) => (id, secret, env("AWS_SESSION_TOKEN")),
                    _ => return Err("no S3 keys in the file or the environment".into()),
                }
            }
            _ => return Err("the S3 file must hold both keys or none".into()),
        };
        let sound = |text: &str| {
            (1..=8192).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_graphic())
        };
        if !sound(&key_id) || !sound(&secret) || !token.as_deref().is_none_or(sound) {
            return Err("an S3 key is empty or holds other than plain characters".into());
        }
        Ok(Self {
            host: host.to_owned(),
            port,
            tls,
            region: file.region,
            bucket: file.bucket,
            prefix,
            key_id,
            secret,
            token,
        })
    }

    /// The headers of a signed request, in lower case and sorted.
    fn sign(&self, call: &Call, path: &str, query: &str, stamp: &str) -> Vec<(String, String)> {
        let sum = hex(digest(&SHA256, call.body).as_ref());
        let default = if self.tls.is_some() { 443 } else { 80 };
        let host = if self.port == default {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        };
        let mut headers = vec![
            ("host".to_owned(), host),
            ("x-amz-content-sha256".to_owned(), sum.clone()),
            ("x-amz-date".to_owned(), stamp.to_owned()),
        ];
        if let Some(token) = &self.token {
            headers.push(("x-amz-security-token".to_owned(), token.clone()));
        }
        let own = call.headers.iter();
        headers.extend(own.map(|(name, value)| ((*name).to_owned(), value.clone())));
        headers.sort_unstable();
        let names: Vec<&str> = headers.iter().map(|(name, _)| name.as_str()).collect();
        let names = names.join(";");
        let lines: String = headers
            .iter()
            .map(|(name, value)| format!("{name}:{value}\n"))
            .collect();
        let request = format!("{}\n{path}\n{query}\n{lines}\n{names}\n{sum}", call.method);
        let day = &stamp[..8];
        let scope = format!("{day}/{}/s3/aws4_request", self.region);
        let text = format!(
            "AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}",
            hex(digest(&SHA256, request.as_bytes()).as_ref())
        );
        let mac = |key: &[u8], text: &str| {
            hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), text.as_bytes())
        };
        let mut key = mac(format!("AWS4{}", self.secret).as_bytes(), day);
        for part in [self.region.as_str(), "s3", "aws4_request"] {
            key = mac(key.as_ref(), part);
        }
        let signature = hex(mac(key.as_ref(), &text).as_ref());
        headers.push((
            "authorization".to_owned(),
            format!(
                "AWS4-HMAC-SHA256 Credential={}/{scope},SignedHeaders={names},Signature={signature}",
                self.key_id
            ),
        ));
        headers
    }

    /// One attempt. Never follows a redirect.
    fn once(&self, call: &Call, watch: &dyn Watch) -> std::result::Result<Reply, Fault> {
        let mut path = format!("/{}", self.bucket);
        if !call.key.is_empty() {
            path = format!("{path}/{}", call.key);
        }
        let mut query: Vec<String> = call
            .query
            .iter()
            .map(|(name, value)| format!("{}={}", encode(name), encode(value)))
            .collect();
        query.sort_unstable();
        let query = query.join("&");
        let mut head = format!("{} {path}", call.method);
        if !query.is_empty() {
            head = format!("{head}?{query}");
        }
        head += " HTTP/1.1\r\n";
        for (name, value) in self.sign(call, &path, &query, &stamp()) {
            head += &format!("{name}: {value}\r\n");
        }
        head += &format!(
            "content-length: {}\r\nconnection: close\r\n\r\n",
            call.body.len()
        );
        let time = if call.reads() { READING } else { DEADLINE };
        let mut stream = self.connect(time)?;
        // The machine can have slept since the last proof.
        if !watch.fresh() {
            return Err(Fault::Unsent("this server was held up"));
        }
        // A refusal can arrive before the whole body went out.
        let sent = stream
            .write_all(head.as_bytes())
            .and_then(|()| stream.write_all(call.body))
            .and_then(|()| stream.flush());
        let reply = receive(BufReader::new(stream), call);
        match (sent, reply) {
            (Err(_), Err(_)) => Err(Fault::Lost("the connection was lost")),
            (_, reply) => reply,
        }
    }

    fn connect(&self, time: Duration) -> std::result::Result<Box<dyn Stream>, Fault> {
        let end = Instant::now() + time;
        let addresses = (self.host.as_str(), self.port)
            .to_socket_addrs()
            .map_err(|_| Fault::Unsent("its address is unknown"))?;
        let tcp = addresses
            .filter(|address| self.tls.is_some() || address.ip().is_loopback())
            .find_map(|address| TcpStream::connect_timeout(&address, CONNECT).ok())
            .ok_or(Fault::Unsent("no connection"))?;
        let _ = tcp.set_nodelay(true);
        let mut tcp = Timed { tcp, end };
        let Some(config) = &self.tls else {
            return Ok(Box::new(tcp));
        };
        let name = ServerName::try_from(self.host.clone())
            .map_err(|_| Fault::Final("its name is invalid"))?;
        let mut session = ClientConnection::new(config.clone(), name)
            .map_err(|_| Fault::Final("TLS is not available"))?;
        while session.is_handshaking() {
            session
                .complete_io(&mut tcp)
                .map_err(|error| match error.kind() {
                    ErrorKind::InvalidData => Fault::Final("its certificate is not trusted"),
                    _ => Fault::Unsent("the TLS handshake failed"),
                })?;
        }
        Ok(Box::new(StreamOwned::new(session, tcp)))
    }

    /// Repeat what can succeed later. Any other answer is the caller's to
    /// judge.
    pub fn send(&self, call: &Call, watch: &dyn Watch) -> Result<Reply> {
        let start = Instant::now();
        let mut turn = 0;
        loop {
            watch.before()?;
            let outcome = self.once(call, watch);
            let known = match &outcome {
                Ok(reply) => !matches!(reply.status, 500 | 502 | 504),
                Err(fault) => matches!(fault, Fault::Unsent(_)),
            };
            if !known {
                watch.unknown(call);
            }
            let reason = match outcome {
                Ok(reply) if !reply.passing(call) => return Ok(reply),
                Ok(reply) => reply.reason(),
                Err(Fault::Lost(reason) | Fault::Unsent(reason)) => {
                    format!("the S3 store cannot be used, {reason}")
                }
                Err(Fault::Final(reason)) => {
                    return Err(failed(format!("the S3 store cannot be used, {reason}")));
                }
            };
            turn += 1;
            if turn == TRIES || (call.reads() && start.elapsed() > READING) {
                return Err(failed(format!("{reason}, after {turn} attempts")));
            }
            pause(turn);
        }
    }
}

/// 0.1 to 3.2 seconds, and up to half of that again.
fn pause(turn: u32) {
    let base = 100u64 << turn.min(5);
    let mut byte = [0];
    let _ = getrandom::fill(&mut byte);
    std::thread::sleep(Duration::from_millis(
        base + base * u64::from(byte[0]) / 512,
    ));
}

fn stamp() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let text = super::date(now.as_secs() * 1000);
    let digits: String = text[..19]
        .chars()
        .filter(|c| !matches!(c, '-' | ':'))
        .collect();
    digits + "Z"
}

/// Seconds since 1970 of a date in an HTTP header.
fn instant(text: &str) -> Option<u64> {
    let parts: Vec<&str> = text.split_once(", ")?.1.split(' ').collect();
    let [day, month, year, time, "GMT"] = parts[..] else {
        return None;
    };
    let names = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month = names.iter().position(|name| *name == month)? as u64 + 1;
    let (day, year): (u64, u64) = (day.parse().ok()?, year.parse().ok()?);
    if !(1..=31).contains(&day) || !(1970..=9999).contains(&year) {
        return None;
    }
    let clock: Vec<u64> = time
        .split(':')
        .map(|part| part.parse().ok().filter(|n| *n <= 60))
        .collect::<Option<_>>()?;
    let [hours, minutes, seconds] = clock[..] else {
        return None;
    };
    // Years that start in March put the leap day last.
    let (year, month) = if month > 2 {
        (year, month - 3)
    } else {
        (year - 1, month + 9)
    };
    let days = 365 * year + year / 4 - year / 100 + year / 400 + (153 * month + 2) / 5 + day;
    Some((days - 719_469) * 86_400 + hours * 3600 + minutes * 60 + seconds)
}

/// Who may send a request, and what became of it.
pub(super) trait Watch {
    /// Runs before every attempt.
    fn before(&self) -> Result<()> {
        Ok(())
    }
    /// Asked right before the first byte goes out.
    fn fresh(&self) -> bool {
        true
    }
    /// The store can still carry the request out later.
    fn unknown(&self, _: &Call) {}
}

/// For requests that need no proof.
pub(super) struct Free;
impl Watch for Free {}

impl Call<'_> {
    fn reads(&self) -> bool {
        matches!(self.method, "GET" | "HEAD")
    }
}

pub(super) struct Call<'a> {
    pub method: &'static str,
    /// Below the bucket. Empty for the bucket itself.
    pub key: &'a str,
    pub query: &'a [(&'a str, &'a str)],
    pub headers: &'a [(&'static str, String)],
    pub body: &'a [u8],
    /// The longest answer that makes sense.
    pub limit: usize,
}

enum Fault {
    /// The request never left.
    Unsent(&'static str),
    /// Nobody knows whether the store carried out the request.
    Lost(&'static str),
    Final(&'static str),
}

pub(super) struct Reply {
    pub status: u16,
    headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn header(&self, name: &str) -> Option<&str> {
        let mut found = self.headers.iter().filter(|(key, _)| key == name);
        found.next().map(|(_, value)| value.as_str())
    }

    /// How long ago the object changed, by the clock of the store alone.
    pub fn age(&self) -> Option<Duration> {
        let at = |name| self.header(name).and_then(instant);
        Some(Duration::from_secs(
            at("date")?.saturating_sub(at("last-modified")?),
        ))
    }

    pub fn text(&self) -> &str {
        std::str::from_utf8(&self.body).unwrap_or_default()
    }

    /// The error code, and nothing else of what the store wrote.
    pub fn code(&self) -> &str {
        elements(self.text(), "Code")
            .next()
            .filter(|code| code.len() <= 64 && code.bytes().all(|b| b.is_ascii_alphanumeric()))
            .unwrap_or_default()
    }

    pub fn reason(&self) -> String {
        let hint = match (self.status, self.code()) {
            (_, "RequestTimeTooSkewed") => ", the clocks differ too much",
            (301 | 307 | 308, _) => ", check the endpoint and region",
            (401 | 403, _) => ", check the keys and their permissions",
            _ => "",
        };
        let text = format!("the S3 store answered {} {}", self.status, self.code());
        format!("{}{hint}", text.trim_end())
    }

    /// Whether the same request can succeed later.
    fn passing(&self, call: &Call) -> bool {
        match self.status {
            408 | 429 | 500 | 502 | 503 | 504 => true,
            400 => self.code() == "RequestTimeout",
            409 => matches!(
                self.code(),
                "ConditionalRequestConflict" | "OperationAborted"
            ),
            // An upload can fail after the status line went out.
            200 => call.method == "POST" && self.text().contains("<Error>"),
            _ => false,
        }
    }
}

trait Stream: Read + Write {}
impl<T: Read + Write> Stream for T {}

struct Timed {
    tcp: TcpStream,
    end: Instant,
}

impl Timed {
    fn left(&self) -> io::Result<Option<Duration>> {
        match self.end.checked_duration_since(Instant::now()) {
            Some(left) if !left.is_zero() => Ok(Some(left.min(IDLE))),
            _ => Err(ErrorKind::TimedOut.into()),
        }
    }
}

impl Read for Timed {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.tcp.set_read_timeout(self.left()?)?;
        self.tcp.read(buffer)
    }
}

impl Write for Timed {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.tcp.set_write_timeout(self.left()?)?;
        self.tcp.write(buffer)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.tcp.flush()
    }
}

const CUT: Fault = Fault::Lost("its answer is incomplete");
const ODD: Fault = Fault::Final("its answer is not valid HTTP");
const LONG: Fault = Fault::Final("its answer is longer than expected");

fn line(stream: &mut impl BufRead, budget: &mut u64) -> std::result::Result<String, Fault> {
    let mut line = Vec::new();
    let read = stream
        .take(*budget)
        .read_until(b'\n', &mut line)
        .map_err(|_| CUT)?;
    *budget -= read as u64;
    if line.pop() != Some(b'\n') {
        return Err(if *budget == 0 { LONG } else { CUT });
    }
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    String::from_utf8(line).map_err(|_| ODD)
}

/// One complete answer. A cut one is never taken for a short one.
fn receive(mut stream: impl BufRead, call: &Call) -> std::result::Result<Reply, Fault> {
    let mut budget = HEAD;
    let first = line(&mut stream, &mut budget)?;
    let status = first
        .strip_prefix("HTTP/1.1 ")
        .or_else(|| first.strip_prefix("HTTP/1.0 "))
        .and_then(|rest| rest.get(..3))
        .and_then(|code| code.parse().ok())
        .filter(|code| (200..600).contains(code))
        .ok_or(ODD)?;
    let mut headers: Vec<(String, String)> = Vec::new();
    loop {
        let text = line(&mut stream, &mut budget)?;
        if text.is_empty() {
            break;
        }
        let (name, value) = text.split_once(':').ok_or(ODD)?;
        headers.push((name.to_ascii_lowercase(), value.trim().to_owned()));
    }
    let mut reply = Reply {
        status,
        headers,
        body: Vec::new(),
    };
    let once = |name: &str| reply.headers.iter().filter(|(key, _)| key == name).count() <= 1;
    if !once("content-length") || !once("transfer-encoding") {
        return Err(ODD);
    }
    if call.method == "HEAD" || status == 204 || status == 304 {
        return Ok(reply);
    }
    // Errors are short, whatever was asked for.
    let limit = if status < 300 { call.limit } else { 65536 };
    let mut body = Vec::new();
    let mut take = |stream: &mut dyn BufRead, size: usize| {
        if size > limit - body.len() {
            return Err(LONG);
        }
        let read = stream
            .take(size as u64)
            .read_to_end(&mut body)
            .map_err(|_| CUT)?;
        if read == size { Ok(()) } else { Err(CUT) }
    };
    match (
        reply.header("transfer-encoding"),
        reply.header("content-length"),
    ) {
        (Some(kind), None) if kind.eq_ignore_ascii_case("chunked") => loop {
            let mut budget = 1024;
            let text = line(&mut stream, &mut budget)?;
            let size = text.split(';').next().unwrap_or_default().trim();
            if size.is_empty() || size.len() > 8 || !size.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(ODD);
            }
            let size = usize::from_str_radix(size, 16).map_err(|_| ODD)?;
            if size == 0 {
                break;
            }
            take(&mut stream, size)?;
            if !line(&mut stream, &mut budget)?.is_empty() {
                return Err(ODD);
            }
        },
        (None, Some(size)) => take(&mut stream, size.parse().map_err(|_| ODD)?)?,
        // Without a length nothing tells a complete answer from a cut one.
        _ => return Err(ODD),
    }
    reply.body = body;
    Ok(reply)
}

/// For names and values of a query.
fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// The text of every element with this name. The answers of a store use no
/// attributes on the elements that are read here.
pub(super) fn elements<'a>(text: &'a str, name: &str) -> impl Iterator<Item = &'a str> + use<'a> {
    let (open, close) = (format!("<{name}>"), format!("</{name}>"));
    let mut rest = text;
    std::iter::from_fn(move || {
        let start = rest.find(&open)? + open.len();
        let end = start + rest[start..].find(&close)?;
        let found = &rest[start..end];
        rest = &rest[end + close.len()..];
        Some(found)
    })
}

/// Text of an element. None when it holds what is not text.
pub(super) fn unescape(text: &str) -> Option<String> {
    let mut parts = text.split('&');
    let mut out = parts.next()?.to_owned();
    for part in parts {
        let (name, rest) = part.split_once(';')?;
        out.push(match name {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => {
                let number = name.strip_prefix('#')?;
                let number = match number.strip_prefix('x') {
                    Some(digits) => u32::from_str_radix(digits, 16),
                    None => number.parse(),
                };
                char::from_u32(number.ok()?)?
            }
        });
        out += rest;
    }
    Some(out)
}

pub(super) fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client(host: &str, token: Option<&str>) -> Client {
        Client {
            host: host.into(),
            port: 80,
            tls: None,
            region: "us-east-1".into(),
            bucket: "b".into(),
            prefix: String::new(),
            // The example of the public documentation, not a real key.
            key_id: "AKIAIOSFODNN7EXAMPLE".into(),
            secret: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
            token: token.map(str::to_owned),
        }
    }

    fn call<'a>(headers: &'a [(&'static str, String)]) -> Call<'a> {
        Call {
            method: "GET",
            key: "",
            query: &[],
            headers,
            body: b"",
            limit: 100,
        }
    }

    /// Signatures that the S3 documentation publishes for these requests.
    #[test]
    fn signatures_match_the_published_examples() {
        let client = client("examplebucket.s3.amazonaws.com", None);
        let range = [("range", "bytes=0-9".to_owned())];
        for (path, query, headers, expected) in [
            (
                "/test.txt",
                "",
                &range[..],
                "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41",
            ),
            (
                "/",
                "lifecycle=",
                &[],
                "fea454ca298b7da1c68078a5d1bdbfbbe0d65c699e0f91ac7a200a0136783543",
            ),
            (
                "/",
                "max-keys=2&prefix=J",
                &[],
                "34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7",
            ),
        ] {
            let signed = client.sign(&call(headers), path, query, "20130524T000000Z");
            let (name, value) = signed.last().unwrap();
            assert_eq!(name, "authorization");
            assert!(value.ends_with(&format!("Signature={expected}")), "{value}");
        }
    }

    #[test]
    fn a_session_token_is_signed_too() {
        let signed = client("h", Some("t")).sign(&call(&[]), "/", "", "20130524T000000Z");
        let auth = &signed.last().unwrap().1;
        assert!(auth.contains("x-amz-date;x-amz-security-token,"), "{auth}");
    }

    #[test]
    fn dates_of_headers_are_read() {
        for (text, expected) in [
            ("Thu, 01 Jan 1970 00:00:00 GMT", Some(0)),
            ("Tue, 29 Feb 2000 00:00:00 GMT", Some(951_782_400)),
            ("Fri, 01 Mar 2024 00:00:00 GMT", Some(1_709_251_200)),
            ("Thu, 31 Dec 2099 23:59:59 GMT", Some(4_102_444_799)),
            ("Fri, 01 Mar 2024 00:00:00 CET", None),
            ("Fri, 01 Mai 2024 00:00:00 GMT", None),
            ("2024-03-01", None),
        ] {
            assert_eq!(instant(text), expected, "{text}");
        }
    }

    #[test]
    fn only_complete_answers_count() {
        let read = |text: &str| match receive(text.as_bytes(), &call(&[])) {
            Ok(reply) => Ok(reply.text().to_owned()),
            Err(Fault::Lost(_) | Fault::Unsent(_)) => Err("again"),
            Err(Fault::Final(_)) => Err("never"),
        };
        for (rest, expected) in [
            ("Content-Length: 3\r\n\r\nabc", Ok("abc")),
            ("Content-Length: 4\r\n\r\nabc", Err("again")),
            ("Content-Length: 3\r\n", Err("again")),
            ("Content-Length: 101\r\n\r\nabc", Err("never")),
            (
                "Content-Length: 3\r\ncontent-length: 3\r\n\r\nabc",
                Err("never"),
            ),
            ("Content-Length: 0\r\n\r\n", Ok("")),
            ("\r\nabc", Err("never")),
            (
                "Transfer-Encoding: chunked\r\n\r\n2\r\nab\r\n1;x=y\r\nc\r\n0\r\n\r\n",
                Ok("abc"),
            ),
            (
                "Transfer-Encoding: chunked\r\n\r\n2\r\nab\r\n",
                Err("again"),
            ),
            (
                "Transfer-Encoding: chunked\r\n\r\n+2\r\nab\r\n0\r\n\r\n",
                Err("never"),
            ),
            ("Transfer-Encoding: chunked\r\n\r\nffff\r\nab", Err("never")),
        ] {
            let text = format!("HTTP/1.1 200 OK\r\n{rest}");
            assert_eq!(read(&text), expected.map(str::to_owned), "{rest}");
        }
        assert_eq!(read(""), Err("again"));
        assert_eq!(read("HTTP/2 200\r\n\r\n"), Err("never"));
    }

    #[test]
    fn answers_are_judged_by_status_and_code() {
        let reply = |status, body: &str| Reply {
            status,
            headers: Vec::new(),
            body: body.into(),
        };
        let post = Call {
            method: "POST",
            ..call(&[])
        };
        let slow = "<Error><Code>SlowDown</Code></Error>";
        assert!(reply(503, slow).passing(&call(&[])));
        assert!(reply(200, slow).passing(&post));
        assert!(!reply(200, slow).passing(&call(&[])));
        assert!(!reply(403, "<Error><Code>AccessDenied</Code></Error>").passing(&post));
        assert!(reply(400, "<Code>RequestTimeout</Code>").passing(&post));
        assert!(!reply(400, "<Code>InvalidPart</Code>").passing(&post));
        // Nothing but a code is repeated, and only when it looks like one.
        let text = "<Code>key AKIA</Code><StringToSign>secret</StringToSign>";
        let reason = reply(403, text).reason();
        assert!(!reason.contains("AKIA") && !reason.contains("secret"));
    }

    #[test]
    fn text_of_elements_is_decoded() {
        let text = "<A><K>a&amp;b</K><K>&quot;&#65;&#x42;</K><K>open</A>";
        let found: Vec<_> = elements(text, "K").map(unescape).collect();
        assert_eq!(found, [Some("a&b".to_owned()), Some("\"AB".to_owned())]);
        assert_eq!(unescape("a&b"), None);
        assert_eq!(unescape(&escape("<\"&>")).as_deref(), Some("<\"&>"));
        assert_eq!(encode("a/b c~"), "a%2Fb%20c~");
    }

    #[cfg(unix)]
    #[test]
    fn the_file_is_private_and_complete() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s3.json");
        let load = |body: &str, mode, env: &[(&str, &str)]| {
            fs::write(&path, body).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            Client::load(&path, |name| {
                let found = env.iter().find(|(key, _)| *key == name);
                found.map(|(_, value)| (*value).to_owned())
            })
        };
        let base = r#""region":"r","bucket":"b""#;
        let local = format!(r#"{{"endpoint":"http://127.0.0.1:9000",{base}"#);
        let keys = [("AWS_ACCESS_KEY_ID", "id"), ("AWS_SECRET_ACCESS_KEY", "s")];
        let bare = format!("{local}}}");
        let full = format!(r#"{local},"access_key_id":"own","secret_access_key":"x"}}"#);
        assert_eq!(load(&bare, 0o600, &keys).ok().unwrap().key_id, "id");
        // The file goes before the environment.
        assert_eq!(load(&full, 0o600, &keys).ok().unwrap().key_id, "own");
        assert!(load(&full, 0o644, &keys).is_err());
        assert!(load(&bare, 0o600, &[]).is_err());
        assert!(load(&bare, 0o600, &keys[..1]).is_err());
        assert!(
            load(
                &bare,
                0o600,
                &[keys[0], ("AWS_SECRET_ACCESS_KEY", "a\r\nb")]
            )
            .is_err()
        );
        for more in [
            r#""access_key_id":"own""#,
            r#""session_token":"t""#,
            r#""prefix":"../x""#,
            r#""prefix":"a//b""#,
            r#""ca":"none.pem""#,
            r#""typo":1"#,
        ] {
            let error = load(&format!("{local},{more}}}"), 0o600, &keys).err();
            assert!(error.is_some(), "{more}");
        }
        for endpoint in [
            "http://store.example",
            "https://store.example",
            "https://user@store.example",
            "http://127.0.0.1:9000/path",
            "ftp://127.0.0.1",
            "127.0.0.1:9000",
        ] {
            let body = format!(r#"{{"endpoint":"{endpoint}",{base}}}"#);
            assert!(load(&body, 0o600, &keys).is_err(), "{endpoint}");
        }
        // A broken file must not repeat what stands in it.
        let error = load(r#"{"secret_access_key":"hush""#, 0o600, &[]).err();
        assert!(!error.unwrap().to_string().contains("hush"));
    }
}
