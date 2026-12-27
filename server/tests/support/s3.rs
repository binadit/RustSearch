//! A small S3 store in this process. It checks every signature with its own
//! code, keeps whole objects, and can fail on request the way networks and
//! stores do. It is not a proof for any real store.
#![allow(dead_code)]
use ring::{digest, hmac};
use std::{
    collections::{BTreeMap, HashMap},
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};
use tokio_rustls::rustls::{ServerConfig, ServerConnection, StreamOwned};

pub const BUCKET: &str = "backups";
pub const KEY: &str = "test-key-id";
pub const SECRET: &str = "test/secret+key";

#[derive(Clone, Copy, Debug)]
pub enum Fault {
    /// Answer with this status and code, change nothing.
    Status(u16, &'static str),
    /// Read half of the request and hang up.
    Before,
    /// Carry the request out and hang up without an answer.
    After,
    /// Carry it out and send half of the answer.
    Half,
    /// Status 200 with an error inside, change nothing.
    Late,
}

struct Rule {
    method: &'static str,
    part: String,
    skip: usize,
    times: usize,
    fault: Fault,
}

#[derive(Clone)]
pub struct Object {
    pub body: Vec<u8>,
    pub etag: String,
    pub modified: u64,
}

struct Upload {
    key: String,
    parts: BTreeMap<u32, (String, Vec<u8>)>,
}

#[derive(Default)]
pub struct State {
    pub objects: BTreeMap<String, Object>,
    uploads: BTreeMap<String, Upload>,
    rules: Vec<Rule>,
    /// Method and target of every request that arrived.
    pub log: Vec<String>,
    count: u64,
    /// Seconds that the clock of the store runs ahead.
    pub ahead: u64,
    pub ignores_conditions: bool,
    /// Checks a tag only when the object exists, as some versions of MinIO.
    pub forgives_missing: bool,
    pub read_only: bool,
}

pub struct Store {
    pub state: Arc<Mutex<State>>,
    pub port: u16,
}

struct Request {
    method: String,
    path: String,
    query: Vec<(String, String)>,
    raw_query: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha(bytes: &[u8]) -> String {
    hex(digest::digest(&digest::SHA256, bytes).as_ref())
}

fn answer(status: u16, body: impl Into<Vec<u8>>) -> Answer {
    Answer {
        status,
        headers: Vec::new(),
        body: body.into(),
    }
}

fn error(status: u16, code: &str) -> Answer {
    answer(
        status,
        format!(
            "<?xml version=\"1.0\"?>\n<Error><Code>{code}</Code><Message>{SECRET}</Message></Error>"
        ),
    )
}

fn http_date(seconds: u64) -> String {
    let names = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (mut days, rest) = (seconds / 86_400, seconds % 86_400);
    let weekday = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"][(days % 7) as usize];
    let leap = |year: u64| year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let mut year = 1970;
    while days >= 365 + u64::from(leap(year)) {
        days -= 365 + u64::from(leap(year));
        year += 1;
    }
    let mut month = 0;
    loop {
        let length = match month {
            1 => 28 + u64::from(leap(year)),
            3 | 5 | 8 | 10 => 30,
            _ => 31,
        };
        if days < length {
            break;
        }
        days -= length;
        month += 1;
    }
    format!(
        "{weekday}, {:02} {} {year} {:02}:{:02}:{:02} GMT",
        days + 1,
        names[month],
        rest / 3600,
        rest / 60 % 60,
        rest % 60
    )
}

fn decode(text: &str) -> String {
    let (bytes, mut out, mut at) = (text.as_bytes(), Vec::new(), 0);
    while at < bytes.len() {
        if bytes[at] == b'%' {
            out.push(u8::from_str_radix(&text[at + 1..at + 3], 16).unwrap());
            at += 3;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

fn receive(stream: &mut impl BufRead) -> Option<Request> {
    let mut line = String::new();
    stream.read_line(&mut line).ok()?;
    let mut first = line.split_whitespace();
    let (method, target) = (first.next()?.to_owned(), first.next()?.to_owned());
    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        stream.read_line(&mut line).ok()?;
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(": ")?;
        assert!(headers.insert(name.to_owned(), value.to_owned()).is_none());
    }
    let mut body = vec![0; headers.get("content-length")?.parse().ok()?];
    stream.read_exact(&mut body).ok()?;
    let (path, raw_query) = target.split_once('?').unwrap_or((&target, ""));
    let query = raw_query.split('&').filter(|pair| !pair.is_empty());
    let query = query
        .map(|pair| pair.split_once('=').unwrap())
        .map(|(name, value)| (decode(name), decode(value)))
        .collect();
    Some(Request {
        method,
        path: path.to_owned(),
        raw_query: raw_query.to_owned(),
        query,
        headers,
        body,
    })
}

/// Everything that was sent must be covered by the signature.
fn signed(request: &Request) -> bool {
    let Some(auth) = request.headers.get("authorization") else {
        return false;
    };
    let date = &request.headers["x-amz-date"];
    let names: Vec<&str> = auth
        .split("SignedHeaders=")
        .nth(1)
        .unwrap()
        .split(',')
        .next()
        .unwrap()
        .split(';')
        .collect();
    let mut expected: Vec<&str> = request.headers.keys().map(String::as_str).collect();
    expected.retain(|name| !["authorization", "connection", "content-length"].contains(name));
    expected.sort_unstable();
    let lines: String = names
        .iter()
        .map(|name| format!("{name}:{}\n", request.headers[*name]))
        .collect();
    let sum = sha(&request.body);
    let canonical = [
        request.method.as_str(),
        &request.path,
        &request.raw_query,
        &lines,
        &names.join(";"),
        &sum,
    ]
    .join("\n");
    let scope = format!("{}/test-region/s3/aws4_request", &date[..8]);
    let text = format!(
        "AWS4-HMAC-SHA256\n{date}\n{scope}\n{}",
        sha(canonical.as_bytes())
    );
    let sign = |key: &[u8], text: &str| {
        let key = hmac::Key::new(hmac::HMAC_SHA256, key);
        hmac::sign(&key, text.as_bytes()).as_ref().to_vec()
    };
    let mut key = sign(format!("AWS4{SECRET}").as_bytes(), &date[..8]);
    for part in ["test-region", "s3", "aws4_request"] {
        key = sign(&key, part);
    }
    names == expected
        && request.headers["x-amz-content-sha256"] == sum
        && auth.starts_with(&format!("AWS4-HMAC-SHA256 Credential={KEY}/{scope},"))
        && auth.ends_with(&format!("Signature={}", hex(&sign(&key, &text))))
}

impl State {
    fn tag(&mut self) -> String {
        self.count += 1;
        format!("\"tag&{}\"", self.count)
    }

    fn now(&self) -> u64 {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        now.as_secs() + self.ahead
    }

    fn insert(&mut self, key: &str, body: Vec<u8>) -> String {
        let (etag, modified) = (self.tag(), self.now());
        let object = Object {
            body,
            etag: etag.clone(),
            modified,
        };
        self.objects.insert(key.to_owned(), object);
        etag
    }

    fn fault(&mut self, request: &Request) -> Option<Fault> {
        let target = format!("{}?{}", request.path, request.raw_query);
        let rule = self.rules.iter_mut().find(|rule| {
            rule.times > 0 && rule.method == request.method && target.contains(&rule.part)
        })?;
        if rule.skip > 0 {
            rule.skip -= 1;
            return None;
        }
        rule.times -= 1;
        Some(rule.fault)
    }

    fn handle(&mut self, request: &Request) -> Answer {
        if !signed(request) {
            return error(403, "SignatureDoesNotMatch");
        }
        if self.read_only && !matches!(request.method.as_str(), "GET" | "HEAD") {
            return error(403, "AccessDenied");
        }
        let Some(key) = request.path.strip_prefix(&format!("/{BUCKET}")) else {
            return error(404, "NoSuchBucket");
        };
        let key = key.strip_prefix('/').unwrap_or_default();
        let query: HashMap<&str, &str> = request
            .query
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let missing = |request: &Request| {
            if request.method == "HEAD" {
                answer(404, "")
            } else {
                error(404, "NoSuchKey")
            }
        };
        match (request.method.as_str(), key) {
            ("GET", "") if query.contains_key("uploads") => {
                let found: String = self
                    .uploads
                    .iter()
                    .filter(|(_, upload)| upload.key.starts_with(query["prefix"]))
                    .take(2)
                    .map(|(id, upload)| {
                        let id = id.replace('&', "&amp;");
                        format!(
                            "<Upload><Key>{}</Key><UploadId>{id}</UploadId></Upload>",
                            upload.key
                        )
                    })
                    .collect();
                let more = self.uploads.len() > 2;
                answer(
                    200,
                    format!(
                        "<ListMultipartUploadsResult><IsTruncated>{more}</IsTruncated>{found}</ListMultipartUploadsResult>"
                    ),
                )
            }
            ("GET", "") => {
                assert_eq!(query["list-type"], "2");
                let after = query
                    .get("continuation-token")
                    .map(|t| t.trim_start_matches("a/+&"));
                let mut keys = self
                    .objects
                    .iter()
                    .filter(|(key, _)| key.starts_with(query["prefix"]))
                    .filter(|(key, _)| after.is_none_or(|after| key.as_str() > after));
                let page: Vec<_> = keys.by_ref().take(3).collect();
                let more = keys.next().is_some();
                let mut text = format!(
                    "<?xml version=\"1.0\"?><ListBucketResult xmlns=\"x\"><IsTruncated>{more}</IsTruncated>"
                );
                for (key, object) in &page {
                    text += &format!(
                        "<Contents><Key>{key}</Key><Size>{}</Size></Contents>",
                        object.body.len()
                    );
                }
                if more {
                    let last = page.last().unwrap().0;
                    text +=
                        &format!("<NextContinuationToken>a/+&amp;{last}</NextContinuationToken>");
                }
                answer(200, text + "</ListBucketResult>")
            }
            ("GET" | "HEAD", _) => {
                let Some(object) = self.objects.get(key) else {
                    return missing(request);
                };
                let mut reply = answer(200, object.body.clone());
                if let Some(range) = request.headers.get("range") {
                    let (from, to) = range
                        .strip_prefix("bytes=")
                        .unwrap()
                        .split_once('-')
                        .unwrap();
                    let (from, to): (usize, usize) = (from.parse().unwrap(), to.parse().unwrap());
                    if from >= object.body.len() {
                        return error(416, "InvalidRange");
                    }
                    let to = to.min(object.body.len() - 1);
                    reply = answer(206, &object.body[from..=to]);
                }
                reply.headers.push(("ETag".into(), object.etag.clone()));
                reply
                    .headers
                    .push(("Last-Modified".into(), http_date(object.modified)));
                reply
            }
            ("PUT", _) if query.contains_key("uploadId") => {
                let tag = self.tag();
                let Some(upload) = self.uploads.get_mut(query["uploadId"]) else {
                    return error(404, "NoSuchUpload");
                };
                let number = query["partNumber"].parse().unwrap();
                upload
                    .parts
                    .insert(number, (tag.clone(), request.body.clone()));
                let mut reply = answer(200, "");
                reply.headers.push(("ETag".into(), tag));
                reply
            }
            ("PUT", _) => {
                let present = self.objects.get(key).map(|object| &object.etag);
                let refused = match (
                    request.headers.get("if-match"),
                    request.headers.get("if-none-match"),
                ) {
                    (Some(_), _) if present.is_none() => (!self.forgives_missing).then_some(404),
                    (Some(tag), _) if present != Some(tag) => Some(412),
                    (_, Some(_)) if present.is_some() => Some(412),
                    _ => None,
                };
                if let Some(status) = refused.filter(|_| !self.ignores_conditions) {
                    return error(status, "PreconditionFailed");
                }
                let tag = self.insert(key, request.body.clone());
                let mut reply = answer(200, "");
                reply.headers.push(("ETag".into(), tag));
                reply
            }
            ("POST", _) if query.contains_key("uploads") => {
                self.count += 1;
                let id = format!("up/{}&+", self.count);
                let upload = Upload {
                    key: key.to_owned(),
                    parts: BTreeMap::new(),
                };
                self.uploads.insert(id.clone(), upload);
                let id = id.replace('&', "&amp;");
                answer(
                    200,
                    format!(
                        "<InitiateMultipartUploadResult><UploadId>{id}</UploadId></InitiateMultipartUploadResult>"
                    ),
                )
            }
            ("POST", _) => {
                let Some(upload) = self.uploads.get(query["uploadId"]) else {
                    return error(404, "NoSuchUpload");
                };
                let expected: String = upload
                    .parts
                    .iter()
                    .map(|(number, (tag, _))| {
                        let tag = tag.replace('&', "&amp;").replace('"', "&quot;");
                        format!("<Part><PartNumber>{number}</PartNumber><ETag>{tag}</ETag></Part>")
                    })
                    .collect();
                let expected =
                    format!("<CompleteMultipartUpload>{expected}</CompleteMultipartUpload>");
                if request.body != expected.as_bytes() {
                    return error(400, "InvalidPart");
                }
                let last = upload.parts.len();
                let sizes = upload.parts.values().map(|(_, body)| body.len());
                if sizes.take(last - 1).any(|size| size < 5 << 20) {
                    return error(400, "EntityTooSmall");
                }
                let upload = self.uploads.remove(query["uploadId"]).unwrap();
                let body = upload
                    .parts
                    .into_values()
                    .flat_map(|(_, body)| body)
                    .collect();
                self.insert(key, body);
                answer(
                    200,
                    "<CompleteMultipartUploadResult><Key>x</Key></CompleteMultipartUploadResult>",
                )
            }
            ("DELETE", _) => {
                match query.get("uploadId") {
                    Some(id) if self.uploads.remove(*id).is_none() => {
                        return error(404, "NoSuchUpload");
                    }
                    Some(_) => {}
                    None => drop(self.objects.remove(key)),
                }
                answer(204, "")
            }
            _ => error(405, "MethodNotAllowed"),
        }
    }
}

fn serve(state: &Mutex<State>, stream: impl Read + Write) {
    let mut stream = BufReader::new(stream);
    let Some(request) = receive(&mut stream) else {
        return;
    };
    let mut state = state.lock().unwrap();
    state.log.push(format!(
        "{} {}?{}",
        request.method, request.path, request.raw_query
    ));
    let fault = state.fault(&request);
    let reply = match fault {
        Some(Fault::Before) => return,
        Some(Fault::Status(status, code)) => error(status, code),
        Some(Fault::Late) => error(200, "InternalError"),
        _ => state.handle(&request),
    };
    let date = http_date(state.now());
    drop(state);
    if matches!(fault, Some(Fault::After)) {
        return;
    }
    let mut out = format!(
        "HTTP/1.1 {} X\r\nDate: {date}\r\nContent-Length: {}\r\n",
        reply.status,
        reply.body.len()
    );
    for (name, value) in reply.headers {
        out += &format!("{name}: {value}\r\n");
    }
    out += "\r\n";
    let mut out = out.into_bytes();
    if request.method != "HEAD" {
        out.extend(reply.body);
    }
    let length = if matches!(fault, Some(Fault::Half)) {
        out.len() / 2
    } else {
        out.len()
    };
    let _ = stream.get_mut().write_all(&out[..length]);
    let _ = stream.get_mut().flush();
}

impl Store {
    pub fn start(tls: Option<Arc<ServerConfig>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(State::default()));
        let shared = state.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (state, tls) = (shared.clone(), tls.clone());
                let stream: TcpStream = stream.unwrap();
                std::thread::spawn(move || match tls {
                    None => serve(&state, stream),
                    Some(config) => {
                        let session = ServerConnection::new(config).unwrap();
                        serve(&state, StreamOwned::new(session, stream));
                    }
                });
            }
        });
        Self { state, port }
    }

    /// Fail matching requests, after letting `skip` of them pass.
    pub fn fail(&self, method: &'static str, part: &str, skip: usize, times: usize, fault: Fault) {
        self.state.lock().unwrap().rules.push(Rule {
            method,
            part: part.to_owned(),
            skip,
            times,
            fault,
        });
    }

    /// Forget all rules. Returns how many failures were still to come.
    pub fn heal(&self) -> usize {
        let rules = std::mem::take(&mut self.state.lock().unwrap().rules);
        rules.iter().map(|rule| rule.times).sum()
    }

    pub fn keys(&self) -> Vec<String> {
        self.state.lock().unwrap().objects.keys().cloned().collect()
    }

    pub fn uploads(&self) -> usize {
        self.state.lock().unwrap().uploads.len()
    }

    pub fn sent(&self, start: &str) -> usize {
        let state = self.state.lock().unwrap();
        state
            .log
            .iter()
            .filter(|line| line.starts_with(start))
            .count()
    }

    /// The private file that an operator would write for this store.
    pub fn file(&self, dir: &Path, name: &str, ca: Option<&str>) -> PathBuf {
        let path = dir.join(name);
        let (scheme, ca) = match ca {
            Some(ca) => ("https", format!(",\"ca\":\"{ca}\"")),
            None => ("http", String::new()),
        };
        let body = format!(
            "{{\"endpoint\":\"{scheme}://127.0.0.1:{}\",\"region\":\"test-region\",\"bucket\":\"{BUCKET}\",\"prefix\":\"servers/one\",\"access_key_id\":\"{KEY}\",\"secret_access_key\":\"{SECRET}\"{ca}}}",
            self.port
        );
        std::fs::write(&path, body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        path
    }
}
