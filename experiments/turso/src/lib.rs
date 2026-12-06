pub mod evaluation;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{collections::HashMap, io::Write, path::Path};

use anyhow::{Context, Result, ensure};
use engineering_atlas::{
    model::{Graph, Node, hash},
    store::Revision,
};
use serde::{Deserialize, Serialize};
use turso::{Builder, Connection, Database};

pub const MODEL: &str = "BAAI/bge-small-en-v1.5";
pub const DIMENSIONS: usize = 384;

#[derive(Serialize, Deserialize)]
pub struct Document {
    pub node: Node,
    pub embedding: Vec<f32>,
}

pub fn validate_vector(vector: &[f32]) -> Result<()> {
    ensure!(vector.len() == DIMENSIONS, "embedding dimension mismatch");
    ensure!(
        vector.iter().all(|v| v.is_finite()),
        "embedding is not finite"
    );
    ensure!(vector.iter().any(|v| *v != 0.0), "zero embedding");
    Ok(())
}

pub fn loopback_sync_url(value: &str) -> Result<()> {
    let url = url::Url::parse(value)?;
    ensure!(
        url.scheme() == "http"
            && url.host_str() == Some("127.0.0.1")
            && url.port().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none(),
        "experiment sync is loopback-only"
    );
    Ok(())
}

pub struct Candidate {
    pub db: Database,
    pub conn: Connection,
}

impl Candidate {
    pub async fn open(path: &Path) -> Result<Self> {
        let db = Builder::new_local(path.to_str().context("non-UTF8 path")?)
            .build()
            .await?;
        #[cfg(unix)]
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        let conn = db.connect()?;
        conn.execute(
            "CREATE TABLE IF NOT EXISTS snapshots (id TEXT PRIMARY KEY, body BLOB NOT NULL, metadata TEXT NOT NULL)",
            (),
        )
        .await?;
        conn.execute(
            "CREATE TABLE IF NOT EXISTS settings (id TEXT PRIMARY KEY, value TEXT NOT NULL)",
            (),
        )
        .await?;
        conn.execute("CREATE TABLE IF NOT EXISTS documents (id TEXT PRIMARY KEY, project TEXT NOT NULL, kind TEXT NOT NULL, digest TEXT NOT NULL, model TEXT NOT NULL, body TEXT NOT NULL, embedding BLOB NOT NULL)", ()).await?;
        conn.execute(
            "CREATE INDEX IF NOT EXISTS documents_project ON documents(project)",
            (),
        )
        .await?;
        Ok(Self { db, conn })
    }

    pub async fn import(&self, graph: &Graph) -> Result<String> {
        graph.validate()?;
        let id = graph.digest()?;
        let mut encoder = zstd::Encoder::new(Vec::new(), 3)?;
        {
            let mut buffer = std::io::BufWriter::with_capacity(65536, &mut encoder);
            serde_json::to_writer(&mut buffer, graph)?;
            buffer.flush()?;
        }
        let body = encoder.finish()?;
        let metadata = serde_json::to_string(&Revision {
            id: id.clone(),
            title: graph.title.clone(),
            captured_at: graph.captured_at.clone(),
            nodes: graph.nodes.len(),
            edges: graph.edges.len(),
            synthetic: graph.synthetic,
        })?;
        let tx = self.conn.unchecked_transaction().await?;
        tx.execute(
            "INSERT OR REPLACE INTO snapshots VALUES (?, ?, ?)",
            (id.as_str(), body, metadata),
        )
        .await?;
        tx.execute(
            "INSERT OR REPLACE INTO settings VALUES ('latest', ?)",
            [id.as_str()],
        )
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    pub async fn graph(&self, id: &str) -> Result<Graph> {
        let mut rows = self
            .conn
            .query("SELECT body FROM snapshots WHERE id = ?", [id])
            .await?;
        let body: Vec<u8> = rows.next().await?.context("missing capture")?.get(0)?;
        Ok(serde_json::from_slice(&zstd::stream::decode_all(
            body.as_slice(),
        )?)?)
    }

    // shortcut: exact vector scan, evaluate an indexed engine before a large vector rollout.
    pub async fn search(&self, vector: &[f32], project: &str, limit: usize) -> Result<Vec<String>> {
        vector_query(&self.conn, vector, project, limit).await
    }

    pub async fn upsert(&self, docs: &[Document]) -> Result<usize> {
        for doc in docs {
            validate_vector(&doc.embedding)?;
        }
        let tx = self.conn.unchecked_transaction().await?;
        let mut writes = 0;
        let mut stmt = tx
            .prepare("INSERT OR REPLACE INTO documents VALUES (?, ?, ?, ?, ?, ?, vector32(?))")
            .await?;
        for doc in docs {
            let body = serde_json::to_string(&doc.node)?;
            let digest = hash(&serde_json::to_vec(&(body.as_str(), &doc.embedding))?);
            let mut rows = tx
                .query(
                    "SELECT digest, model FROM documents WHERE id = ?",
                    [doc.node.id.as_str()],
                )
                .await?;
            if let Some(row) = rows.next().await?
                && row.get::<String>(0)? == digest
                && row.get::<String>(1)? == MODEL
            {
                continue;
            }
            drop(rows);
            stmt.execute((
                doc.node.id.as_str(),
                doc.node.evidence.source.as_str(),
                doc.node.kind.as_str(),
                digest.as_str(),
                MODEL,
                body.as_str(),
                serde_json::to_string(&doc.embedding)?,
            ))
            .await?;
            writes += 1;
        }
        tx.commit().await?;
        Ok(writes)
    }
}

pub async fn vector_query(
    conn: &Connection,
    vector: &[f32],
    project: &str,
    limit: usize,
) -> Result<Vec<String>> {
    validate_vector(vector)?;
    ensure!((1..=100).contains(&limit), "invalid result limit");
    let query = serde_json::to_string(vector)?;
    let mut rows = if project.is_empty() {
        conn.query("SELECT id FROM documents WHERE model = ? ORDER BY vector_distance_cos(embedding, vector32(?)), id LIMIT ?", (MODEL, query, limit as i64)).await?
    } else {
        conn.query("SELECT id FROM documents WHERE project = ? AND model = ? ORDER BY vector_distance_cos(embedding, vector32(?)), id LIMIT ?", (project, MODEL, query, limit as i64)).await?
    };
    let mut ids = Vec::new();
    while let Some(row) = rows.next().await? {
        ids.push(row.get(0)?);
    }
    Ok(ids)
}

pub fn fuse(a: &[String], b: &[String], limit: usize) -> Vec<String> {
    let mut scores: HashMap<&str, f64> = HashMap::new();
    for list in [a, b] {
        for (rank, id) in list.iter().enumerate() {
            *scores.entry(id).or_default() += 1.0 / (60 + rank + 1) as f64;
        }
    }
    let mut rows: Vec<_> = scores.into_iter().collect();
    rows.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    rows.into_iter()
        .take(limit)
        .map(|r| r.0.to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vector_boundary_and_fusion() {
        assert!(loopback_sync_url("http://127.0.0.1:18479").is_ok());
        for url in [
            "http://127.0.0.1:80@outside.example",
            "http://example.com:18479",
            "https://127.0.0.1:18479",
            "http://127.0.0.1:18479/private",
        ] {
            assert!(loopback_sync_url(url).is_err());
        }
        assert!(validate_vector(&[0.0; DIMENSIONS]).is_err());
        assert!(validate_vector(&[1.0; 3]).is_err());
        assert!(validate_vector(&[f32::NAN; DIMENSIONS]).is_err());
        assert!(validate_vector(&[1.0; DIMENSIONS]).is_ok());
        assert_eq!(
            fuse(&["b".into(), "a".into()], &["a".into()], 2),
            vec!["a", "b"]
        );
    }
    #[tokio::test]
    async fn snapshots_vectors_scope_idempotency_and_reopen() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("test.db");
        let graph: Graph = serde_json::from_str(include_str!("../../../examples/demo.json"))?;
        let candidate = Candidate::open(&path).await?;
        let id = candidate.import(&graph).await?;
        let docs: Vec<_> = graph
            .nodes
            .iter()
            .take(3)
            .enumerate()
            .map(|(i, n)| {
                let mut v = vec![0.0; DIMENSIONS];
                v[i] = 1.0;
                Document {
                    node: n.clone(),
                    embedding: v,
                }
            })
            .collect();
        assert_eq!(candidate.upsert(&docs).await?, 3);
        assert_eq!(candidate.upsert(&docs).await?, 0);
        assert_eq!(
            candidate.search(&docs[0].embedding, "", 1).await?,
            vec![docs[0].node.id.clone()]
        );
        assert!(
            candidate
                .search(&docs[0].embedding, "absent", 10)
                .await?
                .is_empty()
        );
        candidate.conn.execute("BEGIN IMMEDIATE", ()).await?;
        candidate
            .conn
            .execute("INSERT INTO settings VALUES ('rollback','x')", ())
            .await?;
        candidate.conn.execute("ROLLBACK", ()).await?;
        {
            let tx = candidate.conn.unchecked_transaction().await?;
            assert!(
                tx.execute("INSERT INTO settings VALUES ('latest','duplicate')", ())
                    .await
                    .is_err()
            );
        }
        assert_eq!(candidate.upsert(&docs).await?, 0);
        let changed = Document {
            node: docs[0].node.clone(),
            embedding: docs[1].embedding.clone(),
        };
        assert_eq!(candidate.upsert(&[changed]).await?, 1);
        assert_eq!(candidate.upsert(&docs).await?, 1);
        drop(candidate);
        let candidate = Candidate::open(&path).await?;
        assert_eq!(candidate.graph(&id).await?.digest()?, graph.digest()?);
        assert!(
            candidate
                .conn
                .query("SELECT * FROM settings WHERE id = 'rollback'", ())
                .await?
                .next()
                .await?
                .is_none()
        );
        assert_eq!(
            candidate.search(&docs[0].embedding, "", 1).await?,
            vec![docs[0].node.id.clone()]
        );
        Ok(())
    }
}
