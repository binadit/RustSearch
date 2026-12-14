use std::{env, net::SocketAddr, path::PathBuf};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut args = env::args().skip(1);
    let mut data = None;
    let mut bind: SocketAddr = "127.0.0.1:9200".parse()?;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--data" => data = Some(PathBuf::from(args.next().ok_or("missing --data path")?)),
            "--bind" => bind = args.next().ok_or("missing --bind address")?.parse()?,
            "--help" | "-h" => {
                println!("Usage: rustsearch --data DIRECTORY [--bind 127.0.0.1:9200]");
                return Ok(());
            }
            _ => return Err(format!("unknown option: {arg}").into()),
        }
    }
    if !bind.ip().is_loopback() {
        return Err("only loopback addresses are supported".into());
    }
    let path = data.ok_or("specify --data DIRECTORY")?;
    let listener = TcpListener::bind(bind).await?;
    let app = rustsearch_server::app(&path)?;
    println!("RustSearch listening on http://{}", listener.local_addr()?);
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
