use axum::{body::Body, http::Request};
use rustsearch_server::{PitOwner, app};
use tower::ServiceExt;

const PATH: &str = "/_rustsearch/admission";

#[tokio::test]
async fn embedded_router_never_infers_admin_from_headers_or_pit_owner() {
    let dir = tempfile::tempdir().unwrap();
    let router = app(dir.path()).unwrap();
    for method in ["GET", "HEAD"] {
        for owner in [None, Some(PitOwner(0))] {
            let mut request = Request::builder()
                .method(method)
                .uri(PATH)
                .header("authorization", "Bearer untrusted")
                .body(Body::empty())
                .unwrap();
            if let Some(owner) = owner {
                request.extensions_mut().insert(owner);
            }
            let response = router.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), 403);
        }
    }
}

#[cfg(unix)]
mod cli {
    use super::PATH;
    use std::{
        fs,
        io::{BufRead, BufReader, Read, Write},
        net::TcpStream,
        os::unix::fs::PermissionsExt,
        process::{Child, Command, Stdio},
        time::Duration,
    };

    struct Service(Child);
    impl Drop for Service {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn only_cli_admin_and_monitor_with_auth_enabled_can_read_counters() {
        for auth in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut command = Command::new(env!("CARGO_BIN_EXE_rustsearch"));
            command
                .args(["--bind", "127.0.0.1:0", "--data"])
                .arg(dir.path().join("db"));
            let monitor = "d".repeat(64);
            let admin = "a".repeat(64);
            let reader = "b".repeat(64);
            let writer = "c".repeat(64);
            if auth {
                let keyfile = dir.path().join("keys");
                fs::write(
                    &keyfile,
                    format!("{admin} admin\n{reader} read:catalog\n{writer} write:catalog\n{monitor} monitor\n"),
                )
                .unwrap();
                fs::set_permissions(&keyfile, fs::Permissions::from_mode(0o600)).unwrap();
                command.arg("--auth-file").arg(keyfile);
            }
            let mut service = Service(command.stdout(Stdio::piped()).spawn().unwrap());
            let mut endpoint = String::new();
            BufReader::new(service.0.stdout.take().unwrap())
                .read_line(&mut endpoint)
                .unwrap();
            let host = endpoint
                .trim()
                .strip_prefix("RustSearch listening on http://")
                .unwrap();
            let send = |method: &str, key: &str, path: &str, data: &str, expected: u16| {
                let mut stream = TcpStream::connect(host).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let header = if key.is_empty() {
                    String::new()
                } else {
                    format!("Authorization: Bearer {key}\r\n")
                };
                write!(stream,"{method} {path} HTTP/1.1\r\nHost: {host}\r\n{header}Content-Length: {}\r\nConnection: close\r\n\r\n{data}",data.len()).unwrap();
                let mut output = String::new();
                stream.read_to_string(&mut output).unwrap();
                assert!(
                    output.starts_with(&format!("HTTP/1.1 {expected} ")),
                    "{method} {path} expected {expected}"
                );
                assert!(
                    !output.contains(&admin)
                        && !output.contains(&monitor)
                        && !output.contains(&reader)
                        && !output.contains(&writer)
                );
                if expected == 200 {
                    assert!(output.to_lowercase().contains("cache-control: no-store"));
                }
                assert_eq!(
                    output.contains("worker_limit"),
                    expected == 200 && method == "GET"
                );
            };
            for method in ["GET", "HEAD"] {
                for key in ["", "invalid"] {
                    send(method, key, PATH, "", if auth { 401 } else { 403 });
                }
                for key in [&reader, &writer] {
                    send(method, key, PATH, "", 403);
                }
                for key in [&admin, &monitor] {
                    send(method, key, PATH, "", if auth { 200 } else { 403 });
                }
            }
            if auth {
                send("GET", &monitor, &format!("{PATH}?verbose=true"), "", 400);
                send("GET", &monitor, PATH, "{}", 400);
                send("GET", &monitor, PATH, &"a".repeat(1025), 413);
                send("GET", &admin, &format!("{PATH}?verbose=true"), "", 400);
                send("GET", &admin, PATH, "{}", 400);
                send("GET", &admin, PATH, &"a".repeat(1025), 413);
                send("POST", &admin, PATH, "", 405);
            }
        }
    }
}
