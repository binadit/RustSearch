//! Reads the public keys that an identity provider publishes over HTTPS.
//! Only a request without any data of this server leaves it. The answer can
//! add and remove keys, never change what a group may do.
use crate::auth::{
    Reloader,
    identity::{Source, WANTED},
};
use rustls_pki_types::ServerName;
use std::{io::Write, pin::Pin, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::{Instant, sleep_until, timeout},
};

const PATIENCE: Duration = Duration::from_secs(10);
const LIMIT: usize = 256 * 1024;
/// Anyone can send a token with an unknown key, so that is no reason to ask
/// the provider more often than this.
const SPACING: Duration = Duration::from_secs(10);
const RETRY: Duration = Duration::from_secs(60);
/// Keys that could not be confirmed for this long are no longer trusted.
// The longest interval between two readings is half of it.
const TRUST: Duration = Duration::from_secs(24 * 3600);

type Answer = Result<String, &'static str>;

pub struct Keeper {
    reloader: Reloader,
    asked: Instant,
    confirmed: Option<Instant>,
    /// Ask without waiting for the next turn.
    now: bool,
    /// The request under way. A reload drops it.
    reading: Option<Pin<Box<dyn Future<Output = Answer> + Send>>>,
}

/// A closed stderr must not stop later work.
fn tell(text: &str) {
    let _ = writeln!(std::io::stderr(), "{text}");
}

impl Keeper {
    /// Reads the keys once before the server listens. It starts without
    /// them when the provider does not answer, and tries again later.
    pub async fn start(reloader: Reloader) -> Self {
        let mut keeper = Self {
            reloader,
            asked: Instant::now(),
            confirmed: None,
            now: true,
            reading: None,
        };
        if keeper.reloader.published().is_some() {
            let answer = keeper.answer().await;
            keeper.take(answer).await;
        }
        keeper
    }

    /// Read the grants again. The provider is asked afterwards, so a revoked
    /// local token does not wait for it.
    pub async fn reload(&mut self) {
        match self.reloader.rotate().await {
            Ok(true) => tell("RustSearch continues its audit trail in a new file"),
            Ok(false) => {}
            Err(error) => tell(&format!("RustSearch kept its old audit file: {error}")),
        }
        let place = |source: Option<Source>| source.map(|s| (s.host, s.port, s.path));
        let before = place(self.reloader.published());
        match self.reloader.reload().await {
            Ok(()) => tell("RustSearch reloaded its grants"),
            Err(error) => tell(&format!("RustSearch kept its old grants: {error}")),
        }
        if place(self.reloader.published()) != before {
            self.confirmed = None;
        }
        (self.reading, self.now) = (None, true);
    }

    /// Returns when it is time to ask again.
    async fn due(&mut self, source: &Source) {
        if self.now {
            return;
        }
        let wait = if self.confirmed == Some(self.asked) {
            source.refresh
        } else {
            RETRY
        };
        tokio::select! {
            () = sleep_until(self.asked + wait) => {}
            () = async {
                sleep_until(self.asked + SPACING).await;
                WANTED.notified().await;
            } => {}
        }
    }

    /// The next answer of the provider, whenever that is due. Dropping this
    /// future loses nothing: the next call goes on with the same request.
    pub async fn answer(&mut self) -> Answer {
        if self.reading.is_none() {
            let Some(source) = self.reloader.published() else {
                return std::future::pending().await;
            };
            self.due(&source).await;
            (self.asked, self.now) = (Instant::now(), false);
            self.reading = Some(Box::pin(async move {
                let read = timeout(PATIENCE, read(&source)).await;
                read.unwrap_or(Err("no complete answer within 10 seconds"))
            }));
        }
        let Some(reading) = &mut self.reading else {
            return std::future::pending().await;
        };
        let answer = reading.await;
        self.reading = None;
        answer
    }

    /// Use the answer. Must run to its end.
    pub async fn take(&mut self, answer: Answer) {
        let result = match answer {
            Ok(set) => self.reloader.publish(Some(&set)).await,
            Err(error) => Err(error),
        };
        match result {
            Ok(changed) => {
                self.confirmed = Some(self.asked);
                if changed {
                    tell("RustSearch uses a new set of provider keys");
                }
            }
            Err(error) => {
                tell(&format!(
                    "RustSearch could not renew the provider keys: {error}"
                ));
                if self.confirmed.is_some_and(|at| at.elapsed() > TRUST) {
                    self.confirmed = None;
                    if self.reloader.publish(None).await.is_ok() {
                        tell("RustSearch stopped trusting provider keys of more than a day ago");
                    }
                }
            }
        }
    }
}

async fn read(source: &Source) -> Result<String, &'static str> {
    // Read again each time, as an authority is replaced now and then too.
    let tls = rustsearch_server::tls::trust(&source.authority)
        .map_err(|_| "keys_ca is not a readable PEM file with certificates")?;
    let name = ServerName::try_from(source.host.clone()).map_err(|_| "invalid host")?;
    let tcp = TcpStream::connect((source.host.as_str(), source.port))
        .await
        .map_err(|_| "no connection")?;
    let mut stream = tls
        .connect(name, tcp)
        .await
        .map_err(|_| "the certificate of the provider is not trusted")?;
    let host = match source.port {
        443 => source.host.clone(),
        port => format!("{}:{port}", source.host),
    };
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {host}\r\nAccept: application/json\r\nConnection: close\r\n\r\n",
        source.path
    );
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(|_| "the connection was lost")?;
    stream
        .flush()
        .await
        .map_err(|_| "the connection was lost")?;
    let mut raw = Vec::new();
    // Some servers close without a TLS goodbye. The length tells the rest.
    let ended = (&mut stream)
        .take(LIMIT as u64 + 1)
        .read_to_end(&mut raw)
        .await
        .is_ok();
    if raw.len() > LIMIT {
        return Err("the answer exceeds 256 KiB");
    }
    let body = body(&raw, ended).ok_or("expected a complete answer with HTTP status 200")?;
    String::from_utf8(body).map_err(|_| "expected JSON")
}

/// The body of one complete HTTP/1.1 answer with status 200.
fn body(raw: &[u8], ended: bool) -> Option<Vec<u8>> {
    let end = raw.windows(4).position(|four| four == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&raw[..end]).ok()?;
    let mut lines = head.split("\r\n");
    let mut status = lines.next()?.split(' ');
    if !matches!(status.next(), Some("HTTP/1.1" | "HTTP/1.0")) || status.next() != Some("200") {
        return None;
    }
    let (mut length, mut chunked) = (None, false);
    for line in lines {
        let (name, value) = line.split_once(':')?;
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            if length.replace(value.parse::<usize>().ok()?).is_some() {
                return None;
            }
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            if chunked || !value.eq_ignore_ascii_case("chunked") {
                return None;
            }
            chunked = true;
        } else if name.eq_ignore_ascii_case("content-encoding")
            && !value.eq_ignore_ascii_case("identity")
        {
            return None;
        }
    }
    let rest = &raw[end + 4..];
    match (chunked, length) {
        (true, None) => unchunk(rest),
        (false, Some(length)) => (rest.len() == length).then(|| rest.to_vec()),
        // Only a proper end tells a complete answer from a cut one.
        (false, None) => ended.then(|| rest.to_vec()),
        (true, Some(_)) => None,
    }
}

fn unchunk(mut rest: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let at = rest.windows(2).position(|two| two == b"\r\n")?;
        let line = std::str::from_utf8(&rest[..at]).ok()?;
        let size = line.split(';').next()?.trim();
        if size.is_empty() || size.len() > 8 || !size.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let size = usize::from_str_radix(size, 16).ok()?;
        rest = &rest[at + 2..];
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(rest.get(..size)?);
        rest = rest.get(size..)?.strip_prefix(b"\r\n")?;
    }
}

#[cfg(test)]
mod tests {
    use super::body;

    #[test]
    fn only_complete_answers_count() {
        let read = |text: &str, ended| body(text.as_bytes(), ended);
        let good = Some(b"{\"a\":1}".to_vec());
        let ok = "HTTP/1.1 200 OK\r\n";
        for (rest, ended, expected) in [
            ("Content-Length: 7\r\n\r\n{\"a\":1}", false, &good),
            ("Content-Length: 8\r\n\r\n{\"a\":1}", true, &None),
            (
                "Content-Length: 7\r\nContent-Length: 7\r\n\r\n{\"a\":1}",
                true,
                &None,
            ),
            ("\r\n{\"a\":1}", true, &good),
            ("\r\n{\"a\":1}", false, &None),
            (
                "Transfer-Encoding: chunked\r\n\r\n3\r\n{\"a\r\n4;x=y\r\n\":1}\r\n0\r\n\r\n",
                false,
                &good,
            ),
            (
                "Transfer-Encoding: chunked\r\n\r\n3\r\n{\"a\r\n4\r\n\":1}\r\n",
                true,
                &None,
            ),
            (
                "Transfer-Encoding: chunked\r\n\r\n+3\r\n{\"a\r\n0\r\n\r\n",
                true,
                &None,
            ),
            (
                "Transfer-Encoding: chunked\r\nContent-Length: 7\r\n\r\n0\r\n\r\n",
                true,
                &None,
            ),
            (
                "Content-Encoding: gzip\r\nContent-Length: 7\r\n\r\n{\"a\":1}",
                true,
                &None,
            ),
        ] {
            assert_eq!(&read(&format!("{ok}{rest}"), ended), expected, "{rest}");
        }
        for status in [
            "HTTP/1.1 302 Found\r\n",
            "HTTP/1.1 500 x\r\n",
            "HTTP/2 200\r\n",
        ] {
            assert_eq!(read(&format!("{status}\r\n{{}}"), true), None);
        }
    }
}
