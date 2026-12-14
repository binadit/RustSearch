mod auth;
use std::{env, net::SocketAddr, path::PathBuf};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut args = env::args().skip(1);
    let mut data = None;
    let mut auth_file = None;
    let mut publish = None;
    let mut follow = None;
    let mut restore = None;
    let mut bind: SocketAddr = "127.0.0.1:9200".parse()?;
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .filter(|v| !v.starts_with("--") && !v.is_empty())
                .ok_or("missing option value")
        };
        match arg.as_str() {
            "--data" if data.is_none() => data = Some(PathBuf::from(value()?)),
            "--bind" => bind = value()?.parse()?,
            "--auth-file" if auth_file.is_none() => auth_file = Some(PathBuf::from(value()?)),
            "--publish" if publish.is_none() => publish = Some(PathBuf::from(value()?)),
            "--restore" if restore.is_none() => restore = Some(PathBuf::from(value()?)),
            "--follow" if follow.is_none() => follow = Some(PathBuf::from(value()?)),
            "--version" | "-V" => {
                println!("rustsearch {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--help" | "-h" => {
                println!(
                    "Usage: rustsearch --data DIRECTORY [--bind 127.0.0.1:9200] [--auth-file PATH] [--publish DIRECTORY | --follow DIRECTORY | --restore FILE]"
                );
                return Ok(());
            }
            _ => return Err("unknown or repeated option, use --help".into()),
        }
    }
    if publish.is_some() && follow.is_some() {
        return Err("--publish and --follow are mutually exclusive".into());
    }
    if !bind.ip().is_loopback() {
        return Err("only loopback addresses are supported".into());
    }
    let path = data.ok_or("specify --data DIRECTORY")?;
    if let Some(snapshot) = restore {
        if publish.is_some() || follow.is_some() || auth_file.is_some() {
            return Err("restore is an offline operation".into());
        }
        rustsearch_server::restore_snapshot(&snapshot, &path)?;
        println!("Snapshot restored into a new data directory.");
        return Ok(());
    }
    let access = auth::Access::load(auth_file.as_deref())?;
    let listener = TcpListener::bind(bind).await?;
    let app = rustsearch_server::replicated_app(&path, publish, follow)?;
    let app = access.protect(app, listener.local_addr()?);
    println!("RustSearch listening on http://{}", listener.local_addr()?);
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
