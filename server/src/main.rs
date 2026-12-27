mod audit;
mod auth;
mod provider_keys;
use auth::trail;
use std::{env, net::SocketAddr, path::PathBuf};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut args = env::args().skip(1);
    let mut data = None;
    let mut audit_access = false;
    let mut audit_file = None;
    let mut verify_audit = None;
    let (mut audit_key, mut create_audit_key) = (None, None);
    let (mut audit_public, mut audit_checkpoint) = (None, None);
    let mut auth_file = None;
    let mut identity_file = None;
    let mut publish = None;
    let mut bound = false;
    let mut identified = false;
    let mut expected = None;
    let mut follow = None;
    let mut failover = false;
    let mut translog = false;
    let mut cluster = None;
    let mut route = None;
    let mut restore = None;
    let mut verify = None;
    let mut tls_cert = None;
    let mut tls_key = None;
    let mut places = rustsearch_server::BackupPlaces::default();
    let mut bind_set = false;
    let mut bind: SocketAddr = "127.0.0.1:9200".parse()?;
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .filter(|v| !v.starts_with("--") && !v.is_empty())
                .ok_or("missing option value")
        };
        match arg.as_str() {
            "--failover" if !failover => failover = true,
            "--translog" if !translog => translog = true,
            "--cluster" if cluster.is_none() => cluster = Some(PathBuf::from(value()?)),
            "--route" if route.is_none() => route = Some(PathBuf::from(value()?)),
            "--data" if data.is_none() => data = Some(PathBuf::from(value()?)),
            "--backup-root" if places.root.is_none() => places.root = Some(PathBuf::from(value()?)),
            "--backup-s3" if places.s3.is_none() => places.s3 = Some(PathBuf::from(value()?)),
            "--bind" => {
                bind = value()?.parse()?;
                bind_set = true;
            }
            "--verify-index" if verify.is_none() => verify = Some(value()?),
            "--tls-cert" if tls_cert.is_none() => tls_cert = Some(PathBuf::from(value()?)),
            "--tls-key" if tls_key.is_none() => tls_key = Some(PathBuf::from(value()?)),
            "--audit-access" if !audit_access => audit_access = true,
            "--audit-file" if audit_file.is_none() => audit_file = Some(PathBuf::from(value()?)),
            "--verify-audit" if verify_audit.is_none() => {
                verify_audit = Some(PathBuf::from(value()?))
            }
            "--audit-key" if audit_key.is_none() => audit_key = Some(PathBuf::from(value()?)),
            "--create-audit-key" if create_audit_key.is_none() => {
                create_audit_key = Some(PathBuf::from(value()?))
            }
            "--audit-public-key" if audit_public.is_none() => audit_public = Some(value()?),
            "--audit-checkpoint" if audit_checkpoint.is_none() => audit_checkpoint = Some(value()?),
            "--auth-file" if auth_file.is_none() => auth_file = Some(PathBuf::from(value()?)),
            "--identity-file" if identity_file.is_none() => {
                identity_file = Some(PathBuf::from(value()?))
            }
            "--expect-publisher" if expected.is_none() => expected = Some(value()?),
            "--publish" | "--publish-bound" | "--publish-identified" if publish.is_none() => {
                identified = arg == "--publish-identified";
                bound = arg == "--publish-bound";
                publish = Some(PathBuf::from(value()?));
            }
            "--restore" if restore.is_none() => restore = Some(PathBuf::from(value()?)),
            "--follow" if follow.is_none() => follow = Some(PathBuf::from(value()?)),
            "--version" | "-V" => {
                println!("rustsearch {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--help" | "-h" => {
                println!(
                    "Usage: rustsearch --data DIRECTORY [--bind 127.0.0.1:9200] [--tls-cert PEM --tls-key PEM] [--auth-file PATH] [--identity-file PATH] [--audit-access] [--audit-file PATH [--audit-key PATH]] [--backup-root DIRECTORY] [--backup-s3 FILE] [--translog | --cluster FILE | --failover | --publish DIRECTORY | --publish-bound DIRECTORY | --publish-identified DIRECTORY | --follow DIRECTORY [--expect-publisher ID] | --restore FILE [--expect-publisher ID]]\n       rustsearch --route FILE [--bind 127.0.0.1:9200] [--tls-cert PEM --tls-key PEM]\n       rustsearch --data DIRECTORY --verify-index NAME\n       rustsearch --verify-audit PATH [--audit-public-key HEX [--audit-checkpoint SEQ:SIGNATURE]]\n       rustsearch --create-audit-key PATH"
                );
                return Ok(());
            }
            _ => return Err("unknown or repeated option, use --help".into()),
        }
    }
    let backups = places.root.is_some() || places.s3.is_some();
    if let Some(file) = verify_audit {
        let options = [&audit_public, &audit_checkpoint];
        if env::args().len() != 3 + 2 * options.iter().filter(|o| o.is_some()).count() {
            return Err("verify-audit is an offline operation, use only --verify-audit PATH with --audit-public-key and --audit-checkpoint".into());
        }
        let demand = trail::Demand::parse(audit_public.as_deref(), audit_checkpoint.as_deref())?;
        let report = trail::verify(&file, &demand)?;
        let checkpoint = report.checkpoint();
        let signatures = match (&checkpoint, &audit_public) {
            (None, _) => "none",
            (Some(_), None) => "unchecked",
            (Some(_), Some(_)) => "valid",
        };
        println!(
            "{}",
            serde_json::json!({"records": report.records, "last_seq": report.last_seq, "torn": report.torn,
                "unfinished_bytes": report.tail, "signatures": signatures, "checkpoint": checkpoint,
                "follows": report.follows, "end": report.end(), "closed": report.closed})
        );
        return Ok(());
    }
    if let Some(file) = create_audit_key {
        if env::args().len() != 3 {
            return Err("use only --create-audit-key PATH".into());
        }
        println!(
            "{}",
            serde_json::json!({"public_key": trail::Signer::create(&file)?})
        );
        return Ok(());
    }
    if audit_public.is_some() || audit_checkpoint.is_some() {
        return Err("--audit-public-key and --audit-checkpoint require --verify-audit".into());
    }
    if audit_key.is_some() && audit_file.is_none() {
        return Err("--audit-key requires --audit-file".into());
    }
    let authenticated = auth_file.is_some() || identity_file.is_some();
    if audit_file.is_some() && !authenticated {
        return Err("--audit-file requires --auth-file or --identity-file".into());
    }
    if audit_access && !authenticated {
        return Err("--audit-access requires --auth-file or --identity-file".into());
    }
    if expected.is_some() && follow.is_none() && restore.is_none() {
        return Err("--expect-publisher requires --follow or --restore".into());
    }
    if publish.is_some() && follow.is_some() {
        let flag = if identified {
            "--publish-identified"
        } else if bound {
            "--publish-bound"
        } else {
            "--publish"
        };
        return Err(format!("{flag} and --follow are mutually exclusive").into());
    }
    if !bind.ip().is_loopback() {
        return Err("only loopback addresses are supported".into());
    }
    let tls = match (tls_cert, tls_key) {
        (None, None) => None,
        (Some(cert), Some(key)) => {
            // The failover pair talks plain HTTP to each other.
            if failover {
                return Err("TLS is not available with --failover".into());
            }
            if verify.is_some() || restore.is_some() {
                return Err("TLS applies to a listening server only".into());
            }
            Some(rustsearch_server::tls::load(&cert, &key).map_err(|e| e.to_string())?)
        }
        _ => return Err("--tls-cert and --tls-key must be given together".into()),
    };
    if let Some(file) = route {
        // A router holds no data and no credentials of its own.
        let expected = 3 + if bind_set { 2 } else { 0 } + if tls.is_some() { 4 } else { 0 };
        if env::args().len() != expected {
            return Err("a router takes only --route, --bind, --tls-cert and --tls-key".into());
        }
        let app = rustsearch_server::router_app(&file)?;
        let listener = TcpListener::bind(bind).await?;
        let stop = interrupt()?;
        let scheme = if tls.is_some() { "https" } else { "http" };
        println!(
            "RustSearch router listening on {scheme}://{}",
            listener.local_addr()?
        );
        return Ok(serve(listener, app, tls, stop).await?);
    }
    let path = data.ok_or("specify --data DIRECTORY")?;
    if let Some(name) = verify {
        if bind_set
            || failover
            || translog
            || cluster.is_some()
            || restore.is_some()
            || publish.is_some()
            || follow.is_some()
            || authenticated
            || backups
        {
            return Err(
                "verify-index is an offline operation, use only --data and --verify-index".into(),
            );
        }
        let report = rustsearch_server::verify_index(&path, &name)?;
        println!("{}", serde_json::to_string(&report)?);
        return Ok(());
    }
    if backups && (failover || publish.is_some() || follow.is_some() || restore.is_some()) {
        return Err(
            "--backup-root and --backup-s3 require a standalone writer or --cluster".into(),
        );
    }
    if failover
        && (bind.port() == 0
            || auth_file.is_none()
            || publish.is_some()
            || follow.is_some()
            || restore.is_some())
    {
        return Err(
            "--failover requires a fixed port, --auth-file and no replication or restore flags"
                .into(),
        );
    }
    if translog && (failover || publish.is_some() || follow.is_some() || restore.is_some()) {
        return Err("--translog requires a standalone writer on Unix".into());
    }
    if cluster.is_some()
        && (translog
            || failover
            || bind.port() == 0
            || publish.is_some()
            || follow.is_some()
            || restore.is_some())
    {
        return Err("--cluster requires a fixed port and excludes every other mode".into());
    }
    if let Some(snapshot) = restore {
        if publish.is_some() || follow.is_some() || authenticated {
            return Err("restore is an offline operation".into());
        }
        if let Some(id) = expected {
            rustsearch_server::restore_identified_snapshot(&snapshot, &path, &id)?;
        } else {
            rustsearch_server::restore_snapshot(&snapshot, &path)?;
        }
        println!("Snapshot restored into a new data directory.");
        return Ok(());
    }
    let mut access = auth::Access::load(auth_file.as_deref())?;
    let pending = if failover {
        let app = rustsearch_server::failover_app(
            &path,
            bind,
            auth_file.as_deref().ok_or("missing auth file")?,
        )?;
        access = auth::Access::load(auth_file.as_deref())?;
        Some(app)
    } else {
        None
    };
    let listener = TcpListener::bind(bind).await?;
    let app = match pending {
        Some(app) => app,
        None if identified => rustsearch_server::identified_publisher_app(
            &path,
            publish.ok_or("missing identified feed")?,
        )?,
        None if expected.is_some() => rustsearch_server::identified_follower_app(
            &path,
            follow.ok_or("missing follow feed")?,
            expected.ok_or("missing publisher")?,
        )?,
        None if bound => {
            rustsearch_server::bound_publisher_app(&path, publish.ok_or("missing bound feed")?)?
        }
        #[cfg(unix)]
        None if cluster.is_some() => {
            let file = cluster.ok_or("missing cluster file")?;
            if backups {
                let https = tls.is_some();
                rustsearch_server::backup_cluster_app(&path, &file, Some(bind), https, &places)?
            } else if tls.is_some() {
                rustsearch_server::https_cluster_app(&path, &file, Some(bind))?
            } else {
                rustsearch_server::cluster_app(&path, &file, Some(bind))?
            }
        }
        #[cfg(not(unix))]
        None if cluster.is_some() => return Err("--cluster requires Unix".into()),
        None if backups => rustsearch_server::backup_app(&path, &places, translog)?,
        None if translog => rustsearch_server::translog_app(&path)?,
        None => rustsearch_server::replicated_app(&path, publish, follow)?,
    };
    let access = match &identity_file {
        Some(file) => access.with_identity_file(file)?,
        None => access,
    };
    let access = match audit_file {
        Some(file) => {
            let signer = audit_key
                .map(|key| auth::Access::audit_signer(&key))
                .transpose()?;
            access.audited(trail::Trail::open(&file, signer)?)
        }
        None => access,
    };
    let (app, reloader) = access.reloadable(
        app,
        listener.local_addr()?,
        tls.is_some(),
        auth_file,
        identity_file,
    );
    // The failover pair reads its auth file at the start only.
    if failover && reloader.published().is_some() {
        return Err("keys_url in the identity file is not available with --failover".into());
    }
    if authenticated && !failover {
        maintain_grants(provider_keys::Keeper::start(reloader).await)?;
    }
    let (app, drain) = if audit_access {
        let (app, drain) = audit::attach(app)?;
        (app, Some(drain))
    } else {
        (app, None)
    };
    let scheme = if tls.is_some() { "https" } else { "http" };
    let stop = interrupt()?;
    println!(
        "RustSearch listening on {scheme}://{}",
        listener.local_addr()?
    );
    serve(listener, app, tls, stop).await?;
    if let Some(drain) = drain {
        drain.finish();
    }
    Ok(())
}

async fn serve(
    listener: TcpListener,
    app: axum::Router,
    tls: Option<tokio_rustls::TlsAcceptor>,
    stop: impl std::future::Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    match tls {
        Some(acceptor) => {
            let listener = rustsearch_server::tls::Listener::new(listener, acceptor);
            axum::serve(listener, app)
                .with_graceful_shutdown(stop)
                .await
        }
        None => {
            axum::serve(listener, app)
                .with_graceful_shutdown(stop)
                .await
        }
    }
}

/// Read the grant files again on SIGHUP, where an invalid file changes
/// nothing, and the keys of an identity provider when they are due.
#[cfg(unix)]
fn maintain_grants(mut keeper: provider_keys::Keeper) -> std::io::Result<()> {
    let mut signal = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())?;
    tokio::spawn(async move {
        loop {
            tokio::select! {
                hangup = signal.recv() => match hangup {
                    Some(()) => keeper.reload().await,
                    None => return,
                },
                answer = keeper.answer() => keeper.take(answer).await,
            }
        }
    });
    Ok(())
}

#[cfg(not(unix))]
fn maintain_grants(_: provider_keys::Keeper) -> std::io::Result<()> {
    Ok(())
}

/// Install the interrupt handler now, before the ready line is printed. A
/// lazily polled ctrl_c future registers only once serving starts, so an
/// interrupt right after the ready line would end the process abruptly.
#[cfg(unix)]
fn interrupt() -> std::io::Result<impl std::future::Future<Output = ()>> {
    let mut signal = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    Ok(async move {
        signal.recv().await;
    })
}

#[cfg(not(unix))]
fn interrupt() -> std::io::Result<impl std::future::Future<Output = ()>> {
    let signal = tokio::signal::windows::ctrl_c()?;
    Ok(async move {
        let mut signal = signal;
        signal.recv().await;
    })
}
