use std::{path::Path, process::Command};

use anyhow::{Context, Result, bail};
use engineering_atlas::{App, auth::Auth, model::Graph, router, store::Store};

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let command = args.get(1).map(String::as_str).unwrap_or("serve");
    if command == "capture" {
        let status = Command::new("python3")
            .arg("-c")
            .arg(include_str!("../tools/capture.py"))
            .args(&args[2..])
            .status()?;
        if !status.success() {
            bail!("capture failed")
        }
        return Ok(());
    }
    let db = std::env::var("ATLAS_DATABASE").unwrap_or_else(|_| "data/atlas.redb".into());
    let store = Store::open(Path::new(&db))?;
    match command {
        "import" => {
            let path = args
                .get(2)
                .context("usage: engineering-atlas import graph.json")?;
            let graph: Graph = serde_json::from_slice(&std::fs::read(path)?)?;
            println!("{}", store.import(&graph)?);
        }
        "export" => println!(
            "{}",
            serde_json::to_string(
                &store.graph(args.get(2).map(String::as_str).unwrap_or("latest"))?
            )?
        ),
        "activate" => store.activate(
            args.get(2)
                .context("usage: engineering-atlas activate REVISION")?,
        )?,
        "serve" => {
            let auth = Auth::from_env()?;
            if let Some(directory) = auth.clone() {
                if directory.refresh().await.is_err() {
                    eprintln!("Company directory is unavailable; private routes remain closed");
                }
                tokio::spawn(async move {
                    loop {
                        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                        if directory.refresh().await.is_err() {
                            eprintln!("Company directory refresh failed");
                        }
                    }
                });
            }
            let state = App::new(store, auth)?;
            #[cfg(unix)]
            {
                let mut signal =
                    tokio::signal::unix::signal(tokio::signal::unix::SignalKind::user_defined1())?;
                let store = state.store.clone();
                let destination = Path::new(&db).with_file_name(format!(
                    "{}.snapshot.redb",
                    Path::new(&db)
                        .file_name()
                        .context("database filename")?
                        .to_string_lossy()
                ));
                tokio::spawn(async move {
                    while signal.recv().await.is_some() {
                        let store = store.clone();
                        let path = destination.clone();
                        match tokio::task::spawn_blocking(move || store.backup(&path)).await {
                            Ok(Ok(())) => eprintln!("Consistent database backup created"),
                            _ => eprintln!("Database backup failed"),
                        }
                    }
                });
            }
            let address =
                std::env::var("ATLAS_LISTEN").unwrap_or_else(|_| "127.0.0.1:18470".into());
            let listener = tokio::net::TcpListener::bind(&address).await?;
            eprintln!(
                "Engineering Atlas {} on {address}",
                env!("CARGO_PKG_VERSION")
            );
            axum::serve(listener, router(state))
                .with_graceful_shutdown(async {
                    let _ = tokio::signal::ctrl_c().await;
                })
                .await?;
        }
        _ => bail!("commands: serve, capture, import, export, activate"),
    }
    Ok(())
}
