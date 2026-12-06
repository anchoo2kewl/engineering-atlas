use anyhow::{Context, Result, ensure};
use atlas_turso_experiment::{Candidate, Document, fuse, loopback_sync_url};
use engineering_atlas::{model::Graph, search::Search, store::Store};
use redb::ReadableDatabase;
use serde::Deserialize;
use serde_json::json;
use std::{
    io::{self, BufRead, Write},
    path::Path,
    time::Instant,
};

#[derive(Deserialize)]
struct Bundle {
    graph: Graph,
    documents: Vec<Document>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    mode: String,
    question: String,
    #[serde(default)]
    project: String,
    #[serde(default)]
    embedding: Vec<f32>,
}
fn emit(value: serde_json::Value) -> Result<()> {
    println!("{value}");
    io::stdout().flush()?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .map_err(|_| anyhow::anyhow!("TLS provider already selected"))?;
    let args: Vec<_> = std::env::args().collect();
    match args.get(1).map(String::as_str).unwrap_or("") {
        "evaluate-http" => {
            ensure!(
                args.len() == 4,
                "evaluate-http bundle.json fresh-database-path"
            );
            let mut line = String::new();
            std::io::stdin().read_line(&mut line)?;
            #[derive(Deserialize)]
            struct Secret {
                token: String,
            }
            let secret: Secret = serde_json::from_str(&line)?;
            atlas_turso_experiment::evaluation::serve(&args[2], Path::new(&args[3]), &secret.token)
                .await?;
        }
        "storage" => {
            ensure!(
                args.len() == 5,
                "storage redb|turso graph.json new-database-path"
            );
            let mut graph: Graph = serde_json::from_slice(&std::fs::read(&args[3])?)?;
            ensure!(!Path::new(&args[4]).exists(), "use a fresh database path");
            let setup = Instant::now();
            let (id, setup_ms, import_ms, update_ms, reopen_ms) = match args[2].as_str() {
                "redb" => {
                    let store = Store::open(Path::new(&args[4]))?;
                    let setup_ms = setup.elapsed().as_secs_f64() * 1000.0;
                    let start = Instant::now();
                    let id = store.import(&graph)?;
                    let import_ms = start.elapsed().as_secs_f64() * 1000.0;
                    graph.title = format!("Comparison update {}", &id[..12]);
                    let start = Instant::now();
                    let updated = store.import(&graph)?;
                    let update_ms = start.elapsed().as_secs_f64() * 1000.0;
                    drop(store);
                    let start = Instant::now();
                    let store = Store::open(Path::new(&args[4]))?;
                    ensure!(store.graph(&id)?.digest()? == id, "redb original mismatch");
                    ensure!(
                        store.graph(&updated)?.digest()? == updated,
                        "redb update mismatch"
                    );
                    ensure!(
                        store.get::<String>("latest")? == Some(updated),
                        "redb latest mismatch"
                    );
                    (
                        id,
                        setup_ms,
                        import_ms,
                        update_ms,
                        start.elapsed().as_secs_f64() * 1000.0,
                    )
                }
                "turso" => {
                    let db = Candidate::open(Path::new(&args[4])).await?;
                    let setup_ms = setup.elapsed().as_secs_f64() * 1000.0;
                    let start = Instant::now();
                    let id = db.import(&graph).await?;
                    let import_ms = start.elapsed().as_secs_f64() * 1000.0;
                    graph.title = format!("Comparison update {}", &id[..12]);
                    let start = Instant::now();
                    let updated = db.import(&graph).await?;
                    let update_ms = start.elapsed().as_secs_f64() * 1000.0;
                    drop(db);
                    let start = Instant::now();
                    let db = Candidate::open(Path::new(&args[4])).await?;
                    ensure!(
                        db.graph(&id).await?.digest()? == id,
                        "Turso original mismatch"
                    );
                    ensure!(
                        db.graph(&updated).await?.digest()? == updated,
                        "Turso update mismatch"
                    );
                    let mut rows = db
                        .conn
                        .query("SELECT value FROM settings WHERE id='latest'", ())
                        .await?;
                    ensure!(
                        rows.next()
                            .await?
                            .context("missing latest")?
                            .get::<String>(0)?
                            == updated,
                        "Turso latest mismatch"
                    );
                    (
                        id,
                        setup_ms,
                        import_ms,
                        update_ms,
                        start.elapsed().as_secs_f64() * 1000.0,
                    )
                }
                _ => anyhow::bail!("unknown backend"),
            };
            emit(
                json!({"backend":args[2],"setup_ms":setup_ms,"import_ms":import_ms,"update_ms":update_ms,"reopen_verify_ms":reopen_ms,"verified":true,"revision":id,"nodes":graph.nodes.len(),"edges":graph.edges.len()}),
            )?;
        }

        "search" => {
            ensure!(args.len() == 4, "search bundle.json database-path");
            ensure!(
                !Path::new(&args[3]).exists(),
                "search requires a fresh database"
            );
            let bundle: Bundle = serde_json::from_slice(&std::fs::read(&args[2])?)?;
            bundle.graph.validate()?;
            ensure!(
                bundle.documents.len() == bundle.graph.nodes.len(),
                "document count mismatch"
            );
            for (doc, node) in bundle.documents.iter().zip(&bundle.graph.nodes) {
                ensure!(
                    serde_json::to_value(&doc.node)? == serde_json::to_value(node)?,
                    "bundle records differ"
                );
            }
            let candidate = Candidate::open(Path::new(&args[3])).await?;
            let start = Instant::now();
            let written = candidate.upsert(&bundle.documents).await?;
            let vector_import_ms = start.elapsed().as_secs_f64() * 1000.0;
            let start = Instant::now();
            ensure!(
                candidate.upsert(&bundle.documents).await? == 0,
                "unchanged records rewritten"
            );
            let unchanged_ms = start.elapsed().as_secs_f64() * 1000.0;
            let start = Instant::now();
            let search = Search::build(&bundle.graph, bundle.graph.digest()?)?
                .into_inner()
                .map_err(|_| anyhow::anyhow!("search lock"))?;
            let text_build_ms = start.elapsed().as_secs_f64() * 1000.0;
            emit(
                json!({"ready":true,"documents":bundle.documents.len(),"written":written,"vector_import_ms":vector_import_ms,"unchanged_ms":unchanged_ms,"text_build_ms":text_build_ms}),
            )?;
            for line in io::stdin().lock().lines() {
                let request: Request = serde_json::from_str(&line?)?;
                ensure!(
                    request.question.len() <= 2000 && request.project.len() <= 200,
                    "request too large"
                );
                let start = Instant::now();
                let ids = match request.mode.as_str() {
                    "text" => search.query_in_project(&request.question, &request.project, 5)?,
                    "vector" => {
                        candidate
                            .search(&request.embedding, &request.project, 5)
                            .await?
                    }
                    "hybrid" => fuse(
                        &search.query_in_project(&request.question, &request.project, 20)?,
                        &candidate
                            .search(&request.embedding, &request.project, 20)
                            .await?,
                        5,
                    ),
                    _ => anyhow::bail!("unknown search mode"),
                };
                emit(json!({"ids":ids,"retrieval_ms":start.elapsed().as_secs_f64()*1000.0}))?;
            }
        }
        "sync" => {
            ensure!(
                args.len() == 4,
                "sync http://127.0.0.1:PORT fresh-directory"
            );
            loopback_sync_url(&args[2])?;
            let root = Path::new(&args[3]);
            ensure!(!root.exists(), "use a fresh sync directory");
            std::fs::create_dir_all(root)?;
            let a = turso::sync::Builder::new_remote(root.join("a.db").to_str().context("path")?)
                .with_remote_url(&args[2])
                .build()
                .await?;
            let ac = a.connect().await?;
            ac.execute("CREATE TABLE records (id TEXT PRIMARY KEY, body TEXT)", ())
                .await?;
            a.push().await?;
            let b = turso::sync::Builder::new_remote(root.join("b.db").to_str().context("path")?)
                .with_remote_url(&args[2])
                .build()
                .await?;
            b.pull().await?;
            let bc = b.connect().await?;
            // Both writes remain local until the explicit push below.
            ac.execute("INSERT INTO records VALUES ('a','from collector A')", ())
                .await?;
            bc.execute("INSERT INTO records VALUES ('b','from collector B')", ())
                .await?;
            let start = Instant::now();
            a.push().await?;
            b.push().await?;
            a.pull().await?;
            b.pull().await?;
            let sync_ms = start.elapsed().as_secs_f64() * 1000.0;
            for conn in [&ac, &bc] {
                let mut rows = conn
                    .query("SELECT id, body FROM records ORDER BY id", ())
                    .await?;
                let mut actual = Vec::new();
                while let Some(row) = rows.next().await? {
                    actual.push((row.get::<String>(0)?, row.get::<String>(1)?));
                }
                ensure!(
                    actual
                        == vec![
                            ("a".into(), "from collector A".into()),
                            ("b".into(), "from collector B".into())
                        ],
                    "sync records mismatch"
                );
            }
            emit(
                json!({"verified":true,"replicas":2,"local_writes":2,"sync_ms":sync_ms,"stats_a":format!("{:?}",a.stats().await?)}),
            )?;
        }
        "crash" => {
            ensure!(args.len() == 4, "crash redb|turso database-path");
            ensure!(
                !Path::new(&args[3]).exists(),
                "crash check requires a fresh database"
            );
            let graph: Graph = serde_json::from_str(include_str!("../../../examples/demo.json"))?;
            if args[2] == "redb" {
                let db = Store::open(Path::new(&args[3]))?;
                db.import(&graph)?;
                let tx = db.0.begin_write()?;
                let mut table =
                    tx.open_table(redb::TableDefinition::<&str, &[u8]>::new("records"))?;
                table.insert("graph:uncommitted", b"invalid partial capture".as_slice())?;
                table.insert("latest", b"\"uncommitted\"".as_slice())?;
                std::process::exit(17);
            }
            ensure!(args[2] == "turso", "unknown backend");
            let db = Candidate::open(Path::new(&args[3])).await?;
            db.import(&graph).await?;
            db.conn.execute("BEGIN IMMEDIATE", ()).await?;
            db.conn
                .execute(
                    "INSERT INTO snapshots VALUES ('uncommitted',x'00','{}')",
                    (),
                )
                .await?;
            db.conn
                .execute(
                    "UPDATE settings SET value='uncommitted' WHERE id='latest'",
                    (),
                )
                .await?;
            std::process::exit(17);
        }
        "recover" => {
            ensure!(args.len() == 4, "recover redb|turso database-path");
            ensure!(Path::new(&args[3]).exists(), "recovery database missing");
            let graph: Graph = serde_json::from_str(include_str!("../../../examples/demo.json"))?;
            let id = graph.digest()?;
            if args[2] == "redb" {
                let db = Store::open(Path::new(&args[3]))?;
                ensure!(
                    db.get::<String>("latest")? == Some(id.clone()),
                    "redb latest changed"
                );
                ensure!(
                    db.graph(&id)?.digest()? == id,
                    "committed redb capture lost"
                );
                let tx = db.0.begin_read()?;
                let table = tx.open_table(redb::TableDefinition::<&str, &[u8]>::new("records"))?;
                ensure!(
                    table.get("graph:uncommitted")?.is_none(),
                    "uncommitted redb capture survived"
                );
            } else {
                ensure!(args[2] == "turso", "unknown backend");
                let db = Candidate::open(Path::new(&args[3])).await?;
                let mut rows = db
                    .conn
                    .query("SELECT value FROM settings WHERE id='latest'", ())
                    .await?;
                ensure!(
                    rows.next()
                        .await?
                        .context("missing latest")?
                        .get::<String>(0)?
                        == id,
                    "Turso latest changed"
                );
                ensure!(
                    db.graph(&id).await?.digest()? == id,
                    "committed Turso capture lost"
                );
                let mut rows = db
                    .conn
                    .query("SELECT id FROM snapshots WHERE id='uncommitted'", ())
                    .await?;
                ensure!(
                    rows.next().await?.is_none(),
                    "uncommitted Turso capture survived"
                );
            }
            emit(
                json!({"backend":args[2], "uncommitted_write_absent":true,"committed_capture_preserved":true}),
            )?;
        }
        _ => anyhow::bail!("commands: storage, search, sync, crash, recover"),
    }
    Ok(())
}
